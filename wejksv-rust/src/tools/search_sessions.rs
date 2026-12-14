//! Owner-scoped, bounded live search sessions. Result cursors refer to
//! immutable captured rows; never rerun a search to continue a page.
use super::{MAX_READ_CHARS, Paths, SearchOptions};
use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use uuid::Uuid;

pub(super) const MAX_SESSION_RESULTS: usize = 5_000;
pub(super) const MAX_SESSION_CHARS: usize = 1_000_000;
const SESSION_TTL: Duration = Duration::from_secs(300);
const MAX_ACTIVE: usize = 4;
const MAX_RETAINED: usize = 8;
const MAX_OWNER: usize = 4;
const MAX_OWNER_ACTIVE: usize = 2;

struct Record {
    display: String,
    data: Value,
    cost: usize,
}

struct Data {
    records: Vec<Record>,
    status: &'static str,
    truncated: bool,
    error: Option<String>,
    warning: Option<String>,
    ended: Option<Instant>,
}

pub(super) struct SearchSession {
    id: String,
    owner: String,
    target: PathBuf,
    canonical: PathBuf,
    query: String,
    data: Mutex<Data>,
    cancel: Notify,
    cancel_requested: AtomicBool,
    changed: Notify,
}

impl SearchSession {
    fn new(owner: &str, target: PathBuf, canonical: PathBuf, query: &str) -> Self {
        Self {
            id: Uuid::new_v4().simple().to_string(),
            owner: owner.to_owned(),
            target,
            canonical,
            query: query.to_owned(),
            data: Mutex::new(Data {
                records: Vec::new(),
                status: "running",
                truncated: false,
                error: None,
                warning: None,
                ended: None,
            }),
            cancel: Notify::new(),
            cancel_requested: AtomicBool::new(false),
            changed: Notify::new(),
        }
    }
    pub(super) fn publish(&self, display: &str, record: &Value, cost: usize) {
        self.data.lock().records.push(Record {
            display: display.to_owned(),
            data: record.clone(),
            cost,
        });
        self.changed.notify_waiters();
    }
    fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::Release);
        self.cancel.notify_one();
        self.changed.notify_waiters();
    }
    pub(super) fn validate_target(&self, paths: &Paths, target: &std::path::Path) -> Result<()> {
        if target != self.target || target.canonicalize()? != self.canonical {
            bail!("search target identity changed; start a new search");
        }
        paths.require_read(target)?;
        paths.require_read(&self.canonical)?;
        if target.is_dir() {
            paths.require_subtree(target, false)?;
        }
        Ok(())
    }
    fn finish(&self, result: Option<Result<Value>>) {
        let mut data = self.data.lock();
        match result {
            None => {
                data.status = "cancelled";
                data.truncated = true;
            }
            Some(Ok(value)) => {
                data.status = "completed";
                data.truncated = value["truncated"].as_bool().unwrap_or(false);
                data.warning = value["warning"].as_str().map(str::to_owned);
                if value["skipped_windows_reserved"] == true && data.warning.is_none() {
                    data.warning = Some("Windows reserved paths were skipped".into());
                }
            }
            Some(Err(error)) => {
                data.status = "failed";
                data.truncated = true;
                data.error = Some(error.to_string().chars().take(2_000).collect());
            }
        }
        data.ended = Some(Instant::now());
        drop(data);
        self.changed.notify_waiters();
    }
    fn status(&self, data: &Data) -> &'static str {
        if data.ended.is_none() && self.cancel_requested.load(Ordering::Acquire) {
            "cancelling"
        } else {
            data.status
        }
    }
    fn summary(&self) -> Value {
        let data = self.data.lock();
        json!({"search_id":self.id,"path":self.target,"status":self.status(&data),
            "available":data.records.len(),"running":data.ended.is_none(),"search_truncated":data.truncated})
    }
    async fn page(
        &self,
        cursor: usize,
        max_results: usize,
        max_chars: usize,
        wait_seconds: u64,
    ) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_seconds.min(10));
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let data = self.data.lock();
                if cursor > data.records.len() {
                    bail!("search cursor is past the available results");
                }
                if cursor < data.records.len()
                    || data.ended.is_some()
                    || wait_seconds == 0
                    || tokio::time::Instant::now() >= deadline
                {
                    let mut matches = Vec::new();
                    let mut structured = Vec::new();
                    let mut chars = 0usize;
                    let cap = max_chars.clamp(1000, MAX_READ_CHARS);
                    for row in data
                        .records
                        .iter()
                        .skip(cursor)
                        .take(max_results.clamp(1, 500))
                    {
                        if row.cost > cap.saturating_sub(chars) {
                            if matches.is_empty() {
                                bail!(
                                    "next search row needs {} chars; increase max_chars (up to {})",
                                    row.cost,
                                    MAX_READ_CHARS
                                );
                            }
                            break;
                        }
                        chars += row.cost;
                        matches.push(row.display.clone());
                        structured.push(row.data.clone());
                    }
                    let next = cursor + matches.len();
                    let mut value = json!({"search_id":self.id,"path":self.target,"query":self.query,
                        "status":self.status(&data),"running":data.ended.is_none(),"available":data.records.len(),
                        "cursor":cursor,"next_cursor":next,"has_more":next<data.records.len(),
                        "count":matches.len(),"matches":matches,"structured_matches":structured,
                        "returned_chars":chars,"search_truncated":data.truncated});
                    if let Some(error) = &data.error {
                        value["error"] = json!(error);
                    }
                    if let Some(warning) = &data.warning {
                        value["warning"] = json!(warning);
                    }
                    return Ok(value);
                }
            }
            let _ = tokio::time::timeout_at(deadline, changed).await;
        }
    }
}

#[derive(Default)]
pub(super) struct SearchSessions {
    rows: Mutex<HashMap<String, Arc<SearchSession>>>,
    active: AtomicUsize,
}

struct ActiveGuard {
    manager: Arc<SearchSessions>,
    session: Arc<SearchSession>,
}
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let unfinished = self.session.data.lock().ended.is_none();
        if unfinished {
            self.session.finish(None);
        }
        self.manager.active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl SearchSessions {
    fn prune_rows(rows: &mut HashMap<String, Arc<SearchSession>>) {
        rows.retain(|_, row| {
            row.data
                .lock()
                .ended
                .is_none_or(|t| t.elapsed() < SESSION_TTL)
        });
    }
    pub(super) fn prune(&self) {
        Self::prune_rows(&mut self.rows.lock());
    }
    pub(super) fn count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
    pub(super) fn revoke(&self, owner: &str) {
        self.rows.lock().retain(|_, row| {
            if row.owner == owner {
                row.request_cancel();
                false
            } else {
                true
            }
        });
    }
    pub(super) fn cancel_all(&self) {
        for row in self.rows.lock().values() {
            row.request_cancel();
        }
    }
    pub(super) fn list(&self, owner: &str) -> Value {
        let mut rows = self.rows.lock();
        Self::prune_rows(&mut rows);
        json!({"search_sessions":rows.values().filter(|s| s.owner == owner).map(|s| s.summary()).collect::<Vec<_>>()})
    }
    pub(super) fn close(&self, owner: &str, id: &str) -> Result<Value> {
        let mut rows = self.rows.lock();
        Self::prune_rows(&mut rows);
        let session = rows
            .get(id)
            .filter(|s| s.owner == owner)
            .cloned()
            .ok_or_else(|| {
                crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::NotFound,
                    "unknown or expired search_id; start a new search",
                )
            })?;
        let running = session.data.lock().ended.is_none();
        if running {
            session.request_cancel();
        }
        rows.remove(id);
        Ok(json!({"search_id":id,"closed":true,"termination_requested":running}))
    }
    fn lookup(&self, owner: &str, id: &str) -> Result<Arc<SearchSession>> {
        let mut rows = self.rows.lock();
        Self::prune_rows(&mut rows);
        rows.get(id)
            .filter(|s| s.owner == owner)
            .cloned()
            .ok_or_else(|| {
                crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::NotFound,
                    "unknown or expired search_id; start a new search",
                )
            })
    }
    pub(super) async fn page(
        &self,
        paths: &Paths,
        owner: &str,
        id: &str,
        cursor: usize,
        max_results: usize,
        max_chars: usize,
        wait_seconds: u64,
        cancel: bool,
    ) -> Result<Value> {
        let session = self.lookup(owner, id)?;
        if cancel {
            session.request_cancel();
        }
        session.validate_target(paths, &session.target)?;
        session
            .page(cursor, max_results, max_chars, wait_seconds)
            .await
    }
    pub(super) async fn start(
        self: &Arc<Self>,
        paths: Paths,
        owner: &str,
        query: &str,
        path: Option<&str>,
        glob: Option<&str>,
        regex: bool,
        max_results: usize,
        max_chars: usize,
        options: SearchOptions<'_>,
    ) -> Result<Value> {
        if query.is_empty() || query.len() > 64 * 1024 {
            bail!("search query must contain 1 to 65536 UTF-8 bytes");
        }
        let target = paths.resolve(path)?;
        paths.require_read(&target)?;
        if target.is_dir() {
            paths.require_subtree(&target, false)?;
        }
        let canonical = target.canonicalize()?;
        paths.require_read(&canonical)?;
        let target_arg = target
            .to_str()
            .context("search path is not valid Unicode")?
            .to_owned();
        let session = Arc::new(SearchSession::new(owner, target, canonical, query));
        {
            let mut rows = self.rows.lock();
            Self::prune_rows(&mut rows);
            if self.count() >= MAX_ACTIVE
                || rows.len() >= MAX_RETAINED
                || rows.values().filter(|s| s.owner == owner).count() >= MAX_OWNER
                || rows
                    .values()
                    .filter(|s| s.owner == owner && s.data.lock().ended.is_none())
                    .count()
                    >= MAX_OWNER_ACTIVE
            {
                bail!(
                    "search session capacity reached; close an existing search or wait for completed sessions to expire"
                );
            }
            self.active.fetch_add(1, Ordering::AcqRel);
            rows.insert(session.id.clone(), session.clone());
        }
        let guard = ActiveGuard {
            manager: self.clone(),
            session: session.clone(),
        };
        let work = session.clone();
        let query = query.to_owned();
        let glob = glob.map(str::to_owned);
        let case = options.case.map(str::to_owned);
        let globs = options
            .globs
            .iter()
            .map(|g| (*g).to_owned())
            .collect::<Vec<_>>();
        let (whole_word, include_hidden, max_depth, column) = (
            options.whole_word,
            options.include_hidden,
            options.max_depth,
            options.column,
        );
        tokio::spawn(async move {
            let _guard = guard;
            let options = SearchOptions {
                case: case.as_deref(),
                globs: globs.iter().map(String::as_str).collect(),
                whole_word,
                include_hidden,
                max_depth,
                column,
                structured: true,
            };
            let result = tokio::select! {
                biased;
                _ = work.cancel.notified() => None,
                result = paths.search_options_inner(&query, Some(&target_arg), glob.as_deref(), regex,
                    max_results, max_chars, options, Some(&work)) => Some(result),
            };
            work.finish(result);
        });
        session.page(0, 100, MAX_READ_CHARS, 0).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn search_session_pages_are_stable_and_owner_scoped() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-search-session-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let state = root.with_extension("state");
        let project = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap();
        let paths = Paths::new(root.clone(), project, state.clone());
        if paths.rg.is_none() {
            std::fs::remove_dir_all(root)?;
            std::fs::remove_dir_all(state)?;
            return Ok(());
        }
        let file = root.join("search.txt");
        std::fs::write(&file, "needle 한글\n".repeat(850))?;
        let first = paths
            .start_search_session(
                "owner-a",
                "needle",
                Some(file.to_str().unwrap()),
                None,
                false,
                700,
                1_000_000,
                SearchOptions::default(),
            )
            .await?;
        let id = first["search_id"].as_str().unwrap().to_owned();
        assert!(
            paths
                .search_session_page("owner-b", &id, 0, 10, 50_000, 0, false)
                .await
                .is_err()
        );
        assert!(
            paths.list_search_sessions("owner-b")["search_sessions"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut cursor = 0;
        let mut line_numbers = Vec::new();
        loop {
            let page = paths
                .search_session_page("owner-a", &id, cursor, 37, 50_000, 1, false)
                .await?;
            assert_eq!(page["cursor"], cursor);
            for record in page["structured_matches"].as_array().unwrap() {
                line_numbers.push(record["line_number"].as_u64().unwrap());
            }
            cursor = page["next_cursor"].as_u64().unwrap() as usize;
            if page["running"] == false && page["has_more"] == false {
                assert_eq!(page["status"], "completed", "{page}");
                assert_eq!(page["search_truncated"], true);
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
        }
        assert_eq!(line_numbers, (1..=700).collect::<Vec<_>>());
        std::fs::write(&file, "different")?;
        let reread = paths
            .search_session_page("owner-a", &id, 0, 1, 50_000, 0, false)
            .await?;
        assert_eq!(reread["structured_matches"][0]["line_text"], "needle 한글");
        paths.revoke_directory_snapshots("owner-a");
        assert!(
            paths
                .search_session_page("owner-a", &id, 0, 1, 50_000, 0, false)
                .await
                .is_err()
        );
        std::fs::remove_dir_all(root)?;
        std::fs::remove_dir_all(state)?;
        Ok(())
    }

    #[tokio::test]
    async fn session_cancel_signal_and_output_budget() -> Result<()> {
        let target = std::env::temp_dir();
        let session = SearchSession::new("owner", target.clone(), target, "query");
        session.publish("line one", &json!({"line_number":1}), 1000);
        session.publish("line two", &json!({"line_number":2}), 1000);
        let page = session.page(0, 10, 1000, 0).await?;
        assert_eq!(page["count"], 1);
        assert_eq!(page["next_cursor"], 1);
        assert_eq!(page["has_more"], true);
        session.request_cancel();
        tokio::time::timeout(Duration::from_secs(1), session.cancel.notified()).await?;
        assert_eq!(session.page(1, 1, 1000, 0).await?["status"], "cancelling");
        session.finish(None);
        let page = session.page(2, 1, 1000, 0).await?;
        assert_eq!(page["status"], "cancelled");
        assert_eq!(page["search_truncated"], true);
        assert_eq!(page["running"], false);
        Ok(())
    }
}
