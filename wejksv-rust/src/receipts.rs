use crate::{
    state::now,
    storage::{atomic_write_checked, bounded_json, check_file_state, file_state},
};
use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
};

const MAX_RECEIPTS: usize = 512;
const MAX_STORE_BYTES: usize = 32 * 1024 * 1024;
const MAX_LEGACY_BYTES: usize = 64 * 1024 * 1024;
const MAX_ROW_BYTES: usize = 512 * 1024;
const MAX_RESULT_BYTES: usize = MAX_ROW_BYTES - 4096;
const OMITTED: &str = "mutation already completed; original response was not retained due to storage limits; inspect the target and do not execute with a new request_id";
const OMITTED_ERROR: &str = "original error details omitted due to receipt storage limits";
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_is_warning: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    result_omitted: bool,
}
fn is_false(value: &bool) -> bool {
    !*value
}

impl Receipt {
    fn compact(&mut self) -> bool {
        match self.status.as_str() {
            "completed" if !self.result_omitted => {
                self.result = Some(json!({"receipt_result_unavailable":true}));
                self.result_omitted = true;
                true
            }
            "failed"
                if self
                    .error
                    .as_deref()
                    .is_some_and(|e| e.len() > OMITTED_ERROR.len()) =>
            {
                self.error = Some(OMITTED_ERROR.into());
                self.result = None;
                true
            }
            _ => false,
        }
    }
}

struct ReceiptState {
    rows: VecDeque<Receipt>,
    poisoned: bool,
    durable: Option<Vec<u8>>,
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
        let mut state = ReceiptState {
            rows: VecDeque::new(),
            poisoned: false,
            durable: None,
        };
        let loaded = (|| -> Result<()> {
            state.durable = file_state(&path, MAX_LEGACY_BYTES)?;
            if let Some(bytes) = &state.durable {
                state.rows = serde_json::from_slice(bytes)?;
                let mut ids = HashSet::new();
                if !state.rows.iter().all(|row| {
                    ids.insert(row.request_id.as_str())
                        && Self::validate_id(&row.request_id).is_ok()
                        && row.owner.len() <= 128
                        && row.tool.len() <= 128
                        && row.request_digest.len() == 64
                        && row.request_digest.bytes().all(|b| b.is_ascii_hexdigit())
                        && matches!(row.status.as_str(), "pending" | "completed" | "failed")
                        && (row.status != "completed" || row.result.is_some())
                        && (!row.result_omitted || row.status == "completed")
                }) {
                    bail!("invalid mutation receipt store");
                }
            }
            let before = state.rows.len();
            Self::prune(&mut state.rows);
            while state.rows.len() > MAX_RECEIPTS {
                if !Self::evict_terminal(&mut state.rows) {
                    bail!("too many pending receipts");
                }
            }
            let mut changed = state.rows.len() != before;
            for row in &mut state.rows {
                if bounded_json(row, MAX_ROW_BYTES)?.is_none() {
                    if !row.compact() || bounded_json(row, MAX_ROW_BYTES)?.is_none() {
                        bail!("oversized receipt metadata; existing receipt file preserved");
                    }
                    changed = true;
                }
            }
            if changed
                || state
                    .durable
                    .as_ref()
                    .is_some_and(|bytes| bytes.len() > MAX_STORE_BYTES)
            {
                let payload = Self::fit(&mut state.rows, MAX_STORE_BYTES)?;
                atomic_write_checked(&path, &payload, state.durable.as_deref())?;
                state.durable = Some(payload);
            }
            Ok(())
        })();
        if loaded.is_err() {
            state.poisoned = true;
            eprintln!(
                "warning: mutation receipt storage unavailable; existing receipt file preserved"
            );
        }
        Self {
            path,
            rows: Mutex::new(state),
            serial: Mutex::new(()),
        }
    }

    pub(crate) fn validate_id(request_id: &str) -> Result<()> {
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

    // Fit by compacting old terminal response bodies first, not their request
    // identities. Pending and compacted completed IDs still block re-execution.
    fn fit(rows: &mut VecDeque<Receipt>, limit: usize) -> Result<Vec<u8>> {
        if let Some(bytes) = bounded_json(rows, limit)? {
            return Ok(bytes);
        }
        let mut size = 2usize.saturating_add(rows.len().saturating_sub(1));
        let mut sizes = Vec::with_capacity(rows.len());
        for row in rows.iter() {
            let bytes =
                bounded_json(row, MAX_ROW_BYTES)?.context("receipt row exceeds size limit")?;
            size = size.saturating_add(bytes.len());
            sizes.push(bytes.len());
        }
        for (row, old_size) in rows.iter_mut().zip(sizes) {
            if size <= limit {
                break;
            }
            if row.compact() {
                let new_size = bounded_json(row, MAX_ROW_BYTES)?
                    .context("receipt metadata exceeds size limit")?
                    .len();
                size = size.saturating_sub(old_size).saturating_add(new_size);
            }
        }
        bounded_json(rows, limit)?
            .context("mutation receipt byte capacity exhausted; no effect was started")
    }

    fn persist_locked(&self, state: &mut ReceiptState, limit: usize) -> Result<()> {
        let payload = Self::fit(&mut state.rows, limit)?;
        if let Err(error) = atomic_write_checked(&self.path, &payload, state.durable.as_deref()) {
            // A possible external modification or ambiguous replacement blocks further effects.
            state.poisoned = true;
            return Err(error);
        }
        state.durable = Some(payload);
        Ok(())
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
        if owner.len() > 128 || tool.len() > 128 {
            bail!("receipt identity exceeds size limit");
        }
        if let Some(request_id) = request_id {
            Self::validate_id(request_id)?;
        }
        let _serial = self.serial.lock();
        let mut state = self.rows.lock();
        if state.poisoned {
            bail!("mutation receipt storage unavailable; inspect durable receipts before retrying");
        }
        // New reservations already check the durable image during atomic
        // publication. Replay and untracked calls must check it separately.
        if (request_id.is_none()
            || state
                .rows
                .iter()
                .any(|row| Some(row.request_id.as_str()) == request_id))
            && let Err(error) = check_file_state(&self.path, state.durable.as_deref())
        {
            state.poisoned = true;
            return Err(error).context("mutation receipt file changed externally");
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
                "completed" if existing.result_omitted => bail!(OMITTED),
                "completed" => {
                    let mut value = existing.result.clone().unwrap_or_else(|| json!({}));
                    attach(&mut value, request_id, true, "completed");
                    Ok(value)
                }
                "failed" => Err(crate::tool_error::replay_failure(
                    format!(
                        "replayed failed mutation: {}",
                        existing.error.as_deref().unwrap_or("unknown error")
                    ),
                    existing.error_is_warning,
                )),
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
            error_is_warning: None,
            result_omitted: false,
        });
        // Reserve a whole maximum-size terminal row before the side effect.
        // Capacity errors are deterministic and restore the prior in-memory view.
        if let Err(error) = self.persist_locked(&mut state, MAX_STORE_BYTES - MAX_ROW_BYTES) {
            if !state.poisoned {
                state.rows = match &state.durable {
                    Some(bytes) => {
                        serde_json::from_slice(bytes).expect("validated durable receipts")
                    }
                    None => VecDeque::new(),
                };
            }
            return Err(error).context("could not persist pending mutation receipt");
        }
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
                if bounded_json(&value, MAX_RESULT_BYTES)?.is_some() {
                    row.result = Some(value.clone());
                } else {
                    row.result = Some(json!({"receipt_result_unavailable":true}));
                    row.result_omitted = true;
                }
                self.persist_locked(&mut state, MAX_STORE_BYTES)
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
                row.error_is_warning = Some(crate::tool_error::classify(&error) == "warning");
                row.updated_at = now();
                row.error = Some(if bounded_json(&message, MAX_RESULT_BYTES)?.is_some() {
                    message.clone()
                } else {
                    OMITTED_ERROR.into()
                });
                let warning = row.error_is_warning;
                self.persist_locked(&mut state, MAX_STORE_BYTES)
                    .context("mutation failed and its receipt could not be persisted")?;
                Err(crate::tool_error::replay_failure(message, warning))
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
        let mut omitted = 0;
        for row in rows {
            omitted += usize::from(row.result_omitted);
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
            "max_records": MAX_RECEIPTS,
            "max_bytes": MAX_STORE_BYTES,
            "stored_bytes": state.durable.as_ref().map_or(0, Vec::len),
            "omitted_results": omitted,
            "storage_available": !state.poisoned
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
    use std::fs;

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
    fn failed_receipt_retains_severity_across_restart() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("webjk-receipt-severity-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let path = root.join("receipts.json");
        let receipts = MutationReceipts::load(path.clone());
        for (id, warning) in [("typed-rejection", true), ("real-failure", false)] {
            let err = receipts
                .execute("", Some(id), "write", &json!({}), || {
                    Err(crate::tool_error::replay_failure(
                        "file not found".into(),
                        Some(warning),
                    ))
                })
                .unwrap_err();
            assert_eq!(
                crate::tool_error::classify(&err),
                if warning { "warning" } else { "error" }
            );
        }
        drop(receipts);
        let receipts = MutationReceipts::load(path);
        for (id, warning) in [("typed-rejection", true), ("real-failure", false)] {
            let err = receipts
                .execute("", Some(id), "write", &json!({}), || panic!("must not run"))
                .unwrap_err();
            assert_eq!(
                crate::tool_error::classify(&err),
                if warning { "warning" } else { "error" }
            );
        }
        fs::remove_dir_all(root)?;
        Ok(())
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
                error_is_warning: None,
                result_omitted: false,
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
    fn large_result_becomes_durable_tombstone_without_reexecution() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-receipt-big-{}", uuid::Uuid::new_v4()));
        let path = root.join("receipts.json");
        let r = MutationReceipts::load(path.clone());
        let payload = "한글🙂".repeat(MAX_ROW_BYTES / 4);
        let value = r.execute("a", Some("big-result-1"), "write", &json!({}), || {
            Ok(json!({"payload":payload}))
        })?;
        assert!(value["payload"].as_str().unwrap().len() > MAX_ROW_BYTES);
        assert!(fs::metadata(&path)?.len() < 4096);
        drop(r);
        let r = MutationReceipts::load(path);
        let error = r
            .execute("a", Some("big-result-1"), "write", &json!({}), || {
                panic!("duplicate effect")
            })
            .unwrap_err();
        assert!(error.to_string().contains("already completed"));
        assert_eq!(r.stats()["completed"], 1);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn byte_pressure_preserves_ids_pending_and_compacts_only_terminal_payloads() -> Result<()> {
        let row = |id: &str, status: &str, result: Option<Value>| Receipt {
            request_id: id.into(),
            owner: "a".into(),
            tool: "write".into(),
            request_digest: "0".repeat(64),
            status: status.into(),
            created_at: now(),
            updated_at: now(),
            result,
            error: None,
            error_is_warning: None,
            result_omitted: false,
        };
        let mut rows = VecDeque::from([
            row("pending-1", "pending", None),
            row(
                "complete-1",
                "completed",
                Some(json!({"large":"x".repeat(8000)})),
            ),
            row("complete-2", "completed", Some(json!({"small":1}))),
        ]);
        let bytes = MutationReceipts::fit(&mut rows, 2048)?;
        assert!(bytes.len() <= 2048 && rows.len() == 3);
        assert_eq!(rows[0].status, "pending");
        assert!(rows[1].result_omitted);
        assert!(!rows[2].result_omitted);
        assert!(MutationReceipts::fit(&mut rows, 32).is_err());
        Ok(())
    }

    #[test]
    fn external_receipt_change_blocks_replay_and_new_effect_without_overwrite() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("webjk-receipt-drift-{}", uuid::Uuid::new_v4()));
        let path = root.join("receipts.json");
        let r = MutationReceipts::load(path.clone());
        r.execute("", Some("existing-1"), "write", &json!({}), || {
            Ok(json!({}))
        })?;
        fs::write(&path, b"external")?;
        assert!(
            r.execute("", Some("existing-1"), "write", &json!({}), || panic!(
                "duplicate"
            ))
            .is_err()
        );
        assert!(
            r.execute("", None, "write", &json!({}), || panic!("untracked"))
                .is_err()
        );
        assert_eq!(fs::read(&path)?, b"external");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn oversized_legacy_store_is_not_loaded_or_replaced() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("webjk-receipt-limit-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let path = root.join("receipts.json");
        let file = fs::File::create(&path)?;
        file.set_len((MAX_LEGACY_BYTES + 1) as u64)?;
        drop(file);
        let r = MutationReceipts::load(path.clone());
        assert!(
            r.execute("", Some("large-store"), "write", &json!({}), || panic!(
                "effect"
            ))
            .is_err()
        );
        assert_eq!(fs::metadata(&path)?.len(), (MAX_LEGACY_BYTES + 1) as u64);
        fs::remove_dir_all(root)?;
        Ok(())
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
