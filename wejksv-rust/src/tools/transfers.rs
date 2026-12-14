//! Owner-scoped, bounded copy/move jobs. The mutation receipt is durable;
//! live progress and cancellation state deliberately are not.
use anyhow::{Result, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use uuid::Uuid;

#[derive(Debug)]
pub(crate) struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("file transfer cancelled before publication")
    }
}
impl std::error::Error for Cancelled {}

struct State {
    phase: &'static str,
    committed: bool,
    ended: Option<std::time::Instant>,
    result: Option<Value>,
    error: Option<String>,
}
pub(crate) struct Transfer {
    pub id: String,
    owner: String,
    request_id: String,
    pub tool: String,
    pub args: Value,
    state: Mutex<State>,
    cancelled: AtomicBool,
    pub total_bytes: AtomicU64,
    pub copied_bytes: AtomicU64,
    pub total_files: AtomicU64,
    pub copied_files: AtomicU64,
}
impl Transfer {
    pub fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Cancelled.into());
        }
        Ok(())
    }
    pub fn phase(&self, phase: &'static str) -> Result<()> {
        let mut state = self.state.lock();
        self.check()?;
        state.phase = phase;
        Ok(())
    }
    // The same lock serializes cancellation and the irreversible publication
    // boundary. A cancellation accepted before this point cannot publish.
    pub fn begin_publish(&self) -> Result<()> {
        let mut state = self.state.lock();
        self.check()?;
        state.committed = true;
        state.phase = "publishing";
        Ok(())
    }
    pub fn resume_copy(&self) -> Result<()> {
        let mut state = self.state.lock();
        state.committed = false;
        self.check()?;
        state.phase = "scanning";
        Ok(())
    }
    pub fn cancel(&self) -> bool {
        let state = self.state.lock();
        if state.committed || state.ended.is_some() {
            return false;
        }
        self.cancelled.store(true, Ordering::Release);
        true
    }
    pub fn finish(&self, result: Result<Value>) {
        let mut state = self.state.lock();
        match result {
            Ok(value) => {
                state.phase = if value["cancelled"] == true {
                    "cancelled"
                } else {
                    "completed"
                };
                state.result = Some(value);
            }
            Err(error) => {
                state.phase = "failed";
                state.error = Some(format!("{error:#}").chars().take(2000).collect());
            }
        }
        state.ended = Some(std::time::Instant::now());
    }
    fn active(&self) -> bool {
        self.state.lock().ended.is_none()
    }
    pub fn row(&self) -> Value {
        let state = self.state.lock();
        json!({
            "transfer_id":self.id, "request_id":self.request_id,
            "status":state.phase, "finished":state.ended.is_some(),
            "cancel_requested":self.cancelled.load(Ordering::Acquire),
            "cancellable":!state.committed && state.ended.is_none(),
            "total_bytes":self.total_bytes.load(Ordering::Relaxed),
            "copied_bytes":self.copied_bytes.load(Ordering::Relaxed),
            "total_files":self.total_files.load(Ordering::Relaxed),
            "copied_files":self.copied_files.load(Ordering::Relaxed),
            "result":state.result, "error":state.error
        })
    }
}

#[derive(Default)]
pub(crate) struct Transfers {
    rows: Mutex<Vec<Arc<Transfer>>>,
}
impl Transfers {
    pub fn reserve(
        &self,
        owner: &str,
        request_id: &str,
        tool: &str,
        args: &Value,
    ) -> Result<(Arc<Transfer>, bool)> {
        crate::receipts::MutationReceipts::validate_id(request_id)?;
        let mut rows = self.rows.lock();
        Self::prune_rows(&mut rows);
        if let Some(old) = rows.iter().find(|row| row.request_id == request_id) {
            if old.owner != owner || old.tool != tool || old.args != *args {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    "request_id already belongs to a different file transfer",
                ));
            }
            return Ok((old.clone(), false));
        }
        if rows.iter().filter(|row| row.active()).count() >= 4
            || rows
                .iter()
                .filter(|row| row.owner == owner && row.active())
                .count()
                >= 2
        {
            bail!("file transfer capacity reached");
        }
        if rows.len() >= 64 {
            if let Some(index) = rows.iter().position(|row| !row.active()) {
                rows.remove(index);
            } else {
                bail!("file transfer capacity reached");
            }
        }
        let row = Arc::new(Transfer {
            id: Uuid::new_v4().simple().to_string(),
            owner: owner.into(),
            request_id: request_id.into(),
            tool: tool.into(),
            args: args.clone(),
            state: Mutex::new(State {
                phase: "queued",
                committed: false,
                ended: None,
                result: None,
                error: None,
            }),
            cancelled: AtomicBool::new(false),
            total_bytes: AtomicU64::new(0),
            copied_bytes: AtomicU64::new(0),
            total_files: AtomicU64::new(0),
            copied_files: AtomicU64::new(0),
        });
        rows.push(row.clone());
        Ok((row, true))
    }
    fn prune_rows(rows: &mut Vec<Arc<Transfer>>) {
        rows.retain(|row| {
            row.state
                .lock()
                .ended
                .is_none_or(|time| time.elapsed().as_secs() < 3600)
        });
    }
    pub fn prune(&self) {
        Self::prune_rows(&mut self.rows.lock());
    }
    pub fn get(&self, owner: &str, id: &str) -> Result<Arc<Transfer>> {
        self.rows
            .lock()
            .iter()
            .find(|row| row.owner == owner && row.id == id)
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown transfer_id; live progress does not survive server restart"
                )
            })
    }
    pub fn list(&self, owner: &str) -> Value {
        json!({"transfers":self.rows.lock().iter().filter(|row| row.owner == owner).map(|row| row.row()).collect::<Vec<_>>()})
    }
    pub fn count(&self) -> usize {
        self.rows.lock().iter().filter(|row| row.active()).count()
    }
    pub fn revoke(&self, owner: &str) {
        for row in self.rows.lock().iter().filter(|row| row.owner == owner) {
            row.cancel();
        }
    }
    pub fn cancel_all(&self) {
        for row in self.rows.lock().iter() {
            row.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_commit_boundary_and_owner_scope() -> Result<()> {
        let jobs = Transfers::default();
        let args = json!({"operation":"copy","path":"source","destination":"target"});
        let (job, fresh) = jobs.reserve("a", "transfer-1", "path_operation", &args)?;
        assert!(fresh);
        let (same, fresh) = jobs.reserve("a", "transfer-1", "path_operation", &args)?;
        assert!(!fresh);
        assert_eq!(same.id, job.id);
        assert!(jobs.get("b", &job.id).is_err());
        assert!(
            jobs.reserve("b", "transfer-1", "path_operation", &args)
                .is_err()
        );
        assert!(job.cancel());
        assert!(job.begin_publish().is_err());
        job.finish(Ok(json!({"cancelled":true})));
        assert_eq!(job.row()["status"], "cancelled");
        let (job, _) = jobs.reserve("a", "transfer-2", "path_operation", &args)?;
        job.begin_publish()?;
        assert!(!job.cancel());
        job.finish(Ok(json!({"copied":true})));
        assert_eq!(jobs.count(), 0);
        Ok(())
    }
}
