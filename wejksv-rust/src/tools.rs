pub(crate) mod browser_control;
pub(crate) mod desktop;
pub(crate) mod document_operations;
pub(crate) mod documents;
mod process;
pub(crate) mod professional;
pub(crate) mod project_analysis;
pub(crate) mod project_review;
mod search_json;
mod search_sessions;
pub(crate) mod security;
pub(crate) mod system_control;
pub(crate) mod task_plan;
mod text_window;
pub(crate) mod transfer_recovery;
pub(crate) mod transfers;
pub(crate) mod visual_output;
use crate::{
    config::PathRule,
    instructions,
    state::now,
    storage::{JsonStore, atomic_write_checked, check_file_state, file_state, sha256},
};
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use path_clean::PathClean;
pub(crate) use process::Launch;
pub(crate) use process::terminal_available;
use process::{
    Capture, NoWindow, Utf8StreamDecoder, command_limited, drain_capture, finish_limited_child,
    git_piece, sanitize_env, spawn_capture, spawn_managed,
};
pub use process::{Processes, environment_self_check, process_isolation_mode};
#[cfg(test)]
use process::{blocked_env_name, bounded, compress_repeated_lines};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{HashMap, VecDeque},
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
pub(crate) use text_window::ReadOptions;
use tokio::{io::AsyncReadExt, process::Command};
use uuid::Uuid;

pub const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TOOL_OUTPUT: usize = 200_000;
pub const MAX_READ_CHARS: usize = 50_000;
const MAX_WORKSPACES: usize = 128;
pub const WORKSPACE_TTL_SECONDS: u64 = 86_400;
const MAX_UNDO_ENTRIES: usize = 32;
const MAX_UNDO_BYTES: usize = 16 * 1024 * 1024;
pub const UNDO_TTL_SECONDS: u64 = 86_400;

#[derive(Default)]
pub(crate) struct SearchOptions<'a> {
    pub case: Option<&'a str>,
    pub whole_word: bool,
    pub include_hidden: bool,
    pub max_depth: Option<usize>,
    pub globs: Vec<&'a str>,
    pub column: bool,
    pub structured: bool,
}

#[derive(Default)]
pub(crate) struct DirectoryOptions<'a> {
    pub entry_type: Option<&'a str>,
    pub name_contains: Option<&'a str>,
    pub descending: bool,
    pub listing_hash: bool,
    pub expected_listing_sha256: Option<&'a str>,
    pub snapshot: bool,
    pub snapshot_id: Option<&'a str>,
    pub owner: Option<&'a str>,
}

// Selection avoids sorting entries outside the requested page. The ordinal
// makes equal case-folded keys match the previous stable sort's ordering.
fn sorted_page<T>(
    rows: &mut [T],
    offset: usize,
    end: usize,
    compare: impl Fn(&T, &T) -> Ordering + Copy,
) -> &[T] {
    if offset == end {
        return &rows[offset..end];
    }
    if end < rows.len() {
        rows.select_nth_unstable_by(end, compare);
    }
    let prefix = &mut rows[..end];
    if offset != 0 {
        prefix.select_nth_unstable_by(offset, compare);
    }
    let page = &mut prefix[offset..];
    page.sort_unstable_by(compare);
    page
}

#[cfg_attr(test, derive(Clone))]
struct DirectoryRow {
    name: OsString,
    folded: String,
    kind: &'static str,
    ordinal: usize,
}

const DIRECTORY_SNAPSHOT_TTL: u64 = 120;
const DIRECTORY_SNAPSHOT_MAX_ROWS: usize = 100_000;
const DIRECTORY_SNAPSHOT_MAX_BYTES: usize = 16 * 1024 * 1024;
const DIRECTORY_SNAPSHOT_TOTAL_BYTES: usize = 32 * 1024 * 1024;

struct DirectorySnapshot {
    owner: String,
    target: PathBuf,
    canonical: PathBuf,
    rows: Vec<DirectoryRow>,
    hash: String,
    created: Instant,
    bytes: usize,
}

#[derive(Default)]
struct DirectorySnapshots {
    rows: Mutex<HashMap<String, Arc<DirectorySnapshot>>>,
}

impl DirectorySnapshots {
    fn prune(rows: &mut HashMap<String, Arc<DirectorySnapshot>>) {
        rows.retain(|_, snapshot| {
            snapshot.created.elapsed() < Duration::from_secs(DIRECTORY_SNAPSHOT_TTL)
        });
    }
    fn insert(&self, snapshot: DirectorySnapshot) -> Result<(String, Arc<DirectorySnapshot>)> {
        let mut rows = self.rows.lock();
        Self::prune(&mut rows);
        let bytes = rows.values().map(|s| s.bytes).sum::<usize>();
        if rows.len() >= 8
            || rows.values().filter(|s| s.owner == snapshot.owner).count() >= 4
            || bytes.saturating_add(snapshot.bytes) > DIRECTORY_SNAPSHOT_TOTAL_BYTES
        {
            bail!(
                "directory snapshot capacity reached; retry after expiry or use regular pagination"
            );
        }
        let id = Uuid::new_v4().simple().to_string();
        let snapshot = Arc::new(snapshot);
        rows.insert(id.clone(), snapshot.clone());
        Ok((id, snapshot))
    }
    fn get(&self, owner: &str, id: &str) -> Result<Arc<DirectorySnapshot>> {
        let mut rows = self.rows.lock();
        Self::prune(&mut rows);
        rows.get(id)
            .filter(|s| s.owner == owner)
            .cloned()
            .ok_or_else(|| {
                crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::NotFound,
                    "unknown or expired directory snapshot; start a new listing",
                )
            })
    }
    fn revoke(&self, owner: &str) {
        self.rows
            .lock()
            .retain(|_, snapshot| snapshot.owner != owner);
    }
}

fn directory_order(a: &DirectoryRow, b: &DirectoryRow) -> Ordering {
    (a.kind != "directory", &a.folded, a.ordinal).cmp(&(
        b.kind != "directory",
        &b.folded,
        b.ordinal,
    ))
}

#[derive(Clone, Serialize, Deserialize)]
struct WorkspaceRecord {
    root: PathBuf,
    instructions_digest: String,
    last_seen: u64,
}

struct Workspaces {
    rows: Mutex<HashMap<String, WorkspaceRecord>>,
    store: JsonStore,
}

#[derive(Serialize)]
struct UndoChange {
    path: PathBuf,
    #[serde(rename = "before_base64", serialize_with = "serialize_before")]
    before: Option<Vec<u8>>,
    after_sha256: Option<String>,
}

#[derive(Serialize)]
struct UndoRecord {
    id: String,
    created_at: u64,
    changes: Vec<UndoChange>,
    stored_bytes: usize,
    instructions_digest: String,
}

#[derive(Deserialize)]
struct UndoChangeDisk {
    path: PathBuf,
    before_base64: Option<String>,
    after_sha256: Option<String>,
}

#[derive(Deserialize)]
struct UndoRecordDisk {
    id: String,
    created_at: u64,
    changes: Vec<UndoChangeDisk>,
    stored_bytes: usize,
    instructions_digest: String,
}

#[derive(Default)]
struct UndoInner {
    rows: VecDeque<Arc<UndoRecord>>,
    stored_bytes: usize,
}

struct EditHistory {
    inner: Mutex<UndoInner>,
    store: JsonStore,
}

#[derive(Clone)]
pub struct Paths {
    pub base: PathBuf,
    pub rg: Option<PathBuf>,
    workspaces: Arc<Workspaces>,
    edits: Arc<EditHistory>,
    pub(crate) recovery: Arc<crate::recovery::Recovery>,
    pub(crate) transfer_recovery: Arc<transfer_recovery::Recovery>,
    pub(crate) task_plans: Arc<task_plan::Plans>,
    path_rules: Arc<Vec<PathRule>>,
    directory_snapshots: Arc<DirectorySnapshots>,
    search_sessions: Arc<search_sessions::SearchSessions>,
    pub(crate) transfers: Arc<transfers::Transfers>,
}

impl Workspaces {
    fn load(state_path: PathBuf) -> Self {
        let timestamp = now();
        let (store, loaded) =
            JsonStore::load::<HashMap<String, WorkspaceRecord>>(state_path, 16 * 1024 * 1024);
        let mut rows = loaded.unwrap_or_default();
        let original_count = rows.len();
        rows.retain(|_, row| {
            timestamp.saturating_sub(row.last_seen) <= WORKSPACE_TTL_SECONDS && row.root.is_dir()
        });
        while rows.len() > MAX_WORKSPACES {
            let Some(oldest) = rows
                .iter()
                .min_by_key(|(_, row)| row.last_seen)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            rows.remove(&oldest);
        }
        let state = Self {
            rows: Mutex::new(rows),
            store,
        };
        if !state.store.available() {
            eprintln!("warning: workspace history unavailable; original file preserved");
        } else if state.rows.lock().len() != original_count {
            let _ = state.persist();
        }
        state
    }
    fn persist(&self) -> Result<()> {
        self.store.save(&*self.rows.lock())
    }
}

fn serialize_before<S: serde::Serializer>(
    before: &Option<Vec<u8>>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    match before {
        Some(bytes) => {
            serializer.collect_str(&base64::display::Base64Display::new(bytes, &STANDARD))
        }
        None => serializer.serialize_none(),
    }
}

impl UndoRecordDisk {
    fn into_record(self) -> Option<UndoRecord> {
        if self.id.len() != 12
            || !self.id.bytes().all(|b| b.is_ascii_hexdigit())
            || self.changes.is_empty()
            || self.changes.len() > 400
        {
            return None;
        }
        let mut seen = std::collections::HashSet::new();
        let mut changes = Vec::with_capacity(self.changes.len());
        let mut stored_bytes = 0usize;
        for change in self.changes {
            if !change.path.is_absolute()
                || !seen.insert(change.path.to_string_lossy().to_lowercase())
                || change
                    .after_sha256
                    .as_ref()
                    .is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return None;
            }
            let before = match change.before_base64 {
                Some(encoded) => {
                    let decoded = STANDARD.decode(encoded).ok()?;
                    if decoded.len() > MAX_TEXT_BYTES {
                        return None;
                    }
                    stored_bytes = stored_bytes.saturating_add(decoded.len());
                    if stored_bytes > MAX_UNDO_BYTES {
                        return None;
                    }
                    Some(decoded)
                }
                None => None,
            };
            changes.push(UndoChange {
                path: change.path,
                before,
                after_sha256: change.after_sha256,
            });
        }
        if self.stored_bytes != stored_bytes {
            return None;
        }
        Some(UndoRecord {
            id: self.id,
            created_at: self.created_at,
            changes,
            stored_bytes,
            instructions_digest: self.instructions_digest,
        })
    }
}

impl EditHistory {
    fn load(state_path: PathBuf) -> Self {
        let timestamp = now();
        let (store, loaded) = JsonStore::load::<Vec<UndoRecordDisk>>(state_path, 64 * 1024 * 1024);
        let rows = loaded.unwrap_or_default();
        let original_count = rows.len();
        let mut inner = UndoInner::default();
        let mut ids = std::collections::HashSet::new();
        for record in rows {
            if timestamp.saturating_sub(record.created_at) > UNDO_TTL_SECONDS {
                continue;
            }
            if let Some(record) = record.into_record() {
                if !ids.insert(record.id.clone()) {
                    store.invalidate();
                    continue;
                }
                inner.stored_bytes = inner.stored_bytes.saturating_add(record.stored_bytes);
                inner.rows.push_back(Arc::new(record));
            } else {
                store.invalidate();
            }
        }
        Self::prune_locked(&mut inner, timestamp);
        let changed = inner.rows.len() != original_count;
        let state = Self {
            inner: Mutex::new(inner),
            store,
        };
        if !state.store.available() {
            eprintln!("warning: undo history unavailable; original file preserved");
        } else if changed {
            let _ = state.persist_locked(&state.inner.lock());
        }
        state
    }

    fn prune_locked(inner: &mut UndoInner, timestamp: u64) {
        while inner
            .rows
            .front()
            .is_some_and(|record| timestamp.saturating_sub(record.created_at) > UNDO_TTL_SECONDS)
        {
            if let Some(removed) = inner.rows.pop_front() {
                inner.stored_bytes = inner.stored_bytes.saturating_sub(removed.stored_bytes);
            }
        }
        while inner.rows.len() > MAX_UNDO_ENTRIES || inner.stored_bytes > MAX_UNDO_BYTES {
            if let Some(removed) = inner.rows.pop_front() {
                inner.stored_bytes = inner.stored_bytes.saturating_sub(removed.stored_bytes);
            } else {
                break;
            }
        }
    }

    fn persist_locked(&self, inner: &UndoInner) -> Result<()> {
        // Borrow existing records; base64 is emitted directly by the serializer.
        let rows = inner.rows.iter().map(Arc::as_ref).collect::<Vec<_>>();
        self.store.save(&rows)
    }
}

impl Paths {
    #[cfg(test)]
    pub fn new(base: PathBuf, exe_dir: &Path, state_dir: PathBuf) -> Self {
        Self::new_with_rules(base, exe_dir, state_dir, Vec::new())
    }

    pub fn new_with_rules(
        base: PathBuf,
        exe_dir: &Path,
        state_dir: PathBuf,
        path_rules: Vec<PathRule>,
    ) -> Self {
        let rg = bundled_ripgrep(exe_dir).or_else(|| find_in_path("rg.exe"));
        let _ = fs::create_dir_all(&state_dir);
        Self {
            base,
            rg,
            workspaces: Arc::new(Workspaces::load(state_dir.join("workspaces.json"))),
            edits: Arc::new(EditHistory::load(state_dir.join("undo.json"))),
            recovery: Arc::new(crate::recovery::Recovery::load(
                state_dir.join("interrupted-edit.bin"),
            )),
            transfer_recovery: Arc::new(transfer_recovery::Recovery::load(
                state_dir.join("interrupted-transfer.json"),
            )),
            task_plans: Arc::new(task_plan::Plans::load(state_dir.join("task-plans.json"))),
            path_rules: Arc::new(path_rules),
            directory_snapshots: Arc::new(DirectorySnapshots::default()),
            search_sessions: Arc::new(search_sessions::SearchSessions::default()),
            transfers: Arc::new(transfers::Transfers::default()),
        }
    }

    pub(crate) fn revoke_directory_snapshots(&self, owner: &str) {
        self.directory_snapshots.revoke(owner);
        self.search_sessions.revoke(owner);
        self.transfers.revoke(owner);
    }

    pub(crate) fn active_searches(&self) -> usize {
        self.search_sessions.count()
    }
    pub(crate) fn maintain_searches(&self) {
        self.search_sessions.prune();
        self.transfers.prune();
    }
    pub(crate) fn cancel_searches(&self) {
        self.search_sessions.cancel_all();
        self.transfers.cancel_all();
    }
    pub(crate) fn list_search_sessions(&self, owner: &str) -> Value {
        self.search_sessions.list(owner)
    }
    pub(crate) fn close_search_session(&self, owner: &str, id: &str) -> Result<Value> {
        self.search_sessions.close(owner, id)
    }
    pub(crate) async fn start_search_session(
        &self,
        owner: &str,
        query: &str,
        path: Option<&str>,
        glob: Option<&str>,
        regex: bool,
        max_results: usize,
        max_chars: usize,
        options: SearchOptions<'_>,
    ) -> Result<Value> {
        self.search_sessions
            .start(
                self.clone(),
                owner,
                query,
                path,
                glob,
                regex,
                max_results,
                max_chars,
                options,
            )
            .await
    }
    pub(crate) async fn search_session_page(
        &self,
        owner: &str,
        id: &str,
        cursor: usize,
        max_results: usize,
        max_chars: usize,
        wait_seconds: u64,
        cancel: bool,
    ) -> Result<Value> {
        self.search_sessions
            .page(
                self,
                owner,
                id,
                cursor,
                max_results,
                max_chars,
                wait_seconds,
                cancel,
            )
            .await
    }

    pub(crate) fn policy_path(path: &Path) -> PathBuf {
        if path.exists() {
            return path.canonicalize().unwrap_or_else(|_| path.clean());
        }
        let mut current = path;
        let mut suffix = Vec::new();
        while !current.exists() {
            if let Some(name) = current.file_name() {
                suffix.push(name.to_os_string());
            }
            let Some(parent) = current.parent() else {
                return path.clean();
            };
            current = parent;
        }
        let mut resolved = current.canonicalize().unwrap_or_else(|_| current.clean());
        for part in suffix.into_iter().rev() {
            resolved.push(part);
        }
        resolved.clean()
    }

    fn allowed(&self, path: &Path, write: bool) -> bool {
        if self.path_rules.is_empty() {
            return true;
        }
        let target = Self::policy_path(path);
        self.path_rules
            .iter()
            .filter(|rule| path_within(&target, &Self::policy_path(&rule.path)))
            .max_by_key(|rule| Self::policy_path(&rule.path).components().count())
            .is_none_or(|rule| if write { rule.write } else { rule.read })
    }

    pub fn require_read(&self, path: &Path) -> Result<()> {
        if self.allowed(path, false) {
            return Ok(());
        }
        Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            format!("path read access is denied: {}", path.display()),
        ))
    }

    pub fn require_write(&self, path: &Path) -> Result<()> {
        self.recovery.require_not_reserved(path)?;
        self.transfer_recovery.require_not_reserved(path)?;
        self.task_plans.require_not_reserved(path, false)?;
        if self.allowed(path, true) {
            return Ok(());
        }
        Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            format!("path write access is denied: {}", path.display()),
        ))
    }

    fn require_subtree(&self, root: &Path, write: bool) -> Result<()> {
        if write {
            self.require_write(root)?;
            self.transfer_recovery.require_subtree_not_reserved(root)?;
            self.task_plans.require_not_reserved(root, true)?;
        } else {
            self.require_read(root)?;
        }
        let canonical = Self::policy_path(root);
        for rule in self.path_rules.iter() {
            if if write { rule.write } else { rule.read } {
                continue;
            }
            if path_within(&rule.path, root)
                || path_within(&Self::policy_path(&rule.path), &canonical)
            {
                bail!(
                    "recursive {} would include a restricted path: {}",
                    if write { "write" } else { "read" },
                    rule.path.display()
                );
            }
        }
        Ok(())
    }

    fn require_nonoverlapping_paths(&self, source: &Path, destination: &Path) -> Result<()> {
        let source = Self::policy_path(source);
        let destination = Self::policy_path(destination);
        if path_within(&source, &destination) || path_within(&destination, &source) {
            bail!("source and destination must not overlap")
        }
        Ok(())
    }

    pub fn scoped_path(&self, root: &Path, value: &str) -> Result<PathBuf> {
        let candidate = if Path::new(value).is_absolute() {
            PathBuf::from(value)
        } else {
            root.join(value)
        };
        let canonical_root = Self::policy_path(root);
        let canonical_candidate = Self::policy_path(&candidate);
        if !path_within(&canonical_candidate, &canonical_root) {
            bail!("path escapes the workflow root: {value}")
        }
        Ok(canonical_candidate)
    }

    pub fn policy_state(&self) -> Value {
        json!({
            "restricted": !self.path_rules.is_empty(),
            "rules": self.path_rules.iter().map(|rule| json!({
                "path": rule.path.display().to_string(),
                "read": rule.read,
                "write": rule.write
            })).collect::<Vec<_>>()
        })
    }
    pub fn resolve(&self, value: Option<&str>) -> Result<PathBuf> {
        use crate::tool_error::{ToolErrorKind, user};
        let invalid = |message: String| user(ToolErrorKind::InvalidInput, message);
        if let Some(value) = value {
            if value.contains('\0') || value.trim().is_empty() {
                return Err(invalid(
                    "path must be nonempty and must not contain a NUL character".into(),
                ));
            }
            #[cfg(windows)]
            {
                let raw = value.as_bytes();
                if raw.len() >= 2
                    && raw[0].is_ascii_alphabetic()
                    && raw[1] == b':'
                    && !matches!(raw.get(2), Some(b'/' | b'\\'))
                {
                    return Err(invalid("drive-relative paths are ambiguous; use a full drive path such as D:\\project or a workspace reference".into()));
                }
            }
        }
        if let Some(value) = value
            && let Some((workspace_id, relative)) = workspace_reference(value)
        {
            if !self.workspaces.store.available() {
                bail!(
                    "workspace history unavailable; use an explicit path or inspect the local workspace state"
                );
            }
            let timestamp = now();
            let (resolved, should_persist) = {
                let mut rows = self.workspaces.rows.lock();
                let before = rows.len();
                rows.retain(|_, row| {
                    timestamp.saturating_sub(row.last_seen) <= WORKSPACE_TTL_SECONDS
                });
                let mut should_persist = rows.len() != before;
                let resolved = if let Some(row) = rows.get_mut(workspace_id) {
                    let candidate = if relative.is_empty() {
                        row.root.clone()
                    } else {
                        row.root.join(relative).clean()
                    };
                    if !path_within(&candidate, &row.root)
                        || !path_within(
                            &Self::policy_path(&candidate),
                            &Self::policy_path(&row.root),
                        )
                    {
                        Err(invalid(format!(
                            "workspace path escapes its root; use a path within @{workspace_id}/"
                        )))
                    } else {
                        should_persist |= timestamp.saturating_sub(row.last_seen) >= 60;
                        row.last_seen = timestamp;
                        Ok(candidate)
                    }
                } else {
                    Err(user(
                        ToolErrorKind::NotFound,
                        format!(
                            "unknown or expired workspace @{workspace_id}/; reopen the workspace"
                        ),
                    ))
                };
                (resolved, should_persist)
            };
            if should_persist {
                self.workspaces.persist()?;
            }
            return resolved;
        }
        let raw = value.map(expand_home).unwrap_or_else(|| self.base.clone());
        Ok(if raw.is_absolute() {
            raw.clean()
        } else {
            self.base.join(raw).clean()
        })
    }
    pub fn open_workspace(&self, value: &str, first_page_entries: Option<usize>) -> Result<Value> {
        self.open_workspace_options(value, first_page_entries, None)
    }
    pub fn open_workspace_options(
        &self,
        value: &str,
        first_page_entries: Option<usize>,
        analysis: Option<project_analysis::Options>,
    ) -> Result<Value> {
        if !self.workspaces.store.available() {
            bail!("workspace storage unavailable; existing state preserved")
        }
        self.workspaces.store.verify()?;
        let requested = self.resolve(Some(value))?;
        self.require_read(&requested)?;
        if !requested.is_dir() {
            bail!("{} is not a directory", requested.display())
        }
        let root = requested.canonicalize().unwrap_or(requested);
        let first_page = if let Some(limit) = first_page_entries {
            Some(self.directory_page(&root, limit.clamp(1, 50), None, false)?)
        } else {
            None
        };
        let context = self.instruction_context(std::slice::from_ref(&root))?;
        let digest = context["digest"].as_str().unwrap_or("").to_string();
        let normalized = root.display().to_string().to_lowercase();
        let id = sha256(normalized.as_bytes())[..10].to_string();
        let timestamp = now();
        let mut rows = self.workspaces.rows.lock();
        rows.retain(|_, row| timestamp.saturating_sub(row.last_seen) <= WORKSPACE_TTL_SECONDS);
        let reused = rows.contains_key(&id);
        if !reused
            && rows.len() >= MAX_WORKSPACES
            && let Some(oldest) = rows
                .iter()
                .min_by_key(|(_, row)| row.last_seen)
                .map(|(key, _)| key.clone())
        {
            rows.remove(&oldest);
        }
        rows.insert(
            id.clone(),
            WorkspaceRecord {
                root: root.clone(),
                instructions_digest: digest,
                last_seen: timestamp,
            },
        );
        drop(rows);
        self.workspaces.persist()?;
        let mut workspace = json!({
            "workspace_id":id,
            "root":root.display().to_string(),
            "path_prefix":format!("@{id}/"),
            "reused":reused,
            "expires_after_seconds":WORKSPACE_TTL_SECONDS,
            "instructions":context
        });
        if let Some(page) = first_page {
            workspace["first_page"] = page;
        }
        if let Some(options) = analysis {
            workspace["project_analysis"] = project_analysis::inspect(self, value, options)?;
        }
        Ok(workspace)
    }
    pub(crate) fn inspect_project(
        &self,
        value: &str,
        options: project_analysis::Options,
    ) -> Result<Value> {
        project_analysis::inspect(self, value, options)
    }
    fn workspace_for(&self, value: Option<&str>) -> Option<WorkspaceRecord> {
        if !self.workspaces.store.available() {
            return None;
        }
        let (id, _) = workspace_reference(value?)?;
        self.workspaces.rows.lock().get(id).cloned()
    }
    fn attach_context(
        &self,
        mut result: Value,
        value: Option<&str>,
        target: &Path,
    ) -> Result<Value> {
        let context = self.instruction_context(std::slice::from_ref(&target.to_path_buf()))?;
        let Some(workspace) = self.workspace_for(value) else {
            if context["found"] == true {
                result["agents_md"] = instructions::summary(&context);
            }
            return Ok(result);
        };
        if context["digest"].as_str().unwrap_or("") != workspace.instructions_digest {
            let object = result.as_object_mut().unwrap();
            object.insert("agents_changed".into(), json!(true));
            object.insert("agents_md".into(), instructions::summary(&context));
        }
        Ok(result)
    }
    pub(crate) fn require_context(
        &self,
        references: &[&str],
        paths: &[PathBuf],
        provided: Option<&str>,
    ) -> Result<Value> {
        let context = self.instruction_context(paths)?;
        if context["found"].as_bool() != Some(true) || context["digest"].as_str() == provided {
            return Ok(context);
        }
        let current = context["digest"].as_str().unwrap_or("");
        let workspace_ok = !references.is_empty()
            && references.iter().all(|value| {
                self.workspace_for(Some(value)).is_some_and(|workspace| {
                    workspace.instructions_digest == current
                        && paths.iter().all(|path| path_within(path, &workspace.root))
                })
            });
        if workspace_ok {
            return Ok(context);
        }
        let names = context["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["path"].as_str())
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "AGENTS.md instructions have not been read or changed after they were read. Reopen the workspace or call project_instructions for {names}, then retry with instructions_digest."
        )
    }
    pub fn roots(&self) -> Vec<String> {
        #[cfg(windows)]
        {
            (b'A'..=b'Z')
                .map(|c| format!("{}:\\", c as char))
                .filter(|p| Path::new(p).exists() && self.allowed(Path::new(p), false))
                .collect()
        }
        #[cfg(not(windows))]
        {
            if self.allowed(Path::new("/"), false) {
                vec!["/".into()]
            } else {
                Vec::new()
            }
        }
    }
    pub fn project_instructions(&self, values: &[String], known: Option<&str>) -> Result<Value> {
        let paths = if values.is_empty() {
            vec![self.base.clone()]
        } else {
            values
                .iter()
                .map(|p| self.resolve(Some(p)))
                .collect::<Result<Vec<_>>>()?
        };
        for path in &paths {
            self.require_read(path)?;
        }
        let mut ctx = self.instruction_context(&paths)?;
        if known == ctx["digest"].as_str() {
            let mut s = instructions::summary(&ctx);
            s.as_object_mut()
                .unwrap()
                .insert("unchanged".into(), json!(true));
            Ok(s)
        } else {
            ctx.as_object_mut()
                .unwrap()
                .insert("unchanged".into(), json!(false));
            Ok(ctx)
        }
    }
    pub(crate) fn instruction_context(&self, paths: &[PathBuf]) -> Result<Value> {
        instructions::context_checked(paths, |path| self.require_read(path))
    }
    #[cfg(test)]
    pub fn list_directory(
        &self,
        value: Option<&str>,
        max: usize,
        cursor: Option<&str>,
        details: bool,
    ) -> Result<Value> {
        self.list_directory_options(value, max, cursor, details, DirectoryOptions::default())
    }

    pub(crate) fn list_directory_options(
        &self,
        value: Option<&str>,
        max: usize,
        cursor: Option<&str>,
        details: bool,
        options: DirectoryOptions<'_>,
    ) -> Result<Value> {
        let target = if let Some(id) = options.snapshot_id {
            let owner = options.owner.context("snapshot owner missing")?;
            let snapshot = self.directory_snapshots.get(owner, id)?;
            if value.is_some() && self.resolve(value)? != snapshot.target {
                bail!("snapshot path differs from captured directory");
            }
            snapshot.target.clone()
        } else {
            self.resolve(value)?
        };
        let page = self.directory_page_options(&target, max, cursor, details, options)?;
        self.attach_context(page, value, &target)
    }

    fn directory_page(
        &self,
        target: &Path,
        max: usize,
        cursor: Option<&str>,
        details: bool,
    ) -> Result<Value> {
        self.directory_page_options(target, max, cursor, details, DirectoryOptions::default())
    }

    fn directory_page_options(
        &self,
        target: &Path,
        max: usize,
        cursor: Option<&str>,
        details: bool,
        options: DirectoryOptions<'_>,
    ) -> Result<Value> {
        self.require_read(target)?;
        if !target.is_dir() {
            bail!("{} is not a directory", target.display())
        }
        let offset = cursor.unwrap_or("0").parse::<usize>().map_err(|_| {
            crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "cursor must be a non-negative integer string",
            )
        })?;
        let limit = max.clamp(1, 1_000);
        if let Some(id) = options.snapshot_id {
            if options.snapshot
                || options.entry_type.is_some()
                || options.name_contains.is_some()
                || options.descending
                || options.expected_listing_sha256.is_some()
            {
                bail!(
                    "snapshot continuation uses captured filters; omit snapshot, filters and expected hash"
                );
            }
            let owner = options.owner.context("snapshot owner missing")?;
            let snapshot = self.directory_snapshots.get(owner, id)?;
            if snapshot.target != target || target.canonicalize()? != snapshot.canonical {
                bail!("snapshot directory identity changed; start a new listing");
            }
            let total = snapshot.rows.len();
            if offset > total {
                bail!("cursor is past the end of the directory snapshot");
            }
            let end = offset.saturating_add(limit).min(total);
            let mut result = Self::render_directory_slice(
                target,
                &snapshot.rows[offset..end],
                total,
                end,
                details,
            );
            result["listing_sha256"] = json!(snapshot.hash);
            result["snapshot_id"] = json!(id);
            result["snapshot_expires_in_seconds"] =
                json!(DIRECTORY_SNAPSHOT_TTL.saturating_sub(snapshot.created.elapsed().as_secs()));
            result["snapshot_metadata_live"] = json!(details);
            return Ok(result);
        }
        if options.snapshot && offset != 0 {
            bail!("start a directory snapshot with cursor omitted");
        }
        let snapshot_identity = if options.snapshot {
            let canonical = target.canonicalize()?;
            self.require_read(&canonical)?;
            Some(canonical)
        } else {
            None
        };
        let filter_type = options.entry_type.unwrap_or("all");
        if !matches!(
            filter_type,
            "all" | "file" | "directory" | "symlink" | "other"
        ) || options
            .name_contains
            .is_some_and(|s| s.contains('\0') || s.len() > 4096)
        {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "Invalid directory entry_type or name_contains filter",
            ));
        }
        let needle = options.name_contains.map(str::to_lowercase);
        let mut rows = Vec::new();
        let mut snapshot_bytes = 0usize;
        for (ordinal, item) in fs::read_dir(target)?.enumerate() {
            let item = item?;
            let kind = item
                .file_type()
                .ok()
                .map(|file_type| {
                    if file_type.is_symlink() {
                        "symlink"
                    } else if file_type.is_dir() {
                        "directory"
                    } else if file_type.is_file() {
                        "file"
                    } else {
                        "other"
                    }
                })
                .unwrap_or("other");
            let name = item.file_name();
            let folded = name.to_string_lossy().to_lowercase();
            if (filter_type != "all" && kind != filter_type)
                || needle.as_ref().is_some_and(|n| !folded.contains(n))
            {
                continue;
            }
            if options.snapshot {
                snapshot_bytes = snapshot_bytes.saturating_add(
                    2 * std::mem::size_of::<DirectoryRow>()
                        + name.as_encoded_bytes().len()
                        + folded.len(),
                );
                if rows.len() >= DIRECTORY_SNAPSHOT_MAX_ROWS
                    || snapshot_bytes > DIRECTORY_SNAPSHOT_MAX_BYTES
                {
                    bail!(
                        "directory exceeds snapshot limit; use regular pagination or a name filter"
                    );
                }
            }
            rows.push(DirectoryRow {
                name,
                folded,
                kind,
                ordinal,
            });
        }
        let total = rows.len();
        if offset > total {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "cursor is past the end of the directory",
            ));
        }
        let end = offset.saturating_add(limit).min(total);
        let order = |a: &DirectoryRow, b: &DirectoryRow| {
            if options.descending {
                (a.kind != "directory")
                    .cmp(&(b.kind != "directory"))
                    .then_with(|| b.folded.cmp(&a.folded))
                    .then_with(|| a.ordinal.cmp(&b.ordinal))
            } else {
                directory_order(a, b)
            }
        };
        let mut listing_sha256 = None;
        let page = if options.snapshot
            || options.listing_hash
            || options.expected_listing_sha256.is_some()
        {
            use sha2::{Digest, Sha256};
            rows.sort_unstable_by(order);
            let mut hasher = Sha256::new();
            for row in &rows {
                let name = row.name.as_encoded_bytes();
                hasher.update((name.len() as u64).to_le_bytes());
                hasher.update(name);
                hasher.update(row.kind.as_bytes());
                hasher.update([0]);
            }
            let hash = hex::encode(hasher.finalize());
            if let Some(expected) = options.expected_listing_sha256 {
                if !hash.eq_ignore_ascii_case(expected) {
                    return Err(crate::tool_error::user(
                        crate::tool_error::ToolErrorKind::InvalidInput,
                        "Directory listing changed; restart pagination",
                    ));
                }
            }
            listing_sha256 = Some(hash);
            &rows[offset..end]
        } else {
            sorted_page(&mut rows, offset, end, order)
        };
        if options.snapshot {
            let owner = options.owner.context("snapshot owner missing")?;
            let canonical = snapshot_identity.context("snapshot identity missing")?;
            if target.canonicalize()? != canonical {
                bail!("snapshot directory identity changed during capture; retry");
            }
            for row in &mut rows {
                row.folded = String::new();
            }
            let hash = listing_sha256
                .take()
                .context("snapshot listing hash missing")?;
            let (id, snapshot) = self.directory_snapshots.insert(DirectorySnapshot {
                owner: owner.to_owned(),
                target: target.to_path_buf(),
                canonical,
                rows,
                hash,
                created: Instant::now(),
                bytes: snapshot_bytes,
            })?;
            let mut result = Self::render_directory_slice(
                target,
                &snapshot.rows[offset..end],
                total,
                end,
                details,
            );
            result["listing_sha256"] = json!(snapshot.hash);
            result["snapshot_id"] = json!(id);
            result["snapshot_expires_in_seconds"] = json!(DIRECTORY_SNAPSHOT_TTL);
            result["snapshot_metadata_live"] = json!(details);
            return Ok(result);
        }
        let mut result = Self::render_directory_slice(target, page, total, end, details);
        if let Some(hash) = listing_sha256 {
            result["listing_sha256"] = json!(hash);
        }
        Ok(result)
    }

    fn render_directory_slice(
        target: &Path,
        page: &[DirectoryRow],
        total: usize,
        end: usize,
        details: bool,
    ) -> Value {
        let entries: Vec<Value> = if details {
            page.iter()
                .map(|row| {
                    let path = target.join(&row.name);
                    let meta = fs::symlink_metadata(&path).ok();
                    let modified = meta
                        .as_ref()
                        .and_then(|value| value.modified().ok())
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|duration| duration.as_secs());
                    json!({
                        "name":row.name.to_string_lossy(),
                        "path":path.display().to_string(),
                        "type":row.kind,
                        "size":meta.as_ref().and_then(|value|if value.is_file(){Some(value.len())}else{None}),
                        "modified_at":modified
                    })
                })
                .collect()
        } else {
            page.iter()
                .map(|row| {
                    let name = row.name.to_string_lossy();
                    if row.kind == "directory" {
                        json!(format!("{name}/"))
                    } else {
                        json!(name)
                    }
                })
                .collect()
        };
        let next_cursor = (end < total).then(|| end.to_string());
        json!({
            "path":target.display().to_string(),
            "entries":entries,
            "entry_format":if details { "full" } else { "names" },
            "returned":page.len(),
            "total":total,
            "truncated":next_cursor.is_some(),
            "next_cursor":next_cursor
        })
    }
    pub fn read_text(
        &self,
        value: &str,
        start_line: usize,
        max_lines: usize,
        max_chars: usize,
        start_char: usize,
    ) -> Result<Value> {
        self.read_text_options(
            value,
            start_line,
            max_lines,
            max_chars,
            start_char,
            ReadOptions::default(),
        )
    }

    pub(crate) fn read_text_options(
        &self,
        value: &str,
        start_line: usize,
        max_lines: usize,
        max_chars: usize,
        start_char: usize,
        options: ReadOptions<'_>,
    ) -> Result<Value> {
        let target = self.resolve(Some(value))?;
        self.require_read(&target)?;
        if !target.exists() {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::NotFound,
                format!("File not found: {}", target.display()),
            ));
        }
        if !target.is_file() {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                format!("Path is not a file: {}", target.display()),
            ));
        }
        #[cfg(windows)]
        let file = if self.path_rules.is_empty() {
            fs::File::open(&target)?
        } else {
            crate::storage::open_validated_file(&target, |opened| self.require_read(opened))?
        };
        #[cfg(not(windows))]
        let file = fs::File::open(&target)?;
        // Check the actual opened handle and also enforce the cap while
        // streaming, because another writer may grow the file after metadata.
        if file.metadata()?.len() > MAX_TEXT_BYTES as u64 {
            bail!("File is larger than {MAX_TEXT_BYTES} bytes");
        }
        let max_lines = max_lines.clamp(1, 10_000);
        let max_chars = max_chars.clamp(1000, MAX_READ_CHARS);
        let (window, actual_start, encoding, file_hash) = if options.needs_payload() {
            let extended = text_window::read_extended(
                file,
                MAX_TEXT_BYTES,
                start_line,
                max_lines,
                max_chars,
                start_char,
                options,
            )?;
            (
                extended.window,
                extended.start_line,
                Some(extended.encoding),
                extended.file_sha256,
            )
        } else {
            (
                text_window::read_window(
                    file,
                    MAX_TEXT_BYTES,
                    start_line,
                    max_lines,
                    max_chars,
                    start_char,
                )?,
                start_line.max(1),
                None,
                None,
            )
        };
        let more = window.next_line < window.total_lines;
        let hash = sha256(window.content.as_bytes());
        let mut result = json!({"path":target.display().to_string(),"content":window.content,"start_line":actual_start,"start_char":start_char,"returned_lines":window.returned_lines,"returned_chars":window.returned_chars,"total_lines":window.total_lines,"truncated":more,"next_start_line":if more{Some(window.next_line+1)}else{None},"next_start_char":if more{Some(window.next_char)}else{None},"content_sha256":hash,"size":window.size});
        if let Some(encoding) = encoding {
            result["encoding"] = json!(encoding);
        }
        if let Some(hash) = file_hash {
            result["file_sha256"] = json!(hash);
        }
        self.attach_context(result, Some(value), &target)
    }
    pub fn write_text(
        &self,
        value: &str,
        content: &str,
        parents: bool,
        digest: Option<&str>,
    ) -> Result<Value> {
        let target = self.resolve(Some(value))?;
        self.require_write(&target)?;
        self.require_context(&[value], std::slice::from_ref(&target), digest)?;
        if content.len() > MAX_TEXT_BYTES {
            bail!("Content is larger than {MAX_TEXT_BYTES} bytes")
        }
        self.require_read(&target)?;
        if parents {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?
            }
        } else if !target.parent().is_some_and(Path::is_dir) {
            bail!("{}", target.parent().unwrap_or(Path::new("")).display())
        }
        let before = file_state(&target, MAX_TEXT_BYTES)?;
        self.require_write(&target)?;
        atomic_write_checked(&target, content.as_bytes(), before.as_deref())?;
        let undo_id = self.edits.record(vec![(
            target.clone(),
            before,
            Some(content.as_bytes().to_vec()),
        )]);
        let undo_available = undo_id.is_some();
        Ok(
            json!({"path":target.display().to_string(),"bytes_written":content.len(),"undo_id":undo_id,"undo_available":undo_available}),
        )
    }
    #[cfg(test)]
    pub fn replace_text(
        &self,
        value: &str,
        old: &str,
        new: &str,
        count: usize,
        digest: Option<&str>,
    ) -> Result<Value> {
        self.replace_text_expected(value, old, new, count, digest, None)
    }

    pub(crate) fn replace_text_expected(
        &self,
        value: &str,
        old: &str,
        new: &str,
        count: usize,
        digest: Option<&str>,
        expected_occurrences: Option<usize>,
    ) -> Result<Value> {
        if old.is_empty() {
            bail!("The old text cannot be empty")
        }
        let target = self.resolve(Some(value))?;
        self.require_write(&target)?;
        self.require_context(&[value], std::slice::from_ref(&target), digest)?;
        self.require_read(&target)?;
        let text =
            String::from_utf8(file_state(&target, MAX_TEXT_BYTES)?.context("File not found")?)?;
        let occurrences = text.matches(old).count();
        if let Some(expected) = expected_occurrences {
            if occurrences != expected {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    format!(
                        "Expected {expected} occurrences of old text, found {occurrences}; no file changes"
                    ),
                ));
            }
        }
        if occurrences == 0 {
            bail!("Old text was not found")
        }
        let replacements = if count > 0 {
            occurrences.min(count)
        } else {
            occurrences
        };
        let size = text
            .len()
            .checked_sub(replacements * old.len())
            .and_then(|remaining| {
                replacements
                    .checked_mul(new.len())
                    .and_then(|added| remaining.checked_add(added))
            })
            .context("replacement size overflow")?;
        if size > MAX_TEXT_BYTES {
            bail!("Content is larger than {MAX_TEXT_BYTES} bytes")
        }
        let updated = text.replacen(old, new, replacements);
        self.require_write(&target)?;
        atomic_write_checked(&target, updated.as_bytes(), Some(text.as_bytes()))?;
        let undo_id = self.edits.record(vec![(
            target.clone(),
            Some(text.into_bytes()),
            Some(updated.into_bytes()),
        )]);
        let undo_available = undo_id.is_some();
        Ok(
            json!({"path":target.display().to_string(),"replacements":replacements,"undo_id":undo_id,"undo_available":undo_available}),
        )
    }
    pub fn mkdir(&self, value: &str, parents: bool, digest: Option<&str>) -> Result<Value> {
        let target = self.resolve(Some(value))?;
        self.require_write(&target)?;
        self.require_context(&[value], std::slice::from_ref(&target), digest)?;
        if parents {
            fs::create_dir_all(&target)?
        } else {
            fs::create_dir(&target)?
        }
        Ok(json!({"path":target.display().to_string(),"created":true}))
    }
    #[cfg(test)]
    pub fn copy(
        &self,
        src: &str,
        dst: &str,
        overwrite: bool,
        digest: Option<&str>,
    ) -> Result<Value> {
        self.copy_with_progress(
            src,
            dst,
            overwrite,
            digest,
            None,
            security::Mode::Inherit,
            "test-owner",
        )
    }
    pub(crate) fn copy_with_progress(
        &self,
        src: &str,
        dst: &str,
        overwrite: bool,
        digest: Option<&str>,
        progress: Option<&transfers::Transfer>,
        security_mode: security::Mode,
        owner: &str,
    ) -> Result<Value> {
        if let Some(job) = progress {
            job.phase("scanning")?;
        }
        let source = self.resolve(Some(src))?;
        let destination = self.resolve(Some(dst))?;
        self.require_read(&source)?;
        self.require_write(&destination)?;
        self.require_context(&[src, dst], &[source.clone(), destination.clone()], digest)?;
        if !source.exists() {
            bail!("{}", source.display())
        }
        self.require_nonoverlapping_paths(&source, &destination)?;
        if source.is_dir() {
            self.require_subtree(&source, false)?;
            self.require_subtree(&destination, true)?;
        }
        if destination.is_dir() {
            self.require_subtree(&destination, true)?;
        }
        if path_lexists(&destination) && !overwrite {
            bail!("{} already exists", destination.display())
        }
        if let Some(p) = destination.parent() {
            fs::create_dir_all(p)?
        }
        let mut transaction =
            self.transfer_recovery
                .begin(self, owner, "copy", &source, &destination)?;
        let result = (|| -> Result<Value> {
            let stage = CopyStage::with_root(&source, transaction.stage(), progress)?;
            security::copy_tree(&source, &stage.payload, security_mode, progress)?;
            self.require_read(&source)?;
            self.require_write(&destination)?;
            self.require_nonoverlapping_paths(&source, &destination)?;
            self.require_context(&[src, dst], &[source.clone(), destination.clone()], digest)?;
            if source.is_dir() {
                self.require_subtree(&source, false)?;
                self.require_subtree(&destination, true)?;
            }
            if destination.is_dir() {
                self.require_subtree(&destination, true)?;
            }
            security::verify_tree(&source, &stage.payload, security_mode, progress)?;
            if let Some(job) = progress {
                job.begin_publish()?;
            }
            let backup = transaction.prepare_publish(&stage.payload, overwrite)?;
            if let Err(error) = transaction.publish(&stage.payload) {
                transaction.restore_backup(backup.as_deref())?;
                return Err(error);
            }
            let mut result = json!({"source":source.display().to_string(),"destination":destination.display().to_string(),"copied":true});
            if security_mode != security::Mode::Inherit {
                result["security_mode"] = json!(security_mode.name());
                if let Err(error) =
                    security::verify_tree(&source, &destination, security_mode, None)
                {
                    result["security_verified"] = json!(false);
                    result["warning"] = json!(format!(
                        "copy published; security verification failed: {error}"
                    ));
                    if let Some(backup) = backup {
                        result["preserved_backup"] = json!(backup);
                    }
                    return Ok(result);
                }
                result["security_verified"] = json!(true);
            }
            transaction.finish_backup(&mut result, backup.as_deref());
            Ok(result)
        })();
        transaction.finish(result)
    }
    #[cfg(test)]
    pub fn move_path(
        &self,
        src: &str,
        dst: &str,
        overwrite: bool,
        digest: Option<&str>,
    ) -> Result<Value> {
        self.move_with_progress(
            src,
            dst,
            overwrite,
            digest,
            None,
            security::Mode::Inherit,
            "test-owner",
        )
    }
    pub(crate) fn move_with_progress(
        &self,
        src: &str,
        dst: &str,
        overwrite: bool,
        digest: Option<&str>,
        progress: Option<&transfers::Transfer>,
        security_mode: security::Mode,
        owner: &str,
    ) -> Result<Value> {
        if let Some(job) = progress {
            job.phase("scanning")?;
        }
        let source = self.resolve(Some(src))?;
        let destination = self.resolve(Some(dst))?;
        self.require_read(&source)?;
        self.require_write(&source)?;
        self.require_write(&destination)?;
        self.require_context(&[src, dst], &[source.clone(), destination.clone()], digest)?;
        if !source.exists() {
            bail!("{}", source.display())
        }
        self.require_nonoverlapping_paths(&source, &destination)?;
        if source.is_dir() {
            self.require_subtree(&source, false)?;
            self.require_subtree(&source, true)?;
            self.require_subtree(&destination, true)?;
        }
        if destination.is_dir() {
            self.require_subtree(&destination, true)?;
        }
        if path_lexists(&destination) && !overwrite {
            bail!("{} already exists", destination.display())
        }
        if let Some(p) = destination.parent() {
            fs::create_dir_all(p)?
        }
        let mut transaction =
            self.transfer_recovery
                .begin(self, owner, "move", &source, &destination)?;
        let result = (|| -> Result<Value> {
            let mut result = json!({"source":source.display().to_string(),"destination":destination.display().to_string(),"moved":true});
            #[cfg(windows)]
            let cross_volume = !same_volume(
                &source,
                destination.parent().context("missing destination parent")?,
            )?;
            #[cfg(not(windows))]
            let cross_volume = false;
            if !cross_volume {
                if let Some(job) = progress {
                    job.begin_publish()?;
                }
                let backup = transaction.prepare_publish(&source, overwrite)?;
                match transaction.publish(&source) {
                    Ok(()) => {
                        if security_mode != security::Mode::Inherit {
                            result["security_mode"] = json!(security_mode.name());
                            result["security_method"] = json!("native_rename");
                        }
                        transaction.finish_backup(&mut result, backup.as_deref());
                        return Ok(result);
                    }
                    Err(error) => {
                        transaction.restore_backup(backup.as_deref())?;
                        #[cfg(windows)]
                        if error
                            .downcast_ref::<std::io::Error>()
                            .and_then(std::io::Error::raw_os_error)
                            == Some(17)
                        {
                            // A mount boundary changed after detection. Restore the
                            // destination before starting a potentially long copy.
                            if let Some(job) = progress {
                                job.resume_copy()?;
                            }
                            transaction.reset()?;
                        } else {
                            return Err(error);
                        }
                        #[cfg(not(windows))]
                        return Err(error);
                    }
                }
            }
            #[cfg(windows)]
            {
                let stage = CopyStage::with_root(&source, transaction.stage(), progress)?;
                security::copy_tree(&source, &stage.payload, security_mode, progress)?;
                if let Some(job) = progress {
                    job.phase("verifying")?;
                }
                let manifest = tree_manifest_checked(&stage.payload, progress, security_mode)?;
                if tree_manifest_checked(&source, progress, security_mode)? != manifest {
                    bail!("source changed while copying across volumes");
                }
                // Do not move the previous destination away until all slow I/O and
                // validation have succeeded. Recheck the authorization boundary.
                self.require_read(&source)?;
                self.require_write(&source)?;
                self.require_write(&destination)?;
                self.require_nonoverlapping_paths(&source, &destination)?;
                self.require_context(&[src, dst], &[source.clone(), destination.clone()], digest)?;
                if source.is_dir() {
                    self.require_subtree(&source, false)?;
                    self.require_subtree(&source, true)?;
                    self.require_subtree(&destination, true)?;
                }
                if destination.is_dir() {
                    self.require_subtree(&destination, true)?;
                }
                if let Some(job) = progress {
                    job.begin_publish()?;
                }
                let backup = transaction.prepare_publish(&stage.payload, overwrite)?;
                if let Err(error) = transaction.publish(&stage.payload) {
                    transaction.restore_backup(backup.as_deref())?;
                    return Err(error);
                }
                if security_mode != security::Mode::Inherit {
                    result["security_mode"] = json!(security_mode.name());
                }
                match finish_cross_volume_move(
                    &source,
                    &destination,
                    &manifest,
                    security_mode,
                    Some(&mut transaction),
                ) {
                    Ok(()) => {
                        if security_mode != security::Mode::Inherit {
                            result["security_verified"] = json!(true);
                        }
                        transaction.finish_backup(&mut result, backup.as_deref());
                    }
                    Err(error) => {
                        result["moved"] = json!(false);
                        result["copied"] = json!(true);
                        if security_mode != security::Mode::Inherit {
                            result["security_verified"] = json!(false);
                        }
                        result["warning"] = json!(format!(
                            "copy completed; source cleanup deferred: {error}; destination kept"
                        ));
                        if let Some(backup) = backup {
                            result["preserved_backup"] = json!(backup);
                        }
                    }
                }
                Ok(result)
            }
            #[cfg(not(windows))]
            bail!("cross-volume move unsupported")
        })();
        transaction.finish(result)
    }
    pub fn delete(
        &self,
        value: &str,
        recursive: bool,
        confirm: &str,
        digest: Option<&str>,
    ) -> Result<Value> {
        let target = self.resolve(Some(value))?;
        self.require_write(&target)?;
        self.require_context(&[value], std::slice::from_ref(&target), digest)?;
        let expected = target.display().to_string();
        let confirmed = self.resolve(Some(confirm))?.display().to_string();
        if confirmed != expected {
            bail!("confirm_path must exactly match the normalized target path")
        }
        if target == self.base || target.parent().is_none() {
            bail!("Refusing to delete the relative-path base or a filesystem root")
        }
        if !path_lexists(&target) {
            bail!("{} does not exist", target.display())
        }
        if target.is_dir() && !recursive {
            bail!("recursive=true is required to delete a directory")
        }
        if target.is_dir() {
            self.require_subtree(&target, true)?;
        }
        remove_path(&target)?;
        Ok(json!({"deleted":expected}))
    }
    #[cfg(test)]
    pub async fn search(
        &self,
        query: &str,
        path: Option<&str>,
        glob: Option<&str>,
        regex: bool,
        max_results: usize,
        max_chars: usize,
    ) -> Result<Value> {
        self.search_options(
            query,
            path,
            glob,
            regex,
            max_results,
            max_chars,
            SearchOptions::default(),
        )
        .await
    }

    pub(crate) async fn search_options(
        &self,
        query: &str,
        path: Option<&str>,
        glob: Option<&str>,
        regex: bool,
        max_results: usize,
        max_chars: usize,
        options: SearchOptions<'_>,
    ) -> Result<Value> {
        self.search_options_inner(
            query,
            path,
            glob,
            regex,
            max_results,
            max_chars,
            options,
            None,
        )
        .await
    }
    async fn search_options_inner(
        &self,
        query: &str,
        path: Option<&str>,
        glob: Option<&str>,
        regex: bool,
        max_results: usize,
        max_chars: usize,
        options: SearchOptions<'_>,
        session: Option<&search_sessions::SearchSession>,
    ) -> Result<Value> {
        if query.contains('\0')
            || glob.is_some_and(|g| g.contains('\0'))
            || options.globs.iter().any(|g| g.contains('\0'))
            || options.globs.len() > 32
            || options.globs.iter().any(|g| g.len() > 4096)
            || options.max_depth.is_some_and(|d| d > 128)
        {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "invalid search query, glob or depth (NUL, glob count/length or depth limit)",
            ));
        }
        let case_flag = match options.case.unwrap_or("sensitive") {
            "sensitive" => "--case-sensitive",
            "insensitive" => "--ignore-case",
            "smart" => "--smart-case",
            _ => {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    "case must be sensitive, insensitive or smart",
                ));
            }
        };
        let target = self.resolve(path)?;
        self.require_read(&target)?;
        if let Some(session) = session {
            session.validate_target(self, &target)?;
        }
        if target.is_dir() {
            self.require_subtree(&target, false)?;
        }
        let (rg_targets, mut skipped_reserved) = ripgrep_targets(&target)?;
        if rg_targets.is_empty() {
            let mut result = json!({"path":target.display().to_string(),"query":query,"engine":"rg","count":0,"matches":[],"returned_chars":0,"truncated":false,"skipped_windows_reserved":true});
            if options.structured {
                result["structured_matches"] = json!([]);
            }
            return self.attach_context(result, path, &target);
        }
        let rg = self.rg.as_ref().context("ripgrep is not available")?;
        let limit = max_results.clamp(
            1,
            if session.is_some() {
                search_sessions::MAX_SESSION_RESULTS
            } else {
                500
            },
        );
        let char_limit = max_chars.clamp(
            1000,
            if session.is_some() {
                search_sessions::MAX_SESSION_CHARS
            } else {
                MAX_READ_CHARS
            },
        );
        let mut cmd = Command::new(rg);
        if options.structured {
            cmd.arg("--json");
        }
        cmd.args([
            "--line-number",
            "--no-heading",
            "--color",
            "never",
            "--max-count",
            // rg applies this limit per file. Request one extra match so
            // the global reader can distinguish exactly full from truncated.
            &limit.saturating_add(1).to_string(),
        ]);
        if !regex {
            cmd.arg("--fixed-strings");
        }
        cmd.arg(case_flag);
        if options.whole_word {
            cmd.arg("--word-regexp");
        }
        if options.include_hidden {
            cmd.arg("--hidden");
        }
        if options.column {
            cmd.args(["--with-filename", "--column"]);
        }
        if let Some(depth) = options.max_depth {
            cmd.args(["--max-depth", &depth.to_string()]);
        }
        if let Some(g) = glob {
            cmd.args(["--glob", g]);
        }
        for g in options.globs {
            cmd.args(["--glob", g]);
        }
        cmd.arg("--")
            .arg(query)
            .args(&rg_targets)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .creation_flags_no_window();
        sanitize_env(&mut cmd);
        let (mut child, job) = spawn_managed(&mut cmd)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut stdout = child
            .stdout
            .take()
            .context("rg stdout pipe was not created")?;
        let stderr = Arc::new(Mutex::new(Capture::new(0, 20_000)));
        let stderr_task = spawn_capture(child.stderr.take(), stderr.clone(), "");
        let mut raw = String::new();
        let mut truncated = false;
        let mut lines = 0usize;
        let mut raw_chars = 0usize;
        let mut records = search_json::SearchRecords::default();
        let mut timed_out = if options.structured {
            let timed_out = match tokio::time::timeout_at(
                deadline,
                records.read_session(&mut stdout, limit, char_limit, session),
            )
            .await
            {
                Ok(value) => {
                    value?;
                    false
                }
                Err(_) => true,
            };
            truncated = records.truncated;
            timed_out
        } else {
            let read = async {
                let mut buf = [0u8; 8192];
                let mut decoder = Utf8StreamDecoder::default();
                loop {
                    let n = stdout.read(&mut buf).await?;
                    if n == 0 {
                        for ch in decoder.finish().chars() {
                            if raw_chars >= char_limit || lines >= limit {
                                truncated = true;
                                return Ok::<(), std::io::Error>(());
                            }
                            raw.push(ch);
                            raw_chars += 1;
                            if ch == '\n' {
                                lines += 1
                            }
                        }
                        break;
                    }
                    for ch in decoder.push(&buf[..n]).chars() {
                        if raw_chars >= char_limit || lines >= limit {
                            truncated = true;
                            return Ok::<(), std::io::Error>(());
                        }
                        raw.push(ch);
                        raw_chars += 1;
                        if ch == '\n' {
                            lines += 1
                        }
                    }
                }
                Ok::<(), std::io::Error>(())
            };
            match tokio::time::timeout_at(deadline, read).await {
                Ok(value) => {
                    value?;
                    false
                }
                Err(_) => true,
            }
        };
        let status = finish_limited_child(
            &mut child,
            job.as_ref(),
            deadline,
            truncated,
            &mut timed_out,
        )
        .await?;
        truncated |= timed_out;
        drain_capture(stderr_task, Duration::from_secs(2)).await;
        let error = stderr.lock().tail(20_000);
        let mut inaccessible_warning = None;
        if !matches!(status.code(), Some(0 | 1)) && !truncated {
            if windows_reserved_error(&error) {
                skipped_reserved = true;
            } else if target.is_dir() && recoverable_ripgrep_scan_error(&error) {
                inaccessible_warning = Some(error.trim().chars().take(2_000).collect::<String>());
            } else {
                if error.contains("regex parse error")
                    || error.contains("is not allowed in a regex")
                {
                    return Err(crate::tool_error::user(
                        crate::tool_error::ToolErrorKind::InvalidInput,
                        error.trim().to_owned(),
                    ));
                }
                bail!(
                    "{}",
                    if error.trim().is_empty() {
                        format!("rg exited with code {:?}", status.code())
                    } else {
                        error.trim().to_string()
                    }
                )
            }
        }
        let (matches, returned_chars) = if options.structured {
            (std::mem::take(&mut records.matches), records.returned_chars)
        } else {
            let matches: Vec<String> = raw.lines().take(limit).map(str::to_string).collect();
            let chars = matches.iter().map(|v| v.chars().count()).sum::<usize>()
                + matches.len().saturating_sub(1);
            (matches, chars)
        };
        let mut result = json!({"path":target.display().to_string(),"query":query,"engine":"rg","count":matches.len(),"matches":matches,"returned_chars":returned_chars,"truncated":truncated});
        if options.structured {
            result["structured_matches"] = json!(records.structured);
        }
        if skipped_reserved {
            result
                .as_object_mut()
                .unwrap()
                .insert("skipped_windows_reserved".into(), json!(true));
        }
        if let Some(warning) = inaccessible_warning {
            let object = result.as_object_mut().unwrap();
            object.insert("skipped_inaccessible".into(), json!(true));
            object.insert(
                "warning".into(),
                json!(format!(
                    "일부 접근할 수 없는 파일 또는 경로를 건너뛰었습니다: {warning}"
                )),
            );
        }
        self.attach_context(result, path, &target)
    }
    pub async fn git_changes(&self, path: Option<&str>, max: usize) -> Result<Value> {
        let target = self.resolve(path)?;
        self.require_read(&target)?;
        let cwd = if target.is_dir() {
            target.clone()
        } else {
            target.parent().unwrap_or(&target).to_path_buf()
        };
        let root = command_limited(
            "git",
            &[
                "-C",
                &cwd.display().to_string(),
                "rev-parse",
                "--show-toplevel",
            ],
            20_000,
            15,
        )
        .await?;
        if root.code != 0 || root.truncated || root.timed_out {
            bail!(
                "Path is not inside a Git repository: {}{}",
                target.display(),
                if root.stderr.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", root.stderr.trim())
                }
            )
        }
        let repo = root.stdout.trim().to_string();
        self.require_subtree(Path::new(&repo), false)?;
        let limit = max.clamp(1000, MAX_TOOL_OUTPUT);
        let mut remaining = limit;
        let mut any = false;
        let status = git_piece(&repo, &["status", "--short"], &mut remaining, &mut any).await?;
        let stat = git_piece(
            &repo,
            &["diff", "--stat", "--no-ext-diff", "--no-textconv"],
            &mut remaining,
            &mut any,
        )
        .await?;
        let unstaged = git_piece(
            &repo,
            &["diff", "--no-ext-diff", "--no-textconv", "--no-color"],
            &mut remaining,
            &mut any,
        )
        .await?;
        let staged = git_piece(
            &repo,
            &[
                "diff",
                "--cached",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
            ],
            &mut remaining,
            &mut any,
        )
        .await?;
        Ok(
            json!({"repo_root":repo,"status":status,"stat":stat,"unstaged_diff":unstaged,"staged_diff":staged,"truncated":any}),
        )
    }
    pub(crate) fn apply_patch_expected(
        &self,
        owner: &str,
        patch: &str,
        digest: Option<&str>,
        expected: Option<crate::patch::ExpectedFiles<'_>>,
    ) -> Result<Value> {
        self.apply_patch_options(owner, patch, digest, expected, false)
    }
    pub(crate) fn apply_patch_options(
        &self,
        owner: &str,
        patch: &str,
        digest: Option<&str>,
        expected: Option<crate::patch::ExpectedFiles<'_>>,
        strict_context: bool,
    ) -> Result<Value> {
        self.recovery.require_clear(owner)?;
        let affected = crate::patch::affected_paths(self, patch)?;
        for path in &affected {
            self.require_write(path)?;
        }
        let (mut result, history) =
            crate::patch::apply(self, owner, patch, digest, expected, strict_context)?;
        let undo_id = self.edits.record(history);
        let undo_available = undo_id.is_some();
        let object = result.as_object_mut().unwrap();
        object.insert("undo_id".into(), json!(undo_id));
        object.insert("undo_available".into(), json!(undo_available));
        Ok(result)
    }
    pub fn undo_edit(
        &self,
        owner: &str,
        edit_id: Option<&str>,
        digest: Option<&str>,
    ) -> Result<Value> {
        self.transfer_recovery.require_clear()?;
        if let Some(id) = edit_id.filter(|id| id.starts_with("recovery-")) {
            return self.recovery.recover(self, owner, id, digest);
        }
        self.recovery.require_clear(owner)?;
        for path in self.edits.paths(edit_id)? {
            self.require_read(&path)?;
            self.require_write(&path)?;
        }
        self.edits.undo(self, owner, edit_id, digest)
    }
}

fn workspace_reference(value: &str) -> Option<(&str, &str)> {
    let value = value.strip_prefix('@')?;
    let split = value.find(['/', '\\']).unwrap_or(value.len());
    let id = &value[..split];
    if !(8..=16).contains(&id.len()) || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some((id, value[split..].trim_start_matches(['/', '\\'])))
}

fn path_within(path: &Path, root: &Path) -> bool {
    let path = path.clean().display().to_string().to_lowercase();
    let root = root.clean().display().to_string().to_lowercase();
    path == root
        || path
            .strip_prefix(&root)
            .is_some_and(|rest| root.ends_with(['/', '\\']) || rest.starts_with(['/', '\\']))
}

impl EditHistory {
    fn record(&self, history: crate::patch::PatchHistory) -> Option<String> {
        self.record_inner(history).ok().flatten()
    }
    fn record_inner(&self, before: crate::patch::PatchHistory) -> Result<Option<String>> {
        if !self.store.available() {
            return Ok(None);
        }
        let stored_bytes = before
            .iter()
            .filter_map(|(_, content, _)| content.as_ref().map(Vec::len))
            .sum::<usize>();
        if stored_bytes > MAX_UNDO_BYTES {
            return Ok(None);
        }
        let mut changes = Vec::with_capacity(before.len());
        for (path, content, expected) in before {
            check_file_state(&path, expected.as_deref())?;
            changes.push(UndoChange {
                after_sha256: expected.as_ref().map(|bytes| sha256(bytes)),
                path,
                before: content,
            });
        }
        if changes.iter().all(|change| {
            change.before.as_ref().map(|content| sha256(content)) == change.after_sha256
        }) {
            return Ok(None);
        }
        let id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let record = UndoRecord {
            id: id.clone(),
            created_at: now(),
            instructions_digest: instructions::context(
                &changes
                    .iter()
                    .map(|change| change.path.clone())
                    .collect::<Vec<_>>(),
            )?["digest"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            changes,
            stored_bytes,
        };
        let mut inner = self.inner.lock();
        inner.stored_bytes += stored_bytes;
        inner.rows.push_back(Arc::new(record));
        Self::prune_locked(&mut inner, now());
        // The edit has already happened. Do not falsely advertise durable undo
        // or turn a successful edit into a retryable failure.
        Ok(self.persist_locked(&inner).is_ok().then_some(id))
    }

    fn undo(
        &self,
        paths: &Paths,
        owner: &str,
        edit_id: Option<&str>,
        digest: Option<&str>,
    ) -> Result<Value> {
        if !self.store.available() {
            bail!("undo history unavailable; existing state preserved")
        }
        self.store.verify()?;
        let record = {
            let mut inner = self.inner.lock();
            Self::prune_locked(&mut inner, now());
            if let Some(edit_id) = edit_id {
                inner
                    .rows
                    .iter()
                    .find(|record| record.id == edit_id)
                    .cloned()
                    .context("unknown or expired edit_id")?
            } else {
                inner
                    .rows
                    .back()
                    .cloned()
                    .context("undo history is empty")?
            }
        };
        let references = record
            .changes
            .iter()
            .map(|change| change.path.clone())
            .collect::<Vec<_>>();
        let context = paths.instruction_context(&references)?;
        if context["found"].as_bool() == Some(true)
            && context["digest"].as_str() != digest
            && context["digest"].as_str().unwrap_or("") != record.instructions_digest
        {
            bail!("AGENTS.md changed after this edit; read the new instructions before undoing")
        }
        let mut current = Vec::with_capacity(record.changes.len());
        let mut bytes = record.stored_bytes;
        for change in &record.changes {
            paths.require_read(&change.path)?;
            paths.require_write(&change.path)?;
            let original = file_state(&change.path, MAX_TEXT_BYTES)?;
            if original.as_ref().map(|bytes| sha256(bytes)) != change.after_sha256 {
                bail!(
                    "Refusing undo because the file changed after the recorded edit: {}",
                    change.path.display()
                );
            }
            bytes = bytes.saturating_add(original.as_ref().map_or(0, Vec::len));
            if bytes > 64 * 1024 * 1024 {
                bail!("undo transaction exceeds image limit");
            }
            current.push(original);
        }
        let images = record
            .changes
            .iter()
            .zip(&current)
            .map(|(change, original)| {
                (
                    change.path.as_path(),
                    original.as_deref(),
                    change.before.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        let warning = paths.recovery.commit(paths, owner, "undo", &images)?;
        let mut inner = self.inner.lock();
        if let Some(index) = inner.rows.iter().position(|item| item.id == record.id)
            && let Some(removed) = inner.rows.remove(index)
        {
            inner.stored_bytes = inner.stored_bytes.saturating_sub(removed.stored_bytes);
        }
        let persisted = self.persist_locked(&inner).is_ok();
        let mut result = json!({
            "undone":record.id,
            "created_at":record.created_at,
            "file_count":record.changes.len(),
            "files":record.changes.iter().map(|change|change.path.display().to_string()).collect::<Vec<_>>()
        });
        if let Some(warning) = warning {
            result["warning"] = json!(warning);
        }
        if !persisted {
            result["warning"] = json!(
                "undo completed, but history update failed; inspect durable state before retrying"
            );
        }
        Ok(result)
    }

    fn paths(&self, edit_id: Option<&str>) -> Result<Vec<PathBuf>> {
        if !self.store.available() {
            bail!("undo history unavailable; existing state preserved")
        }
        let mut inner = self.inner.lock();
        Self::prune_locked(&mut inner, now());
        let record = if let Some(edit_id) = edit_id {
            inner
                .rows
                .iter()
                .find(|record| record.id == edit_id)
                .context("unknown or expired edit_id")?
        } else {
            inner.rows.back().context("undo history is empty")?
        };
        Ok(record
            .changes
            .iter()
            .map(|change| change.path.clone())
            .collect())
    }
}

fn bundled_ripgrep(exe_dir: &Path) -> Option<PathBuf> {
    let bundled = exe_dir.join("tools/rg.exe");
    if bundled.is_file() {
        return Some(bundled);
    }
    // Development binaries live below the checkout (dist/wejksv or target).
    // Only use a checkout's tools directory when its project markers exist.
    exe_dir
        .ancestors()
        .take(4)
        .filter(|root| {
            root.join("wejksv-rust/Cargo.toml").is_file() && root.join("build.ps1").is_file()
        })
        .map(|root| root.join("tools/rg.exe"))
        .find(|path| path.is_file())
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    env::var_os("PATH").and_then(|p| {
        env::split_paths(&p)
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    })
}
fn expand_home(value: &str) -> PathBuf {
    if value == "~" {
        return env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(value));
    }
    if let Some(rest) = value
        .strip_prefix("~\\")
        .or_else(|| value.strip_prefix("~/"))
        && let Some(home) = env::var_os("USERPROFILE")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(value)
}
fn windows_reserved(path: &Path) -> bool {
    path.file_name().is_some_and(|v| {
        let value = v.to_string_lossy();
        matches!(
            value
                .trim_end_matches([' ', '.'])
                .split('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "con"
                | "prn"
                | "aux"
                | "nul"
                | "clock$"
                | "com1"
                | "com2"
                | "com3"
                | "com4"
                | "com5"
                | "com6"
                | "com7"
                | "com8"
                | "com9"
                | "lpt1"
                | "lpt2"
                | "lpt3"
                | "lpt4"
                | "lpt5"
                | "lpt6"
                | "lpt7"
                | "lpt8"
                | "lpt9"
        )
    })
}
fn ripgrep_targets(target: &Path) -> Result<(Vec<PathBuf>, bool)> {
    #[cfg(windows)]
    {
        if !target.is_dir() {
            return Ok((
                if windows_reserved(target) {
                    Vec::new()
                } else {
                    vec![target.to_path_buf()]
                },
                windows_reserved(target),
            ));
        }
        let entries = match fs::read_dir(target) {
            Ok(v) => v,
            Err(_) => return Ok((vec![target.to_path_buf()], false)),
        };
        let mut all = Vec::new();
        let mut skipped = false;
        for entry in entries.flatten() {
            let path = entry.path();
            if windows_reserved(&path) {
                skipped = true
            } else if !entry.file_name().to_string_lossy().starts_with('.')
                && entry.file_type().is_ok_and(|t| !t.is_symlink())
                && fs::symlink_metadata(&path).is_ok_and(|meta| !is_reparse(&meta))
            {
                all.push(path);
            }
        }
        if skipped {
            return Ok((all, true));
        }
    }
    Ok((vec![target.to_path_buf()], false))
}
fn windows_reserved_error(message: &str) -> bool {
    static RESERVED: OnceLock<regex::Regex> = OnceLock::new();
    RESERVED
        .get_or_init(|| {
            regex::Regex::new(
                r"(?i)(?:^|[\\/])(?:con|prn|aux|nul|clock\$|com[1-9]|lpt[1-9])(?:\.[^\\/:]+)?(?:[:\\/]|$)",
            )
            .expect("reserved-name regex must compile")
        })
        .is_match(message)
}
fn recoverable_ripgrep_scan_error(message: &str) -> bool {
    let lines = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    !lines.is_empty()
        && lines.iter().all(|line| {
            let value = line.to_lowercase();
            value.starts_with("rg: ")
                && [
                    "os error 2",
                    "os error 3",
                    "os error 5",
                    "os error 32",
                    "os error 1920",
                    "permission denied",
                    "access is denied",
                    "지정된 파일을 찾을 수 없습니다",
                    "지정된 경로를 찾을 수 없습니다",
                    "시스템에서 파일에 액세스할 수 없습니다",
                    "다른 프로세스가 파일을 사용 중",
                ]
                .iter()
                .any(|pattern| value.contains(pattern))
        })
}
fn remove_path(path: &Path) -> Result<()> {
    if path.is_dir() {
        retry_transient_file_lock(|| fs::remove_dir_all(path))?
    } else {
        retry_transient_file_lock(|| fs::remove_file(path))?
    }
    Ok(())
}

fn retry_transient_file_lock<T>(
    mut operation: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    #[cfg(windows)]
    {
        for attempt in 0..10 {
            match operation() {
                Ok(value) => return Ok(value),
                Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) && attempt < 9 => {
                    std::thread::sleep(Duration::from_millis(25 * (attempt + 1) as u64));
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!()
    }
    #[cfg(not(windows))]
    operation()
}
fn remove_path_if_exists(path: &Path) -> Result<()> {
    if path_lexists(path) {
        remove_path(path)?;
    }
    Ok(())
}
fn path_lexists(path: &Path) -> bool {
    path.exists() || fs::symlink_metadata(path).is_ok()
}
// Windows MoveFileEx without REPLACE_EXISTING atomically refuses a newly
// occupied destination. The non-Windows development fallback is best-effort.
fn publish_new_path(source: &Path, destination: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
        let from: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = destination
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        retry_transient_file_lock(|| {
            if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
    }
    #[cfg(not(windows))]
    {
        if path_lexists(destination) {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(source, destination)
    }
}
#[cfg(test)]
fn backup_existing(path: &Path, overwrite: bool) -> Result<Option<PathBuf>> {
    if !path_lexists(path) {
        return Ok(None);
    }
    if !overwrite {
        bail!("{} already exists", path.display());
    }
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("path");
    let backup = path.with_file_name(format!(".{name}.webjk-backup-{}", Uuid::new_v4().simple()));
    publish_new_path(path, &backup)?;
    Ok(Some(backup))
}
#[cfg(test)]
fn restore_backup(path: &Path, backup: Option<&Path>) -> Result<()> {
    if let Some(backup) = backup {
        publish_new_path(backup, path).with_context(|| {
            format!(
                "destination changed; previous data preserved at {}",
                backup.display()
            )
        })?;
    }
    Ok(())
}
struct CopyStage {
    root: PathBuf,
    payload: PathBuf,
    identity: transfer_recovery::Identity,
}
impl CopyStage {
    #[cfg(test)]
    fn new(source: &Path, destination: &Path) -> Result<Self> {
        let root = destination.with_file_name(format!(".webjk-copy-{}", Uuid::new_v4().simple()));
        Self::with_root(source, root, None)
    }
    fn with_root(
        source: &Path,
        root: PathBuf,
        progress: Option<&transfers::Transfer>,
    ) -> Result<Self> {
        validate_copy_tree(source, progress)?;
        if let Some(job) = progress {
            job.phase("copying")?;
        }
        fs::create_dir(&root)?;
        let stage = Self {
            payload: root.join("payload"),
            identity: transfer_recovery::identity(&root)?
                .context("staging directory disappeared")?,
            root,
        };
        #[cfg(test)]
        transfer_recovery::fault("after_stage_created");
        copy_path_data_checked(source, &stage.payload, progress)?;
        Ok(stage)
    }
}
impl Drop for CopyStage {
    fn drop(&mut self) {
        if !matches!(transfer_recovery::identity(&self.root), Ok(Some(ref identity)) if identity == &self.identity)
        {
            eprintln!(
                "warning: staging identity changed; cleanup skipped at {}",
                self.root.display()
            );
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.root) {
            // The staging tree is private to this copy. Preserve the source's
            // read-only attribute, but clear it on abandoned staged entries
            // so cancellation or a failed publication can clean up.
            #[cfg(windows)]
            {
                let mut pending = vec![self.root.clone()];
                while let Some(path) = pending.pop() {
                    if let Ok(meta) = fs::symlink_metadata(&path)
                        && !is_reparse(&meta)
                    {
                        if meta.permissions().readonly() {
                            let mut permissions = meta.permissions();
                            permissions.set_readonly(false);
                            let _ = fs::set_permissions(&path, permissions);
                        }
                        if meta.is_dir()
                            && let Ok(children) = fs::read_dir(&path)
                        {
                            pending.extend(
                                children
                                    .filter_map(|entry| entry.ok())
                                    .map(|entry| entry.path()),
                            );
                        }
                    }
                }
                if fs::remove_dir_all(&self.root).is_ok() {
                    return;
                }
            }
            eprintln!(
                "warning: copy staging cleanup incomplete at {}: {error}",
                self.root.display()
            );
        }
    }
}

#[cfg(test)]
fn copy_path_data(source: &Path, destination: &Path) -> Result<()> {
    copy_path_data_checked(source, destination, None)
}
fn copy_path_data_checked(
    source: &Path,
    destination: &Path,
    progress: Option<&transfers::Transfer>,
) -> Result<()> {
    if let Some(job) = progress {
        job.check()?;
    }
    let meta = fs::symlink_metadata(source)?;
    if is_reparse(&meta) {
        bail!("copy source is a reparse point: {}", source.display());
    }
    if meta.is_dir() {
        copy_dir(source, destination, progress)
    } else if meta.is_file() {
        // Staging path is ours, so preserve the native fast copy behavior.
        copy_regular_file(source, destination, progress)?;
        Ok(())
    } else {
        bail!("unsupported copy source: {}", source.display())
    }
}
#[cfg(windows)]
fn same_volume(source: &Path, parent: &Path) -> Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    fn volume(path: &Path) -> Result<String> {
        let full = path.canonicalize()?;
        let wide: Vec<u16> = full.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut out = vec![0u16; 32768];
        if unsafe { GetVolumePathNameW(wide.as_ptr(), out.as_mut_ptr(), out.len() as u32) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let len = out
            .iter()
            .position(|&ch| ch == 0)
            .context("unterminated volume path")?;
        Ok(String::from_utf16_lossy(&out[..len]).to_lowercase())
    }
    // If the filesystem cannot identify a mount point (e.g. a network path),
    // retain the direct no-replace rename and its explicit cross-volume fallback.
    Ok(match (volume(source), volume(parent)) {
        (Ok(a), Ok(b)) => a == b,
        _ => true,
    })
}

#[cfg(windows)]
#[derive(PartialEq, Eq)]
enum TreeImage {
    Directory,
    File {
        size: u64,
        hash: String,
        streams: Vec<(std::ffi::OsString, u64, String)>,
    },
}

#[cfg(windows)]
type TreeManifest = std::collections::BTreeMap<PathBuf, (TreeImage, Option<String>)>;

#[cfg(windows)]
#[cfg(test)]
fn tree_manifest(root: &Path) -> Result<TreeManifest> {
    tree_manifest_checked(root, None, security::Mode::Inherit)
}
#[cfg(windows)]
fn tree_manifest_checked(
    root: &Path,
    progress: Option<&transfers::Transfer>,
    security_mode: security::Mode,
) -> Result<TreeManifest> {
    let mut entries = TreeManifest::new();
    let mut pending = vec![root.to_path_buf()];
    let mut path_bytes = 0usize;
    while let Some(path) = pending.pop() {
        if let Some(job) = progress {
            job.check()?;
        }
        let meta = fs::symlink_metadata(&path)?;
        if is_reparse(&meta) {
            bail!("tree contains a reparse point: {}", path.display());
        }
        let relative = path.strip_prefix(root)?.to_path_buf();
        path_bytes = path_bytes.saturating_add(relative.as_os_str().len());
        if entries.len() >= 200_000 || path_bytes > 32 * 1024 * 1024 {
            bail!("cross-volume verification manifest exceeds safety limit");
        }
        let image = if meta.is_dir() {
            if !named_streams(&path)?.is_empty() {
                bail!(
                    "directory contains named streams; safe cross-volume move unsupported: {}",
                    path.display()
                );
            }
            for child in fs::read_dir(&path)? {
                if pending.len() + entries.len() >= 200_000 {
                    bail!("cross-volume verification manifest exceeds entry limit");
                }
                pending.push(child?.path());
            }
            TreeImage::Directory
        } else if meta.is_file() {
            let hash = crate::storage::sha256_file_checked(&path, || {
                if let Some(job) = progress {
                    job.check()?;
                }
                Ok(())
            })?;
            let streams = named_streams(&path)?;
            let after = fs::symlink_metadata(&path)?;
            if !after.is_file()
                || is_reparse(&after)
                || after.len() != meta.len()
                || after.modified()? != meta.modified()?
            {
                bail!(
                    "source changed during cross-volume verification: {}",
                    path.display()
                );
            }
            TreeImage::File {
                size: meta.len(),
                hash,
                streams,
            }
        } else {
            bail!("unsupported cross-volume source");
        };
        let descriptor = security::snapshot(&path, security_mode)?;
        path_bytes = path_bytes.saturating_add(descriptor.as_ref().map_or(0, String::len));
        if path_bytes > 32 * 1024 * 1024 {
            bail!("cross-volume verification manifest exceeds safety limit");
        }
        entries.insert(relative, (image, descriptor));
    }
    Ok(entries)
}

#[cfg(windows)]
fn finish_cross_volume_move(
    source: &Path,
    destination: &Path,
    expected: &TreeManifest,
    security_mode: security::Mode,
    mut transaction: Option<&mut transfer_recovery::Transaction<'_>>,
) -> Result<()> {
    if &tree_manifest_checked(source, None, security_mode)? != expected
        || &tree_manifest_checked(destination, None, security_mode)? != expected
    {
        bail!("source or destination changed; original source retained");
    }
    let quarantine = if let Some(txn) = transaction.as_deref_mut() {
        txn.before_quarantine()?;
        txn.quarantine()
    } else {
        source.with_file_name(format!(".webjk-move-{}", Uuid::new_v4().simple()))
    };
    publish_new_path(source, &quarantine)?;
    #[cfg(test)]
    transfer_recovery::fault("after_quarantine");
    let verified = (|| -> Result<()> {
        if &tree_manifest_checked(&quarantine, None, security_mode)? != expected
            || &tree_manifest_checked(destination, None, security_mode)? != expected
        {
            bail!("source or destination changed during cleanup");
        }
        Ok(())
    })();
    if let Err(error) = verified {
        // Do not overwrite a newly recreated source. The quarantine is a
        // complete retained source in that case.
        match publish_new_path(&quarantine, source) {
            Ok(()) => return Err(error).context("original source restored"),
            Err(restore) => bail!(
                "{error}; source preserved at {} (restore conflict: {restore})",
                quarantine.display()
            ),
        }
    }
    if let Some(txn) = transaction.as_deref_mut() {
        txn.before_source_cleanup()?;
    }
    remove_path(&quarantine).with_context(|| {
        format!(
            "source cleanup incomplete; remaining data preserved at {}",
            quarantine.display()
        )
    })
}
fn is_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn validate_copy_tree(source: &Path, progress: Option<&transfers::Transfer>) -> Result<()> {
    use std::sync::atomic::Ordering;
    let mut pending = vec![source.to_path_buf()];
    while let Some(path) = pending.pop() {
        if let Some(job) = progress {
            job.check()?;
        }
        let meta = fs::symlink_metadata(&path)?;
        if is_reparse(&meta) {
            bail!(
                "recursive copy does not follow reparse points: {}",
                path.display()
            );
        }
        if meta.is_dir() {
            for entry in fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
        } else if meta.is_file() {
            if let Some(job) = progress {
                job.total_bytes.fetch_add(meta.len(), Ordering::Relaxed);
                job.total_files.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            bail!("unsupported copy source: {}", path.display());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn named_streams(path: &Path) -> Result<Vec<(std::ffi::OsString, u64, String)>> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{
            FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard,
            WIN32_FIND_STREAM_DATA,
        },
    };
    struct StreamFind(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for StreamFind {
        fn drop(&mut self) {
            unsafe {
                FindClose(self.0);
            }
        }
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let handle = unsafe {
        FindFirstStreamW(
            wide.as_ptr(),
            FindStreamInfoStandard,
            (&mut data as *mut WIN32_FIND_STREAM_DATA).cast(),
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let error = std::io::Error::last_os_error();
        // ERROR_HANDLE_EOF (no streams) and filesystems without stream support.
        if matches!(error.raw_os_error(), Some(1 | 38 | 50)) {
            return Ok(Vec::new());
        }
        return Err(error.into());
    }
    let handle = StreamFind(handle);
    let mut streams = Vec::new();
    loop {
        let len = data
            .cStreamName
            .iter()
            .position(|&ch| ch == 0)
            .context("unterminated stream name")?;
        let name = std::ffi::OsString::from_wide(&data.cStreamName[..len]);
        if name != "::$DATA" {
            if streams.len() >= 4096 || data.StreamSize < 0 {
                bail!("named stream manifest exceeds safety limit");
            }
            let mut stream = path.as_os_str().to_os_string();
            stream.push(&name);
            let hash = crate::storage::sha256_file(Path::new(&stream))?;
            streams.push((name, data.StreamSize as u64, hash));
        }
        if unsafe { FindNextStreamW(handle.0, (&mut data as *mut WIN32_FIND_STREAM_DATA).cast()) }
            == 0
        {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(38) {
                return Err(error.into());
            }
            break;
        }
    }
    streams.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(streams)
}

fn copy_regular_file(
    source: &Path,
    destination: &Path,
    progress: Option<&transfers::Transfer>,
) -> Result<()> {
    let before = fs::symlink_metadata(source)?;
    if is_reparse(&before) || !before.is_file() {
        bail!(
            "copy source changed or is not an ordinary file: {}",
            source.display()
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        // Keep the opened source stable throughout native copying. Do not
        // silently read through a final reparse point introduced by a writer.
        let guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(source)?;
        let held = guard.metadata()?;
        if is_reparse(&held)
            || !held.is_file()
            || held.len() != before.len()
            || held.last_write_time() != before.last_write_time()
        {
            bail!("copy source changed before opening: {}", source.display());
        }
        native_progress_copy(source, destination, before.len(), progress)?;
        // Keep the source handle until the staged copy has been checked.
        let staged = fs::symlink_metadata(destination)?;
        if is_reparse(&staged) || !staged.is_file() || staged.len() != before.len() {
            bail!("copy destination is not the expected ordinary file");
        }
        if named_streams(source)? != named_streams(destination)? {
            bail!(
                "named streams changed or could not be preserved: {}",
                source.display()
            );
        }
        drop(guard);
    }
    #[cfg(not(windows))]
    fs::copy(source, destination)?;
    let after = fs::symlink_metadata(source)?;
    if is_reparse(&after)
        || !after.is_file()
        || before.len() != after.len()
        || before.modified()? != after.modified()?
        || fs::metadata(destination)?.len() != before.len()
    {
        bail!("source changed while copying: {}", source.display());
    }
    if let Some(job) = progress {
        job.copied_files
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        job.check()?;
    }
    Ok(())
}

#[cfg(windows)]
fn native_progress_copy(
    source: &Path,
    destination: &Path,
    size: u64,
    job: Option<&transfers::Transfer>,
) -> Result<()> {
    use std::{os::windows::ffi::OsStrExt, sync::atomic::Ordering};
    use windows_sys::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            COPY_FILE_COPY_SYMLINK, COPY_FILE_FAIL_IF_EXISTS, CopyFileExW, PROGRESS_CANCEL,
            PROGRESS_CONTINUE,
        },
    };
    struct Callback<'a> {
        job: &'a transfers::Transfer,
        base: u64,
        size: u64,
    }
    unsafe extern "system" fn callback(
        _: i64,
        transferred: i64,
        _: i64,
        _: i64,
        _: u32,
        _: u32,
        _: HANDLE,
        _: HANDLE,
        data: *const core::ffi::c_void,
    ) -> u32 {
        // CopyFileExW invokes this only while the synchronous call is live.
        let ctx = unsafe { &*(data.cast::<Callback<'_>>()) };
        if ctx.job.check().is_err() {
            return PROGRESS_CANCEL;
        }
        ctx.job.copied_bytes.fetch_max(
            ctx.base
                .saturating_add((transferred.max(0) as u64).min(ctx.size)),
            Ordering::Relaxed,
        );
        PROGRESS_CONTINUE
    }
    if let Some(job) = job {
        job.check()?;
    }
    let context = job.map(|job| Callback {
        job,
        base: job.copied_bytes.load(Ordering::Relaxed),
        size,
    });
    let from: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let success = unsafe {
        CopyFileExW(
            from.as_ptr(),
            to.as_ptr(),
            if context.is_some() {
                Some(callback)
            } else {
                None
            },
            context
                .as_ref()
                .map_or(std::ptr::null(), |ctx| (ctx as *const Callback<'_>).cast()),
            std::ptr::null_mut(),
            COPY_FILE_FAIL_IF_EXISTS | COPY_FILE_COPY_SYMLINK,
        )
    };
    if success == 0 {
        let error = std::io::Error::last_os_error();
        if let Some(job) = job {
            job.check()?;
        }
        return Err(error.into());
    }
    if let Some(ctx) = context {
        ctx.job
            .copied_bytes
            .store(ctx.base.saturating_add(size), Ordering::Relaxed);
        ctx.job.check()?;
    }
    Ok(())
}

#[cfg(windows)]
fn copy_directory_metadata(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_ATTRIBUTES,
        SetFileAttributesW,
    };
    let meta = fs::symlink_metadata(source)?;
    if !meta.is_dir() || is_reparse(&meta) {
        bail!(
            "directory source changed while copying: {}",
            source.display()
        );
    }
    let file = fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(destination)?;
    file.set_times(
        fs::FileTimes::new()
            .set_created(meta.created()?)
            .set_accessed(meta.accessed()?)
            .set_modified(meta.modified()?),
    )?;
    drop(file);
    let attrs = meta.file_attributes()
        & (FILE_ATTRIBUTE_ARCHIVE
            | FILE_ATTRIBUTE_HIDDEN
            | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
            | FILE_ATTRIBUTE_READONLY
            | FILE_ATTRIBUTE_SYSTEM);
    let wide: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    if unsafe {
        SetFileAttributesW(
            wide.as_ptr(),
            if attrs == 0 {
                FILE_ATTRIBUTE_NORMAL
            } else {
                attrs
            },
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path, progress: Option<&transfers::Transfer>) -> Result<()> {
    let mut pending = vec![(src.to_path_buf(), dst.to_path_buf(), false)];
    while let Some((source, destination, complete)) = pending.pop() {
        if let Some(job) = progress {
            job.check()?;
        }
        if complete {
            #[cfg(windows)]
            copy_directory_metadata(&source, &destination)?;
            #[cfg(not(windows))]
            fs::set_permissions(&destination, fs::metadata(&source)?.permissions())?;
            continue;
        }
        let meta = fs::symlink_metadata(&source)?;
        if is_reparse(&meta) {
            bail!(
                "recursive copy does not follow reparse points: {}",
                source.display()
            );
        }
        if meta.is_dir() {
            #[cfg(windows)]
            if !named_streams(&source)?.is_empty() {
                bail!(
                    "directory named streams cannot be safely copied: {}",
                    source.display()
                );
            }
            fs::create_dir(&destination)?;
            // Finalize directory metadata only after creating all descendants,
            // since creating files changes the directory modification time.
            pending.push((source.clone(), destination.clone(), true));
            for item in fs::read_dir(&source)? {
                let item = item?;
                pending.push((item.path(), destination.join(item.file_name()), false));
            }
        } else if meta.is_file() {
            copy_regular_file(&source, &destination, progress)?;
        } else {
            bail!("unsupported copy source: {}", source.display());
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn listing_fixture(count: usize) -> Vec<DirectoryRow> {
        (0..count)
            .map(|ordinal| {
                let n = ordinal.wrapping_mul(104_729) % 32749;
                let name = if ordinal % 7 == 0 {
                    format!("Folder-{n:05}")
                } else if ordinal % 2 == 0 {
                    format!("FILE-{n:05}.txt")
                } else {
                    format!("file-{n:05}.txt")
                };
                DirectoryRow {
                    folded: name.to_lowercase(),
                    name: name.into(),
                    kind: if ordinal % 7 == 0 {
                        "directory"
                    } else {
                        "file"
                    },
                    ordinal,
                }
            })
            .collect()
    }

    #[test]
    fn partial_directory_sort_matches_stable_full_order() {
        let rows = listing_fixture(70_000);
        let mut expected = rows.clone();
        expected.sort_by(|a, b| {
            (a.kind != "directory", &a.folded).cmp(&(b.kind != "directory", &b.folded))
        });
        for (offset, size) in [
            (0, 0),
            (0, 1),
            (0, 50),
            (0, 1000),
            (9_999, 200),
            (32_000, 1000),
            (69_990, 10),
            (70_000, 0),
            (0, 70_000),
        ] {
            let mut actual = rows.clone();
            let end = (offset + size).min(rows.len());
            let selected = sorted_page(&mut actual, offset, end, directory_order);
            assert_eq!(
                selected.iter().map(|r| r.ordinal).collect::<Vec<_>>(),
                expected[offset..end]
                    .iter()
                    .map(|r| r.ordinal)
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    #[ignore = "manual directory page benchmark"]
    fn benchmark_directory_page_sort() {
        use std::{hint::black_box, time::Instant};
        let rows = listing_fixture(200_000);
        for offset in [0, 50_000, 199_900] {
            let mut legacy = rows.clone();
            let mut candidate = rows.clone();
            let start = Instant::now();
            legacy.sort_by(|a, b| {
                (a.kind != "directory", &a.folded).cmp(&(b.kind != "directory", &b.folded))
            });
            let old = start.elapsed();
            let start = Instant::now();
            let selected = black_box(sorted_page(
                &mut candidate,
                offset,
                offset + 100,
                directory_order,
            ));
            let new = start.elapsed();
            assert_eq!(
                selected.iter().map(|r| r.ordinal).collect::<Vec<_>>(),
                legacy[offset..offset + 100]
                    .iter()
                    .map(|r| r.ordinal)
                    .collect::<Vec<_>>()
            );
            println!(
                "directory_sort count={} offset={offset} full={old:?} page={new:?} ratio={:.2}x",
                rows.len(),
                old.as_secs_f64() / new.as_secs_f64()
            );
        }
    }
    #[test]
    fn root_path_containment_includes_volume_children_not_sibling_prefixes() {
        let path = env::temp_dir();
        let root = path.ancestors().last().unwrap();
        assert!(path_within(&path, root));
        assert!(!path_within(
            &path.join("folder-other"),
            &path.join("folder")
        ));
        assert!(path_within(
            &path.join("folder").join("file"),
            &path.join("folder")
        ));
    }

    #[test]
    fn durable_history_drift_preserves_files_and_disables_undo() -> Result<()> {
        let root = env::temp_dir().join(format!("wjk-history-drift-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let state = root.join("state");
        let paths = Paths::new(root.clone(), &root, state.clone());
        let workspace = paths.open_workspace(root.to_str().unwrap(), None)?;
        fs::write(root.join("file.txt"), b"before")?;
        let edited = paths.write_text("file.txt", "after", false, None)?;
        let id = edited["undo_id"].as_str().unwrap();
        let undo_file = state.join("undo.json");
        let workspace_file = state.join("workspaces.json");
        let before = fs::read(&undo_file)?;
        let reopened = Paths::new(root.clone(), &root, state.clone());
        assert_eq!(fs::read(&undo_file)?, before); // no rewrite on ordinary startup
        drop(reopened);
        fs::write(&undo_file, b"external undo")?;
        assert!(paths.undo_edit("", Some(id), None).is_err());
        assert_eq!(fs::read(root.join("file.txt"))?, b"after");
        assert_eq!(fs::read(&undo_file)?, b"external undo");
        fs::write(&workspace_file, b"external workspace")?;
        assert!(paths.open_workspace(root.to_str().unwrap(), None).is_err());
        assert_eq!(fs::read(&workspace_file)?, b"external workspace");
        assert!(paths.resolve(workspace["path_prefix"].as_str()).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn corrupted_workspace_and_undo_state_are_never_overwritten() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-history-corrupt-{}", Uuid::new_v4()));
        let state = root.join("state");
        fs::create_dir_all(&state)?;
        fs::write(state.join("workspaces.json"), b"{corrupted")?;
        fs::write(state.join("undo.json"), b"[corrupted")?;
        let paths = Paths::new(root.clone(), &root, state.clone());
        assert!(paths.open_workspace(root.to_str().unwrap(), None).is_err());
        let result = paths.write_text("note.txt", "preserved", false, None)?;
        assert_eq!(result["undo_available"], false);
        assert!(paths.undo_edit("", None, None).is_err());
        assert_eq!(fs::read(state.join("workspaces.json"))?, b"{corrupted");
        assert_eq!(fs::read(state.join("undo.json"))?, b"[corrupted");
        assert_eq!(fs::read(root.join("note.txt"))?, b"preserved");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn replacement_rejects_oversized_result_before_writing() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-replace-limit-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let before = "a".repeat(MAX_TEXT_BYTES / 2 + 1);
        fs::write(root.join("text.txt"), before.as_bytes())?;
        assert!(paths.replace_text("text.txt", "a", "bb", 0, None).is_err());
        assert_eq!(fs::read(root.join("text.txt"))?, before.as_bytes());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn bounds_include_marker_inside_limit() {
        let source = "a".repeat(3000);
        let (text, truncated, omitted) = bounded(&source, 1000);
        assert!(truncated);
        assert_eq!(text.chars().count(), 1000);
        assert!(text.contains("webjk: output truncated"));
        assert!(omitted > 0)
    }
    #[test]
    fn repeated_lines_are_compacted() {
        assert_eq!(
            compress_repeated_lines("build\nbuild\nbuild\ndone\n"),
            "build [webjk: ×3]\ndone\n"
        );
    }
    #[test]
    fn capture_cursor_returns_only_new_output() {
        let mut capture = Capture::new(0, 100);
        capture.append("first\nsecond\n");
        let (first, cursor, dropped, truncated) = capture.since(Some(0), 100);
        assert_eq!(first, "first\nsecond\n");
        assert_eq!(dropped, 0);
        assert!(!truncated);
        capture.append("third\n");
        let (next, next_cursor, dropped, truncated) = capture.since(Some(cursor), 100);
        assert_eq!(next, "third\n");
        assert!(next_cursor > cursor);
        assert_eq!(dropped, 0);
        assert!(!truncated);
    }
    #[test]
    fn environment_filter_keeps_safe_webjk_values() {
        assert!(environment_self_check());
        assert!(!blocked_env_name("WEBJK_SAFE_VALUE"));
        assert!(blocked_env_name("TAILSCALE_AUTH_KEY"));
    }
    #[test]
    fn utf8_stream_decoder_preserves_split_korean_text() {
        let source = "웹쫀쿠".as_bytes();
        let mut decoder = Utf8StreamDecoder::default();
        let mut decoded = String::new();
        for byte in source {
            decoded.push_str(&decoder.push(std::slice::from_ref(byte)));
        }
        decoded.push_str(&decoder.finish());
        assert_eq!(decoded, "웹쫀쿠");
    }
    #[test]
    fn reserved_device_errors_are_recognized() {
        assert!(windows_reserved_error(
            r"rg: .\nul: The system cannot find the file specified"
        ));
        assert!(!windows_reserved_error(
            "rg: ordinary-file.txt: permission denied"
        ));
        assert!(recoverable_ripgrep_scan_error(
            r"rg: D:\tree\broken.gz: 시스템에서 파일에 액세스할 수 없습니다. (os error 1920)"
        ));
        assert!(recoverable_ripgrep_scan_error(
            "rg: D:\\tree\\missing.txt: 지정된 파일을 찾을 수 없습니다. (os error 2)"
        ));
        assert!(!recoverable_ripgrep_scan_error(
            "rg: regex parse error: unclosed group"
        ));
    }

    #[cfg(windows)]
    #[test]
    fn transient_windows_file_locks_are_retried() {
        let mut attempts = 0;
        let result = retry_transient_file_lock(|| {
            attempts += 1;
            if attempts < 3 {
                Err(std::io::Error::from_raw_os_error(32))
            } else {
                Ok("done")
            }
        });
        assert_eq!(result.unwrap(), "done");
        assert_eq!(attempts, 3);
    }

    #[test]
    fn directory_listing_is_sorted_paged_and_compact_by_default() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-list-test-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("folder"))?;
        fs::write(root.join("z.txt"), b"z")?;
        fs::write(root.join("a.txt"), b"a")?;
        let state = root.with_extension("state");
        let paths = Paths::new(root.clone(), &root, state.clone());

        let first = paths.list_directory(Some(root.to_string_lossy().as_ref()), 2, None, false)?;
        assert_eq!(first["entry_format"], "names");
        assert_eq!(first["total"], 3);
        assert_eq!(first["returned"], 2);
        assert_eq!(first["truncated"], true);
        assert_eq!(first["entries"], json!(["folder/", "a.txt"]));
        assert_eq!(first["next_cursor"], "2");

        let second =
            paths.list_directory(Some(root.to_string_lossy().as_ref()), 2, Some("2"), true)?;
        assert_eq!(second["entry_format"], "full");
        assert_eq!(second["returned"], 1);
        assert_eq!(second["truncated"], false);
        assert!(second["next_cursor"].is_null());
        assert_eq!(second["entries"][0]["name"], "z.txt");

        for cursor in ["invalid", "-1", "999"] {
            let error = paths
                .list_directory(None, 2, Some(cursor), false)
                .unwrap_err();
            assert_eq!(
                crate::tool_error::kind(&error),
                Some(crate::tool_error::ToolErrorKind::InvalidInput)
            );
            assert_eq!(crate::tool_error::diagnostic_level(&error), Some("warning"));
        }
        let end = paths.list_directory(None, 2, Some("3"), false)?;
        assert_eq!(end["returned"], 0);
        assert!(end["next_cursor"].is_null());

        fs::remove_dir_all(root)?;
        let _ = fs::remove_dir_all(state);
        Ok(())
    }

    #[test]
    fn directory_filters_and_listing_guard_preserve_pagination() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-filter-test-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("folder.txt"))?;
        for name in ["Alpha.TXT", "beta.txt", "z.bin"] {
            fs::write(root.join(name), b"x")?;
        }
        let state = root.with_extension("state");
        let paths = Paths::new(root.clone(), &root, state.clone());
        let first = paths.list_directory_options(
            None,
            1,
            None,
            false,
            DirectoryOptions {
                entry_type: Some("file"),
                name_contains: Some(".txt"),
                descending: true,
                listing_hash: true,
                ..Default::default()
            },
        )?;
        assert_eq!(first["entries"], json!(["beta.txt"]));
        assert_eq!(first["total"], 2);
        let hash = first["listing_sha256"].as_str().unwrap();
        let options = || DirectoryOptions {
            entry_type: Some("file"),
            name_contains: Some(".txt"),
            descending: true,
            expected_listing_sha256: Some(hash),
            ..Default::default()
        };
        let second = paths.list_directory_options(None, 1, Some("1"), true, options())?;
        assert_eq!(second["entries"][0]["name"], "Alpha.TXT");
        fs::write(root.join("another.txt"), b"x")?;
        assert!(
            paths
                .list_directory_options(None, 1, Some("1"), false, options())
                .unwrap_err()
                .to_string()
                .contains("listing changed")
        );
        fs::remove_dir_all(root)?;
        fs::remove_dir_all(state)?;
        Ok(())
    }

    #[test]
    fn directory_snapshot_is_stable_bounded_and_owner_scoped() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-directory-snapshot-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let state = root.with_extension("state");
        let paths = Paths::new(root.clone(), &root, state.clone());
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(root.join(name), b"x")?;
        }
        let first = paths.list_directory_options(
            None,
            1,
            None,
            false,
            DirectoryOptions {
                snapshot: true,
                owner: Some("owner-a"),
                ..Default::default()
            },
        )?;
        let id = first["snapshot_id"].as_str().unwrap();
        assert_eq!(first["entries"], json!(["a.txt"]));
        fs::remove_file(root.join("b.txt"))?;
        fs::write(root.join("aa.txt"), b"x")?;
        let next = paths.list_directory_options(
            None,
            2,
            Some("1"),
            false,
            DirectoryOptions {
                snapshot_id: Some(id),
                owner: Some("owner-a"),
                ..Default::default()
            },
        )?;
        assert_eq!(next["entries"], json!(["b.txt", "c.txt"]));
        assert_eq!(next["listing_sha256"], first["listing_sha256"]);
        assert_eq!(next["next_cursor"], Value::Null);
        assert!(
            paths
                .list_directory_options(
                    None,
                    2,
                    Some("1"),
                    false,
                    DirectoryOptions {
                        snapshot_id: Some(id),
                        owner: Some("owner-b"),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert!(
            paths
                .list_directory_options(
                    None,
                    2,
                    Some("1"),
                    false,
                    DirectoryOptions {
                        snapshot_id: Some(id),
                        owner: Some("owner-a"),
                        descending: true,
                        ..Default::default()
                    }
                )
                .is_err()
        );
        paths.revoke_directory_snapshots("owner-a");
        assert!(
            paths
                .list_directory_options(
                    None,
                    2,
                    Some("1"),
                    false,
                    DirectoryOptions {
                        snapshot_id: Some(id),
                        owner: Some("owner-a"),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        fs::remove_dir_all(root)?;
        fs::remove_dir_all(state)?;
        Ok(())
    }

    #[test]
    fn patch_preview_and_expected_replacement_count_never_write_on_rejection() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-preview-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let state = root.with_extension("state");
        let paths = Paths::new(root.clone(), &root, state.clone());
        let file = root.join("note.txt");
        fs::write(&file, b"same\nsame\n")?;
        let patch = "*** Begin Patch\n*** Update File: note.txt\n@@\n-same\n+other\n*** Add File: new.txt\n+preview\n*** End Patch";
        let result = crate::patch::preview(&paths, patch, None, false)?;
        assert_eq!(result["status"], "preview");
        assert_eq!(result["file_count"], 2);
        assert_eq!(result["undo_available"], false);
        assert_eq!(
            result["preview_images"][0]["before_sha256"],
            crate::storage::sha256(b"same\nsame\n")
        );
        assert_eq!(fs::read(&file)?, b"same\nsame\n");
        assert!(!root.join("new.txt").exists());
        assert!(
            paths
                .replace_text_expected("note.txt", "same", "other", 1, None, Some(1))
                .unwrap_err()
                .to_string()
                .contains("found 2")
        );
        assert_eq!(fs::read(&file)?, b"same\nsame\n");
        let changed = paths.replace_text_expected("note.txt", "same", "other", 1, None, Some(2))?;
        assert_eq!(changed["replacements"], 1);
        assert_eq!(fs::read(&file)?, b"other\nsame\n");
        fs::remove_dir_all(root)?;
        fs::remove_dir_all(state)?;
        Ok(())
    }

    #[tokio::test]
    async fn search_reports_truncation_when_one_file_exceeds_limit() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-search-limit-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let state = root.with_extension("state");
        let paths = Paths::new(root.clone(), project, state.clone());
        // build.ps1 provides rg; a source-only cargo test can run without it.
        if paths.rg.is_none() {
            eprintln!("search integration skipped: ripgrep not installed");
            fs::remove_dir_all(root)?;
            fs::remove_dir_all(state)?;
            return Ok(());
        }
        let file = root.join("matches.txt");
        let value = file.to_string_lossy();
        for (count, truncated) in [(4, false), (5, false), (6, true), (50, true)] {
            fs::write(&file, "needle\n".repeat(count))?;
            let result = paths
                .search("needle", Some(&value), None, false, 5, 20_000)
                .await?;
            assert_eq!(result["count"], count.min(5));
            assert_eq!(result["truncated"], truncated, "count={count}: {result}");
        }
        fs::write(&file, "Needle\nneedles\nprefix needle\n")?;
        fs::write(root.join("excluded.txt"), "needle\n")?;
        let result = paths
            .search_options(
                "needle",
                None,
                None,
                false,
                20,
                20_000,
                SearchOptions {
                    case: Some("insensitive"),
                    whole_word: true,
                    globs: vec!["*.txt", "!excluded.txt"],
                    column: true,
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(result["count"], 2, "{result}");
        let matches = result["matches"].as_array().unwrap();
        assert!(
            matches
                .iter()
                .any(|v| v.as_str().unwrap().contains(":1:1:Needle"))
        );
        assert!(
            matches
                .iter()
                .any(|v| v.as_str().unwrap().contains(":3:8:prefix needle"))
        );
        let structured = paths
            .search_options(
                "needle",
                Some(&value),
                None,
                false,
                20,
                20_000,
                SearchOptions {
                    case: Some("insensitive"),
                    whole_word: true,
                    structured: true,
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(structured["count"], 2, "{structured}");
        assert_eq!(structured["structured_matches"][1]["line_number"], 3);
        assert_eq!(
            structured["structured_matches"][1]["spans"][0]["column_byte"],
            8
        );
        fs::remove_dir_all(root)?;
        fs::remove_dir_all(state)?;
        Ok(())
    }

    #[test]
    fn development_binaries_find_checkout_ripgrep_and_prefer_their_own_bundle() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-rg-layout-{}", Uuid::new_v4()));
        let dist = root.join("dist/wejksv");
        let debug = root.join("wejksv-rust/target/debug");
        fs::create_dir_all(&dist)?;
        fs::create_dir_all(&debug)?;
        fs::create_dir_all(root.join("tools"))?;
        let checkout_rg = root.join("tools/rg.exe");
        fs::write(&checkout_rg, b"test fixture, not executable")?;
        assert!(bundled_ripgrep(&dist).is_none());
        fs::write(root.join("wejksv-rust/Cargo.toml"), b"[package]")?;
        fs::write(root.join("build.ps1"), b"# fixture")?;
        assert_eq!(bundled_ripgrep(&dist), Some(checkout_rg.clone()));
        assert_eq!(bundled_ripgrep(&debug), Some(checkout_rg));
        fs::create_dir_all(dist.join("tools"))?;
        let packaged_rg = dist.join("tools/rg.exe");
        fs::write(&packaged_rg, b"packaged fixture, not executable")?;
        assert_eq!(bundled_ripgrep(&dist), Some(packaged_rg));
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn text_read_distinguishes_missing_paths_and_directories() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-read-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));

        let missing = paths
            .read_text("missing.png", 1, 100, 10_000, 0)
            .unwrap_err()
            .to_string();
        assert!(missing.starts_with("File not found: "));

        let directory = paths
            .read_text(root.to_string_lossy().as_ref(), 1, 100, 10_000, 0)
            .unwrap_err()
            .to_string();
        assert!(directory.starts_with("Path is not a file: "));

        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn workspace_alias_and_safe_undo_work_together() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-workspace-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        fs::write(root.join("note.txt"), b"before")?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let opened = paths.open_workspace(root.to_string_lossy().as_ref(), None)?;
        let prefix = opened["path_prefix"].as_str().unwrap();
        let reference = format!("{prefix}note.txt");
        assert_eq!(
            paths.resolve(Some(&reference))?,
            root.join("note.txt").canonicalize()?
        );
        let written = paths.write_text(&reference, "after", false, None)?;
        let undo_id = written["undo_id"].as_str().unwrap().to_string();
        assert_eq!(fs::read_to_string(root.join("note.txt"))?, "after");
        paths.undo_edit("", Some(&undo_id), None)?;
        assert_eq!(fs::read_to_string(root.join("note.txt"))?, "before");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn invalid_workspace_and_drive_paths_report_typed_errors() -> Result<()> {
        let root = env::temp_dir().join(format!("wjk-invalid-paths-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("project"))?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let opened = paths.open_workspace(root.join("project").to_str().unwrap(), None)?;
        let prefix = opened["path_prefix"].as_str().unwrap();
        for value in [
            format!("{prefix}../outside.txt"),
            "@deadbeef00/x".into(),
            "bad\0path".into(),
        ] {
            let err = paths.resolve(Some(&value)).unwrap_err();
            assert!(crate::tool_error::kind(&err).is_some());
        }
        #[cfg(windows)]
        assert!(
            crate::tool_error::kind(&paths.resolve(Some("D:relative.txt")).unwrap_err()).is_some()
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn workspace_and_undo_survive_server_restart() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-durable-state-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let state = root.join("state");
        let file = root.join("note.txt");
        fs::write(&file, b"before")?;
        let (reference, undo_id) = {
            let paths = Paths::new(root.clone(), &root, state.clone());
            let opened = paths.open_workspace(root.to_string_lossy().as_ref(), None)?;
            let reference = format!("{}note.txt", opened["path_prefix"].as_str().unwrap());
            let written = paths.write_text(&reference, "after", false, None)?;
            (reference, written["undo_id"].as_str().unwrap().to_string())
        };
        let restored = Paths::new(root.clone(), &root, state);
        assert_eq!(restored.resolve(Some(&reference))?, file.canonicalize()?);
        restored.undo_edit("", Some(&undo_id), None)?;
        assert_eq!(fs::read_to_string(&file)?, "before");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn undo_refuses_a_file_changed_after_the_edit() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-undo-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let file = root.join("note.txt");
        fs::write(&file, b"before")?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let written = paths.write_text(file.to_string_lossy().as_ref(), "after", false, None)?;
        let undo_id = written["undo_id"].as_str().unwrap();
        fs::write(&file, b"changed elsewhere")?;
        assert!(paths.undo_edit("", Some(undo_id), None).is_err());
        assert_eq!(fs::read_to_string(&file)?, "changed elsewhere");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn truncated_command_output_is_preserved_in_a_file() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-output-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let processes = Processes::new(root.join("output"));
        let result = processes
            .run("[Console]::Out.Write(('x' * 1500))", &root, 10, 1000)
            .await?;
        assert_eq!(result["output_truncated"], true);
        let artifact = PathBuf::from(result["stdout_artifact_path"].as_str().unwrap());
        assert!(artifact.is_file());
        assert_eq!(fs::read_to_string(&artifact)?.chars().count(), 1500);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn cross_volume_cleanup_preserves_source_if_either_tree_changed() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-move-drift-{}", Uuid::new_v4()));
        let source = root.join("source");
        let dest = root.join("dest");
        fs::create_dir_all(&source)?;
        fs::write(source.join("file"), b"before")?;
        copy_path_data(&source, &dest)?;
        let expected = tree_manifest(&dest)?;
        fs::write(source.join("file"), b"external")?;
        assert!(
            finish_cross_volume_move(&source, &dest, &expected, security::Mode::Inherit, None)
                .is_err()
        );
        assert_eq!(fs::read(source.join("file"))?, b"external");
        fs::write(source.join("file"), b"before")?;
        fs::write(dest.join("file"), b"external")?;
        assert!(
            finish_cross_volume_move(&source, &dest, &expected, security::Mode::Inherit, None)
                .is_err()
        );
        assert!(source.exists());
        fs::write(dest.join("file"), b"before")?;
        finish_cross_volume_move(&source, &dest, &expected, security::Mode::Inherit, None)?;
        assert!(!source.exists());
        assert_eq!(fs::read(dest.join("file"))?, b"before");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn staged_copy_and_backup_preserve_concurrent_destination() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-copy-conflict-{}", Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let source = root.join("source");
        let destination = root.join("destination");
        fs::write(&source, b"source")?;
        fs::write(&destination, b"original")?;
        let stage = CopyStage::new(&source, &destination)?;
        let backup = backup_existing(&destination, true)?.unwrap();
        fs::write(&destination, b"external")?;
        assert!(publish_new_path(&stage.payload, &destination).is_err());
        assert!(restore_backup(&destination, Some(&backup)).is_err());
        assert_eq!(fs::read(&destination)?, b"external");
        assert_eq!(fs::read(&backup)?, b"original");
        drop(stage);
        assert_eq!(fs::read(&source)?, b"source");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn recursive_operations_cannot_bypass_nested_rules_or_overlap() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-recursive-policy-{}", Uuid::new_v4()));
        let source = root.join("source");
        let private = source.join("private");
        let dest = root.join("destination");
        fs::create_dir_all(&private)?;
        fs::write(private.join("secret.txt"), "keep")?;
        let paths = Paths::new_with_rules(
            root.clone(),
            &root,
            root.join("state"),
            vec![PathRule {
                path: private.clone(),
                read: false,
                write: false,
            }],
        );
        let src = source.to_str().unwrap();
        let dst = dest.to_str().unwrap();
        assert!(paths.copy(src, dst, false, None).is_err());
        assert!(paths.move_path(src, dst, false, None).is_err());
        assert!(paths.delete(src, true, src, None).is_err());
        assert!(!dest.exists());
        assert_eq!(fs::read_to_string(private.join("secret.txt"))?, "keep");
        let unrestricted = Paths::new(root.clone(), &root, root.join("state2"));
        let child = source.join("nested");
        assert!(
            unrestricted
                .copy(src, child.to_str().unwrap(), false, None)
                .is_err()
        );
        assert!(
            unrestricted
                .move_path(src, child.to_str().unwrap(), false, None)
                .is_err()
        );
        assert!(!child.exists());
        let projected = Paths::new_with_rules(
            root.clone(),
            &root,
            root.join("state3"),
            vec![PathRule {
                path: dest.join("private"),
                read: true,
                write: false,
            }],
        );
        assert!(projected.copy(src, dst, false, None).is_err());
        assert!(projected.move_path(src, dst, false, None).is_err());
        assert!(!dest.exists());
        unrestricted.copy(src, dst, false, None)?;
        assert_eq!(fs::read_to_string(dest.join("private/secret.txt"))?, "keep");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn path_policy_only_restricts_selected_paths_and_uses_most_specific_rule() -> Result<()> {
        let root = env::temp_dir().join(format!("webjk-path-policy-{}", Uuid::new_v4()));
        let denied = root.join("private");
        let readable = denied.join("readable");
        let outside = root.join("public");
        fs::create_dir_all(&denied)?;
        fs::create_dir_all(&readable)?;
        fs::create_dir_all(&outside)?;
        let paths = Paths::new_with_rules(
            root.clone(),
            &root,
            root.join("state"),
            vec![
                PathRule {
                    path: denied.clone(),
                    read: false,
                    write: false,
                },
                PathRule {
                    path: readable.clone(),
                    read: true,
                    write: false,
                },
            ],
        );
        let denied_root = denied.to_string_lossy();
        assert!(paths.open_workspace(&denied_root, Some(5)).is_err());
        let readable_root = readable.to_string_lossy();
        let allowed = paths.open_workspace(&readable_root, Some(5))?;
        assert_eq!(allowed["first_page"]["returned"], 0);
        assert!(paths.require_read(&denied.join("note.txt")).is_err());
        assert!(paths.require_write(&denied.join("note.txt")).is_err());
        assert!(paths.require_read(&readable.join("note.txt")).is_ok());
        assert!(paths.require_write(&readable.join("note.txt")).is_err());
        assert!(paths.require_read(&outside.join("note.txt")).is_ok());
        assert!(paths.require_write(&outside.join("note.txt")).is_ok());
        assert!(paths.scoped_path(&root, "..\\outside.txt").is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
