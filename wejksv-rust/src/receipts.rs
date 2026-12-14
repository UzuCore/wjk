use crate::{state::now, storage::atomic_write};
use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    path::PathBuf,
};

const MAX_RECEIPTS: usize = 512;
const RECEIPT_TTL_SECONDS: u64 = 7 * 24 * 60 * 60;

#[derive(Clone, Serialize, Deserialize)]
struct Receipt {
    request_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    owner: String,
    tool: String,
    request_digest: String,
    status: String,
    created_at: u64,
    updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

struct ReceiptState {
    rows: VecDeque<Receipt>,
    poisoned: bool,
}

pub struct MutationReceipts {
    path: PathBuf,
    rows: Mutex<ReceiptState>,
    // Keep the original serialization of mutations, but do not block health/status
    // reads behind the potentially slow filesystem action.
    serial: Mutex<()>,
}

impl MutationReceipts {
    pub fn load(path: PathBuf) -> Self {
        let (mut rows, mut poisoned) = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<VecDeque<Receipt>>(&bytes) {
                Ok(rows) => {
                    let mut ids = HashSet::new();
                    let valid = rows.iter().all(|row| {
                        ids.insert(row.request_id.as_str())
                            && Self::validate_id(&row.request_id).is_ok()
                            && matches!(row.status.as_str(), "pending" | "completed" | "failed")
                            && (row.status != "completed" || row.result.is_some())
                    });
                    (rows, !valid)
                }
                Err(_) => (VecDeque::new(), true),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (VecDeque::new(), false),
            Err(_) => (VecDeque::new(), true),
        };
        if !poisoned {
            let before = rows.len();
            Self::prune(&mut rows);
            while rows.len() > MAX_RECEIPTS {
                if !Self::evict_terminal(&mut rows) {
                    poisoned = true;
                    break;
                }
            }
            if !poisoned
                && rows.len() != before
                && atomic_write(
                    &path,
                    &serde_json::to_vec_pretty(&rows).expect("receipt serialization"),
                )
                .is_err()
            {
                poisoned = true;
            }
        }
        if poisoned {
            eprintln!(
                "warning: mutation receipt storage unavailable; existing receipt file preserved"
            );
        }
        Self {
            path,
            rows: Mutex::new(ReceiptState { rows, poisoned }),
            serial: Mutex::new(()),
        }
    }

    fn validate_id(request_id: &str) -> Result<()> {
        if !(8..=80).contains(&request_id.len())
            || !request_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        {
            bail!("request_id must be 8-80 ASCII letters, digits, '.', '_' or '-'")
        }
        Ok(())
    }

    fn digest(tool: &str, args: &Value) -> Result<String> {
        let mut canonical = args.clone();
        if let Some(object) = canonical.as_object_mut() {
            object.remove("request_id");
        }
        let mut hasher = Sha256::new();
        hasher.update(tool.as_bytes());
        hasher.update([0]);
        hasher.update(serde_json::to_vec(&canonical)?);
        Ok(hex::encode(hasher.finalize()))
    }

    fn prune(rows: &mut VecDeque<Receipt>) {
        let timestamp = now();
        // Uncertain pending effects are never forgotten merely because they are old.
        rows.retain(|row| {
            row.status == "pending"
                || timestamp.saturating_sub(row.updated_at) <= RECEIPT_TTL_SECONDS
        });
    }

    fn evict_terminal(rows: &mut VecDeque<Receipt>) -> bool {
        let Some(index) = rows.iter().position(|row| row.status != "pending") else {
            return false;
        };
        rows.remove(index);
        true
    }

    fn persist_locked(&self, state: &mut ReceiptState) -> Result<()> {
        let result = serde_json::to_vec_pretty(&state.rows)
            .map_err(anyhow::Error::from)
            .and_then(|payload| atomic_write(&self.path, &payload));
        if result.is_err() {
            // The replacement may already have happened. Reject subsequent effects until reopen.
            state.poisoned = true;
        }
        result
    }

    pub fn execute<F>(
        &self,
        owner: &str,
        request_id: Option<&str>,
        tool: &str,
        args: &Value,
        action: F,
    ) -> Result<Value>
    where
        F: FnOnce() -> Result<Value>,
    {
        if let Some(request_id) = request_id {
            Self::validate_id(request_id)?;
        }
        let _serial = self.serial.lock();
        let mut state = self.rows.lock();
        if state.poisoned {
            bail!("mutation receipt storage unavailable; inspect durable receipts before retrying");
        }
        let Some(request_id) = request_id else {
            drop(state);
            return action();
        };
        let request_digest = Self::digest(tool, args)?;
        Self::prune(&mut state.rows);

        if let Some(existing) = state.rows.iter().find(|row| row.request_id == request_id) {
            if existing.owner != owner {
                bail!("request_id belongs to a different authorization grant");
            }
            if existing.tool != tool || existing.request_digest != request_digest {
                bail!("request_id was already used with different tool arguments")
            }
            return match existing.status.as_str() {
                "completed" => {
                    let mut value = existing.result.clone().unwrap_or_else(|| json!({}));
                    attach(&mut value, request_id, true, "completed");
                    Ok(value)
                }
                "failed" => bail!(
                    "replayed failed mutation: {}",
                    existing.error.as_deref().unwrap_or("unknown error")
                ),
                _ => bail!(
                    "mutation receipt is pending after an interrupted request; inspect the target before using a new request_id"
                ),
            };
        }

        while state.rows.len() >= MAX_RECEIPTS {
            if !Self::evict_terminal(&mut state.rows) {
                bail!(
                    "mutation receipt capacity is full of pending requests; inspect interrupted requests"
                );
            }
        }
        let timestamp = now();
        state.rows.push_back(Receipt {
            request_id: request_id.to_string(),
            owner: owner.to_owned(),
            tool: tool.to_string(),
            request_digest,
            status: "pending".into(),
            created_at: timestamp,
            updated_at: timestamp,
            result: None,
            error: None,
        });
        self.persist_locked(&mut state)
            .context("could not persist pending mutation receipt")?;
        drop(state);

        let result = action();
        let mut state = self.rows.lock();
        match result {
            Ok(mut value) => {
                attach(&mut value, request_id, false, "completed");
                let row = state
                    .rows
                    .iter_mut()
                    .find(|row| row.request_id == request_id)
                    .unwrap();
                row.status = "completed".into();
                row.updated_at = now();
                row.result = Some(value.clone());
                self.persist_locked(&mut state)
                    .context("mutation completed but its receipt could not be persisted")?;
                Ok(value)
            }
            Err(error) => {
                let message = format!("{error:#}");
                let row = state
                    .rows
                    .iter_mut()
                    .find(|row| row.request_id == request_id)
                    .unwrap();
                row.status = "failed".into();
                row.updated_at = now();
                row.error = Some(message.clone());
                self.persist_locked(&mut state)
                    .context("mutation failed and its receipt could not be persisted")?;
                bail!(message)
            }
        }
    }

    pub fn stats(&self) -> Value {
        let state = self.rows.lock();
        let timestamp = now();
        let rows = state.rows.iter().filter(|row| {
            row.status == "pending"
                || timestamp.saturating_sub(row.updated_at) <= RECEIPT_TTL_SECONDS
        });
        let (mut pending, mut completed, mut failed) = (0, 0, 0);
        for row in rows {
            match row.status.as_str() {
                "pending" => pending += 1,
                "completed" => completed += 1,
                "failed" => failed += 1,
                _ => {}
            }
        }
        json!({
            "stored": pending + completed + failed,
            "pending": pending,
            "completed": completed,
            "failed": failed,
            "ttl_seconds": RECEIPT_TTL_SECONDS,
            "max_records": MAX_RECEIPTS
        })
    }
}

fn attach(value: &mut Value, request_id: &str, replayed: bool, status: &str) {
    if !value.is_object() {
        *value = json!({"result": value.take()});
    }
    value.as_object_mut().unwrap().insert(
        "mutation_receipt".into(),
        json!({"request_id":request_id,"status":status,"replayed":replayed}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_receipt_store_is_preserved_and_rejects_effects() {
        let root = std::env::temp_dir().join(format!("webjk-receipt-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("receipts.json");
        let damaged = b"[{\"request_id\":";
        fs::write(&path, damaged).unwrap();
        let receipts = MutationReceipts::load(path.clone());
        assert!(
            receipts
                .execute("", Some("request-123"), "write", &json!({}), || panic!(
                    "effect"
                ))
                .is_err()
        );
        assert!(
            receipts
                .execute("", None, "write", &json!({}), || panic!("effect"))
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), damaged);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn expired_pending_receipts_survive_pressure_and_reopen() {
        let root = std::env::temp_dir().join(format!("webjk-receipt-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("receipts.json");
        let args = json!({});
        let rows = (0..MAX_RECEIPTS)
            .map(|i| Receipt {
                request_id: format!("pending-{i}"),
                owner: String::new(),
                tool: "write".into(),
                request_digest: MutationReceipts::digest("write", &args).unwrap(),
                status: "pending".into(),
                created_at: 0,
                updated_at: 0,
                result: None,
                error: None,
            })
            .collect::<VecDeque<_>>();
        fs::write(&path, serde_json::to_vec(&rows).unwrap()).unwrap();
        let receipts = MutationReceipts::load(path.clone());
        assert_eq!(receipts.stats()["pending"], MAX_RECEIPTS);
        assert!(
            receipts
                .execute("", Some("pending-0"), "write", &args, || panic!("replayed"))
                .is_err()
        );
        assert!(
            receipts
                .execute("", Some("new-id-123"), "write", &args, || panic!(
                    "capacity"
                ))
                .is_err()
        );
        assert_eq!(
            MutationReceipts::load(path).stats()["pending"],
            MAX_RECEIPTS
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_reservation_never_runs_and_future_effects_are_blocked() {
        let root = std::env::temp_dir().join(format!("webjk-receipt-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("receipts.json");
        let receipts = MutationReceipts::load(path.clone());
        // A directory occupying the destination prevents the atomic replacement.
        fs::create_dir(&path).unwrap();
        assert!(
            receipts
                .execute("", Some("request-123"), "write", &json!({}), || panic!(
                    "effect"
                ))
                .is_err()
        );
        fs::remove_dir(&path).unwrap();
        assert!(
            receipts
                .execute("", Some("request-124"), "write", &json!({}), || panic!(
                    "poisoned"
                ))
                .is_err()
        );
        assert!(!path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn health_stats_do_not_wait_for_mutation_action() {
        let root = std::env::temp_dir().join(format!("webjk-receipt-{}", uuid::Uuid::new_v4()));
        let receipts = std::sync::Arc::new(MutationReceipts::load(root.join("receipts.json")));
        let worker = receipts.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (end_tx, end_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            worker
                .execute("", Some("request-123"), "write", &json!({}), || {
                    started_tx.send(()).unwrap();
                    end_rx
                        .recv_timeout(std::time::Duration::from_secs(3))
                        .unwrap();
                    Ok(json!({}))
                })
                .unwrap()
        });
        started_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        assert_eq!(receipts.stats()["pending"], 1);
        end_tx.send(()).unwrap();
        handle.join().unwrap();
        assert_eq!(receipts.stats()["completed"], 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn completed_request_replays_without_running_twice() {
        let root = std::env::temp_dir().join(format!("webjk-receipt-{}", uuid::Uuid::new_v4()));
        let receipts = MutationReceipts::load(root.join("receipts.json"));
        let args = json!({"request_id":"request-123","value":1});
        let first = receipts
            .execute("", Some("request-123"), "write", &args, || {
                Ok(json!({"count":1}))
            })
            .unwrap();
        let second = receipts
            .execute("", Some("request-123"), "write", &args, || {
                panic!("must not execute")
            })
            .unwrap();
        assert_eq!(first["mutation_receipt"]["replayed"], false);
        assert_eq!(second["mutation_receipt"]["replayed"], true);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn completed_receipt_is_bound_to_grant_across_reopen() {
        let root =
            std::env::temp_dir().join(format!("webjk-receipt-owner-{}", uuid::Uuid::new_v4()));
        let path = root.join("receipts.json");
        let args = json!({"value":1});
        let receipts = MutationReceipts::load(path.clone());
        receipts
            .execute("grant-a", Some("request-owner"), "write", &args, || {
                Ok(json!({"count":1}))
            })
            .unwrap();
        drop(receipts);
        let receipts = MutationReceipts::load(path);
        assert!(
            receipts
                .execute("grant-b", Some("request-owner"), "write", &args, || panic!(
                    "cross-grant effect"
                ))
                .is_err()
        );
        assert!(
            receipts
                .execute("", Some("request-owner"), "write", &args, || panic!(
                    "local effect"
                ))
                .is_err()
        );
        let replay = receipts
            .execute("grant-a", Some("request-owner"), "write", &args, || {
                panic!("duplicate effect")
            })
            .unwrap();
        assert_eq!(replay["mutation_receipt"]["replayed"], true);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reused_id_with_changed_arguments_is_rejected() {
        let root = std::env::temp_dir().join(format!("webjk-receipt-{}", uuid::Uuid::new_v4()));
        let receipts = MutationReceipts::load(root.join("receipts.json"));
        receipts
            .execute(
                "",
                Some("request-123"),
                "write",
                &json!({"value":1}),
                || Ok(json!({})),
            )
            .unwrap();
        assert!(
            receipts
                .execute(
                    "",
                    Some("request-123"),
                    "write",
                    &json!({"value":2}),
                    || Ok(json!({}))
                )
                .is_err()
        );
        let _ = fs::remove_dir_all(root);
    }
}
