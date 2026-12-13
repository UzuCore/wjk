use crate::{
    config::{PathRule, atomic_write},
    instructions,
    state::now,
};
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use path_clean::PathClean;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{
    collections::{HashMap, VecDeque},
    env,
    fmt::Write as _,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
};
use uuid::Uuid;

pub const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TOOL_OUTPUT: usize = 200_000;
pub const MAX_READ_CHARS: usize = 50_000;
const PROCESS_TAIL_LIMIT: usize = 200_000;
const MAX_WORKSPACES: usize = 128;
pub const WORKSPACE_TTL_SECONDS: u64 = 86_400;
const MAX_UNDO_ENTRIES: usize = 32;
const MAX_UNDO_BYTES: usize = 16 * 1024 * 1024;
pub const UNDO_TTL_SECONDS: u64 = 86_400;

pub fn process_isolation_mode() -> &'static str {
    if cfg!(windows) {
        "job_object_with_process_tree_fallback"
    } else {
        "process_tree"
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct WorkspaceRecord {
    root: PathBuf,
    instructions_digest: String,
    last_seen: u64,
}

struct Workspaces {
    rows: Mutex<HashMap<String, WorkspaceRecord>>,
    state_path: PathBuf,
}

#[derive(Clone)]
struct UndoChange {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after_sha256: Option<String>,
}

#[derive(Clone)]
struct UndoRecord {
    id: String,
    created_at: u64,
    changes: Vec<UndoChange>,
    stored_bytes: usize,
    instructions_digest: String,
}

#[derive(Serialize, Deserialize)]
struct UndoChangeDisk {
    path: PathBuf,
    before_base64: Option<String>,
    after_sha256: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct UndoRecordDisk {
    id: String,
    created_at: u64,
    changes: Vec<UndoChangeDisk>,
    stored_bytes: usize,
    instructions_digest: String,
}

#[derive(Default)]
struct UndoInner {
    rows: VecDeque<UndoRecord>,
    stored_bytes: usize,
}

struct EditHistory {
    inner: Mutex<UndoInner>,
    state_path: PathBuf,
}

#[derive(Clone)]
pub struct Paths {
    pub base: PathBuf,
    pub rg: Option<PathBuf>,
    workspaces: Arc<Workspaces>,
    edits: Arc<EditHistory>,
    path_rules: Arc<Vec<PathRule>>,
}

impl Workspaces {
    fn load(state_path: PathBuf) -> Self {
        let timestamp = now();
        let mut rows = fs::read(&state_path)
            .ok()
            .and_then(|payload| {
                serde_json::from_slice::<HashMap<String, WorkspaceRecord>>(&payload).ok()
            })
            .unwrap_or_default();
        rows.retain(|_, row| {
            timestamp.saturating_sub(row.last_seen) <= WORKSPACE_TTL_SECONDS && row.root.is_dir()
        });
        let state = Self {
            rows: Mutex::new(rows),
            state_path,
        };
        let _ = state.persist();
        state
    }

    fn persist(&self) -> Result<()> {
        let payload = serde_json::to_vec_pretty(&*self.rows.lock())?;
        atomic_write(&self.state_path, &payload)
    }
}

impl UndoRecordDisk {
    fn from_record(record: &UndoRecord) -> Self {
        Self {
            id: record.id.clone(),
            created_at: record.created_at,
            changes: record
                .changes
                .iter()
                .map(|change| UndoChangeDisk {
                    path: change.path.clone(),
                    before_base64: change.before.as_ref().map(|bytes| STANDARD.encode(bytes)),
                    after_sha256: change.after_sha256.clone(),
                })
                .collect(),
            stored_bytes: record.stored_bytes,
            instructions_digest: record.instructions_digest.clone(),
        }
    }

    fn into_record(self) -> Option<UndoRecord> {
        let mut changes = Vec::with_capacity(self.changes.len());
        let mut stored_bytes = 0usize;
        for change in self.changes {
            let before = match change.before_base64 {
                Some(encoded) => {
                    let decoded = STANDARD.decode(encoded).ok()?;
                    stored_bytes = stored_bytes.saturating_add(decoded.len());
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
        let rows = fs::read(&state_path)
            .ok()
            .and_then(|payload| serde_json::from_slice::<Vec<UndoRecordDisk>>(&payload).ok())
            .unwrap_or_default();
        let mut inner = UndoInner::default();
        for record in rows {
            if timestamp.saturating_sub(record.created_at) > UNDO_TTL_SECONDS {
                continue;
            }
            if let Some(record) = record.into_record() {
                inner.stored_bytes = inner.stored_bytes.saturating_add(record.stored_bytes);
                inner.rows.push_back(record);
            }
        }
        Self::prune_locked(&mut inner, timestamp);
        let state = Self {
            inner: Mutex::new(inner),
            state_path,
        };
        let _ = state.persist();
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
        let rows = inner
            .rows
            .iter()
            .map(UndoRecordDisk::from_record)
            .collect::<Vec<_>>();
        atomic_write(&self.state_path, &serde_json::to_vec_pretty(&rows)?)
    }

    fn persist(&self) -> Result<()> {
        self.persist_locked(&self.inner.lock())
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
            path_rules: Arc::new(path_rules),
        }
    }

    fn policy_path(path: &Path) -> PathBuf {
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
        bail!("path read access is denied: {}", path.display())
    }

    pub fn require_write(&self, path: &Path) -> Result<()> {
        if self.allowed(path, true) {
            return Ok(());
        }
        bail!("path write access is denied: {}", path.display())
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
    pub fn resolve(&self, value: Option<&str>) -> PathBuf {
        if let Some(value) = value
            && let Some((workspace_id, relative)) = workspace_reference(value)
        {
            let timestamp = now();
            let (resolved, should_persist) = {
                let mut rows = self.workspaces.rows.lock();
                let before = rows.len();
                rows.retain(|_, row| {
                    timestamp.saturating_sub(row.last_seen) <= WORKSPACE_TTL_SECONDS
                });
                let mut should_persist = rows.len() != before;
                let resolved = if let Some(row) = rows.get_mut(workspace_id) {
                    should_persist |= timestamp.saturating_sub(row.last_seen) >= 60;
                    row.last_seen = timestamp;
                    let candidate = if relative.is_empty() {
                        row.root.clone()
                    } else {
                        row.root.join(relative).clean()
                    };
                    if path_within(&candidate, &row.root) {
                        candidate
                    } else {
                        PathBuf::from(format!("NUL:\\webjk-workspace-escape-{workspace_id}"))
                    }
                } else {
                    PathBuf::from(format!("NUL:\\webjk-unknown-workspace-{workspace_id}"))
                };
                (resolved, should_persist)
            };
            if should_persist {
                let _ = self.workspaces.persist();
            }
            return resolved;
        }
        let raw = value.map(expand_home).unwrap_or_else(|| self.base.clone());
        if raw.is_absolute() {
            raw.clean()
        } else {
            self.base.join(raw).clean()
        }
    }
    pub fn open_workspace(&self, value: &str, first_page_entries: Option<usize>) -> Result<Value> {
        let requested = self.resolve(Some(value));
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
        let context = instructions::context(std::slice::from_ref(&root))?;
        let digest = context["digest"].as_str().unwrap_or("").to_string();
        let normalized = root.display().to_string().to_lowercase();
        let id = hex::encode(Sha256::digest(normalized.as_bytes()))[..10].to_string();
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
        Ok(workspace)
    }
    fn workspace_for(&self, value: Option<&str>) -> Option<WorkspaceRecord> {
        let (id, _) = workspace_reference(value?)?;
        self.workspaces.rows.lock().get(id).cloned()
    }
    fn attach_context(
        &self,
        mut result: Value,
        value: Option<&str>,
        target: &Path,
    ) -> Result<Value> {
        let Some(workspace) = self.workspace_for(value) else {
            return instructions::attach(result, std::slice::from_ref(&target.to_path_buf()));
        };
        let context = instructions::context(std::slice::from_ref(&target.to_path_buf()))?;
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
        let context = instructions::context(paths)?;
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
            values.iter().map(|p| self.resolve(Some(p))).collect()
        };
        for path in &paths {
            self.require_read(path)?;
        }
        let mut ctx = instructions::context(&paths)?;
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
    pub fn list_directory(
        &self,
        value: Option<&str>,
        max: usize,
        cursor: Option<&str>,
        details: bool,
    ) -> Result<Value> {
        let target = self.resolve(value);
        let page = self.directory_page(&target, max, cursor, details)?;
        self.attach_context(page, value, &target)
    }

    fn directory_page(
        &self,
        target: &Path,
        max: usize,
        cursor: Option<&str>,
        details: bool,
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
        let mut rows = Vec::new();
        for item in fs::read_dir(target)? {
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
            rows.push((
                item.file_name().to_string_lossy().into_owned(),
                item.path(),
                kind,
            ));
        }
        rows.sort_by_cached_key(|row| (row.2 != "directory", row.0.to_lowercase()));
        let total = rows.len();
        if offset > total {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "cursor is past the end of the directory",
            ));
        }
        let end = offset.saturating_add(limit).min(total);
        let page = &rows[offset..end];
        let entries: Vec<Value> = if details {
            page.iter()
                .map(|(name, path, kind)| {
                    let meta = fs::symlink_metadata(path).ok();
                    let modified = meta
                        .as_ref()
                        .and_then(|value| value.modified().ok())
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|duration| duration.as_secs());
                    json!({
                        "name":name,
                        "path":path.display().to_string(),
                        "type":kind,
                        "size":meta.as_ref().and_then(|value|if value.is_file(){Some(value.len())}else{None}),
                        "modified_at":modified
                    })
                })
                .collect()
        } else {
            page.iter()
                .map(|(name, _, kind)| {
                    if *kind == "directory" {
                        json!(format!("{name}/"))
                    } else {
                        json!(name)
                    }
                })
                .collect()
        };
        let next_cursor = (end < total).then(|| end.to_string());
        Ok(json!({
            "path":target.display().to_string(),
            "entries":entries,
            "entry_format":if details { "full" } else { "names" },
            "returned":page.len(),
            "total":total,
            "truncated":next_cursor.is_some(),
            "next_cursor":next_cursor
        }))
    }
    pub fn read_text(
        &self,
        value: &str,
        start_line: usize,
        max_lines: usize,
        max_chars: usize,
        start_char: usize,
    ) -> Result<Value> {
        let target = self.resolve(Some(value));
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
        let file = fs::File::open(&target)?;
        let size = file.metadata()?.len();
        if size > MAX_TEXT_BYTES as u64 {
            bail!("File is larger than {MAX_TEXT_BYTES} bytes")
        }
        // The file can grow after the metadata check. Bound the actual read too,
        // while retaining the original UTF-8/BOM, cursor and response semantics.
        let mut payload = Vec::with_capacity(size as usize + 1);
        std::io::Read::read_to_end(
            &mut std::io::Read::take(file, MAX_TEXT_BYTES as u64 + 1),
            &mut payload,
        )?;
        if payload.len() > MAX_TEXT_BYTES {
            bail!("File is larger than {MAX_TEXT_BYTES} bytes")
        }
        if payload.iter().take(8192).any(|b| *b == 0) {
            bail!("Binary files are not returned as text")
        }
        let text = String::from_utf8_lossy(
            payload
                .strip_prefix(&[0xef, 0xbb, 0xbf])
                .unwrap_or(&payload),
        );
        let total_lines = text.split_inclusive('\n').count();
        let mut line_idx = start_line.saturating_sub(1);
        let mut char_idx = start_char;
        let mut selected = String::new();
        let mut selected_chars = 0usize;
        let mut touched = 0;
        let char_limit = max_chars.clamp(1000, MAX_READ_CHARS);
        let mut lines = text.split_inclusive('\n').skip(line_idx);
        while line_idx < total_lines
            && touched < max_lines.clamp(1, 10_000)
            && selected_chars < char_limit
        {
            let Some(line) = lines.next() else { break };
            let line_chars = line.chars().count();
            let offset = char_idx.min(line_chars);
            let remaining = char_limit - selected_chars;
            let take = (line_chars - offset).min(remaining);
            selected.extend(line.chars().skip(offset).take(take));
            selected_chars += take;
            touched += 1;
            if offset + take < line_chars {
                char_idx = offset + take;
                break;
            } else {
                line_idx += 1;
                char_idx = 0
            }
        }
        let more = line_idx < total_lines;
        let hash = hex::encode(Sha256::digest(selected.as_bytes()));
        self.attach_context(
            json!({"path":target.display().to_string(),"content":selected,"start_line":start_line.max(1),"start_char":start_char,"returned_lines":touched,"returned_chars":selected_chars,"total_lines":total_lines,"truncated":more,"next_start_line":if more{Some(line_idx+1)}else{None},"next_start_char":if more{Some(char_idx)}else{None},"content_sha256":hash,"size":payload.len()}),
            Some(value),
            &target,
        )
    }
    pub fn write_text(
        &self,
        value: &str,
        content: &str,
        parents: bool,
        digest: Option<&str>,
    ) -> Result<Value> {
        let target = self.resolve(Some(value));
        self.require_write(&target)?;
        self.require_context(&[value], std::slice::from_ref(&target), digest)?;
        if content.len() > MAX_TEXT_BYTES {
            bail!("Content is larger than {MAX_TEXT_BYTES} bytes")
        }
        if parents {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?
            }
        } else if !target.parent().is_some_and(Path::is_dir) {
            bail!("{}", target.parent().unwrap_or(Path::new("")).display())
        }
        let before = snapshot_before(std::slice::from_ref(&target))?;
        atomic_write(&target, content.as_bytes())?;
        let undo_id = self.edits.record(before)?;
        let undo_available = undo_id.is_some();
        Ok(
            json!({"path":target.display().to_string(),"bytes_written":content.len(),"undo_id":undo_id,"undo_available":undo_available}),
        )
    }
    pub fn replace_text(
        &self,
        value: &str,
        old: &str,
        new: &str,
        count: usize,
        digest: Option<&str>,
    ) -> Result<Value> {
        if old.is_empty() {
            bail!("The old text cannot be empty")
        }
        let target = self.resolve(Some(value));
        self.require_write(&target)?;
        self.require_context(&[value], std::slice::from_ref(&target), digest)?;
        if fs::metadata(&target)?.len() > MAX_TEXT_BYTES as u64 {
            bail!("File is larger than {MAX_TEXT_BYTES} bytes")
        }
        let payload = fs::read(&target)?;
        let text = String::from_utf8(payload)?;
        let occurrences = text.matches(old).count();
        if occurrences == 0 {
            bail!("Old text was not found")
        }
        let updated = if count > 0 {
            text.replacen(old, new, count)
        } else {
            text.replace(old, new)
        };
        let before = snapshot_before(std::slice::from_ref(&target))?;
        atomic_write(&target, updated.as_bytes())?;
        let undo_id = self.edits.record(before)?;
        let undo_available = undo_id.is_some();
        Ok(
            json!({"path":target.display().to_string(),"replacements":if count>0{occurrences.min(count)}else{occurrences},"undo_id":undo_id,"undo_available":undo_available}),
        )
    }
    pub fn mkdir(&self, value: &str, parents: bool, digest: Option<&str>) -> Result<Value> {
        let target = self.resolve(Some(value));
        self.require_write(&target)?;
        self.require_context(&[value], std::slice::from_ref(&target), digest)?;
        if parents {
            fs::create_dir_all(&target)?
        } else {
            fs::create_dir(&target)?
        }
        Ok(json!({"path":target.display().to_string(),"created":true}))
    }
    pub fn copy(
        &self,
        src: &str,
        dst: &str,
        overwrite: bool,
        digest: Option<&str>,
    ) -> Result<Value> {
        let source = self.resolve(Some(src));
        let destination = self.resolve(Some(dst));
        self.require_read(&source)?;
        self.require_write(&destination)?;
        self.require_context(&[src, dst], &[source.clone(), destination.clone()], digest)?;
        if !source.exists() {
            bail!("{}", source.display())
        }
        if source == destination {
            bail!("source and destination must be different")
        }
        if path_lexists(&destination) && !overwrite {
            bail!("{} already exists", destination.display())
        }
        if let Some(p) = destination.parent() {
            fs::create_dir_all(p)?
        }
        let backup = backup_existing(&destination)?;
        let copied = copy_path_data(&source, &destination);
        if let Err(error) = copied {
            let _ = remove_path_if_exists(&destination);
            restore_backup(&destination, backup.as_deref())?;
            return Err(error);
        }
        discard_backup(backup.as_deref())?;
        Ok(
            json!({"source":source.display().to_string(),"destination":destination.display().to_string(),"copied":true}),
        )
    }
    pub fn move_path(
        &self,
        src: &str,
        dst: &str,
        overwrite: bool,
        digest: Option<&str>,
    ) -> Result<Value> {
        let source = self.resolve(Some(src));
        let destination = self.resolve(Some(dst));
        self.require_read(&source)?;
        self.require_write(&source)?;
        self.require_write(&destination)?;
        self.require_context(&[src, dst], &[source.clone(), destination.clone()], digest)?;
        if !source.exists() {
            bail!("{}", source.display())
        }
        if source == destination {
            bail!("source and destination must be different")
        }
        if path_lexists(&destination) && !overwrite {
            bail!("{} already exists", destination.display())
        }
        if let Some(p) = destination.parent() {
            fs::create_dir_all(p)?
        }
        let backup = backup_existing(&destination)?;
        if let Err(error) = move_path_data(&source, &destination) {
            let _ = remove_path_if_exists(&destination);
            restore_backup(&destination, backup.as_deref())?;
            return Err(error);
        }
        discard_backup(backup.as_deref())?;
        Ok(
            json!({"source":source.display().to_string(),"destination":destination.display().to_string(),"moved":true}),
        )
    }
    pub fn delete(
        &self,
        value: &str,
        recursive: bool,
        confirm: &str,
        digest: Option<&str>,
    ) -> Result<Value> {
        let target = self.resolve(Some(value));
        self.require_write(&target)?;
        self.require_context(&[value], std::slice::from_ref(&target), digest)?;
        let expected = target.display().to_string();
        let confirmed = self.resolve(Some(confirm)).display().to_string();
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
        remove_path(&target)?;
        Ok(json!({"deleted":expected}))
    }
    pub async fn search(
        &self,
        query: &str,
        path: Option<&str>,
        glob: Option<&str>,
        regex: bool,
        max_results: usize,
        max_chars: usize,
    ) -> Result<Value> {
        let target = self.resolve(path);
        self.require_read(&target)?;
        let (rg_targets, mut skipped_reserved) = ripgrep_targets(&target)?;
        if rg_targets.is_empty() {
            return self.attach_context(
                json!({"path":target.display().to_string(),"query":query,"engine":"rg","count":0,"matches":[],"returned_chars":0,"truncated":false,"skipped_windows_reserved":true}),
                path,
                &target,
            );
        }
        let rg = self.rg.as_ref().context("ripgrep is not available")?;
        let limit = max_results.clamp(1, 500);
        let char_limit = max_chars.clamp(1000, MAX_READ_CHARS);
        let mut cmd = Command::new(rg);
        cmd.args([
            "--line-number",
            "--no-heading",
            "--color",
            "never",
            "--max-count",
            &limit.to_string(),
        ]);
        if !regex {
            cmd.arg("--fixed-strings");
        }
        if let Some(g) = glob {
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
        let mut child = cmd.spawn()?;
        let pid = child.id().unwrap_or(0);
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
        let timed_out = tokio::time::timeout(Duration::from_secs(60), read).await;
        match timed_out {
            Ok(value) => value?,
            Err(_) => truncated = true,
        }
        if truncated {
            terminate_tree(pid).await
        }
        let status = child.wait().await?;
        let _ = tokio::time::timeout(Duration::from_secs(2), stderr_task).await;
        let error = stderr.lock().tail(20_000);
        let mut inaccessible_warning = None;
        if !matches!(status.code(), Some(0 | 1)) && !truncated {
            if windows_reserved_error(&error) {
                skipped_reserved = true;
            } else if target.is_dir() && recoverable_ripgrep_scan_error(&error) {
                inaccessible_warning = Some(error.trim().chars().take(2_000).collect::<String>());
            } else {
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
        let matches: Vec<String> = raw.lines().take(limit).map(str::to_string).collect();
        let returned_chars = matches.iter().map(|v| v.chars().count()).sum::<usize>()
            + matches.len().saturating_sub(1);
        let mut result = json!({"path":target.display().to_string(),"query":query,"engine":"rg","count":matches.len(),"matches":matches,"returned_chars":returned_chars,"truncated":truncated});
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
        let target = self.resolve(path);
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
        let limit = max.clamp(1000, MAX_TOOL_OUTPUT);
        let mut remaining = limit;
        let mut any = false;
        let status = git_piece(&repo, &["status", "--short"], &mut remaining, &mut any).await?;
        let stat = git_piece(
            &repo,
            &["diff", "--stat", "--no-ext-diff"],
            &mut remaining,
            &mut any,
        )
        .await?;
        let unstaged = git_piece(
            &repo,
            &["diff", "--no-ext-diff", "--no-color"],
            &mut remaining,
            &mut any,
        )
        .await?;
        let staged = git_piece(
            &repo,
            &["diff", "--cached", "--no-ext-diff", "--no-color"],
            &mut remaining,
            &mut any,
        )
        .await?;
        Ok(
            json!({"repo_root":repo,"status":status,"stat":stat,"unstaged_diff":unstaged,"staged_diff":staged,"truncated":any}),
        )
    }
    pub fn apply_patch(&self, patch: &str, digest: Option<&str>) -> Result<Value> {
        let affected = crate::patch::affected_paths(self, patch)?;
        for path in &affected {
            self.require_write(path)?;
        }
        let before = snapshot_before(&affected)?;
        let mut result = crate::patch::apply(self, patch, digest)?;
        let undo_id = self.edits.record(before)?;
        let undo_available = undo_id.is_some();
        let object = result.as_object_mut().unwrap();
        object.insert("undo_id".into(), json!(undo_id));
        object.insert("undo_available".into(), json!(undo_available));
        Ok(result)
    }
    pub fn undo_edit(&self, edit_id: Option<&str>, digest: Option<&str>) -> Result<Value> {
        for path in self.edits.paths(edit_id)? {
            self.require_write(&path)?;
        }
        self.edits.undo(edit_id, digest)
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
            .is_some_and(|rest| rest.starts_with(['/', '\\']))
}

fn file_sha256(path: &Path) -> Result<Option<String>> {
    if !path_lexists(path) {
        return Ok(None);
    }
    if !path.is_file() {
        bail!("Undo history supports files only: {}", path.display())
    }
    if fs::metadata(path)?.len() > MAX_TEXT_BYTES as u64 {
        bail!(
            "File is larger than {MAX_TEXT_BYTES} bytes: {}",
            path.display()
        )
    }
    Ok(Some(hex::encode(Sha256::digest(fs::read(path)?))))
}

fn snapshot_before(paths: &[PathBuf]) -> Result<Vec<(PathBuf, Option<Vec<u8>>)>> {
    let mut unique = HashMap::new();
    for path in paths {
        let key = path.clean().display().to_string().to_lowercase();
        if unique.contains_key(&key) {
            continue;
        }
        let content = if path_lexists(path) {
            if !path.is_file() {
                bail!("Undo history supports files only: {}", path.display())
            }
            if fs::metadata(path)?.len() > MAX_TEXT_BYTES as u64 {
                bail!(
                    "File is larger than {MAX_TEXT_BYTES} bytes: {}",
                    path.display()
                )
            }
            Some(fs::read(path)?)
        } else {
            None
        };
        unique.insert(key, (path.clone(), content));
    }
    Ok(unique.into_values().collect())
}

impl EditHistory {
    fn record(&self, before: Vec<(PathBuf, Option<Vec<u8>>)>) -> Result<Option<String>> {
        let stored_bytes = before
            .iter()
            .filter_map(|(_, content)| content.as_ref().map(Vec::len))
            .sum::<usize>();
        if stored_bytes > MAX_UNDO_BYTES {
            return Ok(None);
        }
        let mut changes = Vec::with_capacity(before.len());
        for (path, content) in before {
            changes.push(UndoChange {
                after_sha256: file_sha256(&path)?,
                path,
                before: content,
            });
        }
        if changes.iter().all(|change| {
            change
                .before
                .as_ref()
                .map(|content| hex::encode(Sha256::digest(content)))
                == change.after_sha256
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
        inner.rows.push_back(record);
        Self::prune_locked(&mut inner, now());
        let _ = self.persist_locked(&inner);
        Ok(Some(id))
    }

    fn undo(&self, edit_id: Option<&str>, digest: Option<&str>) -> Result<Value> {
        let record = {
            let mut inner = self.inner.lock();
            Self::prune_locked(&mut inner, now());
            let _ = self.persist_locked(&inner);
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
        let paths = record
            .changes
            .iter()
            .map(|change| change.path.clone())
            .collect::<Vec<_>>();
        let context = instructions::context(&paths)?;
        if context["found"].as_bool() == Some(true)
            && context["digest"].as_str() != digest
            && context["digest"].as_str().unwrap_or("") != record.instructions_digest
        {
            bail!("AGENTS.md changed after this edit; read the new instructions before undoing")
        }
        for change in &record.changes {
            if file_sha256(&change.path)? != change.after_sha256 {
                bail!(
                    "Refusing undo because the file changed after the recorded edit: {}",
                    change.path.display()
                )
            }
        }
        let rollback = snapshot_before(&paths)?;
        let restored = (|| -> Result<()> {
            for change in &record.changes {
                match &change.before {
                    Some(content) => atomic_write(&change.path, content)?,
                    None => {
                        if path_lexists(&change.path) {
                            fs::remove_file(&change.path)?;
                        }
                    }
                }
            }
            Ok(())
        })();
        if let Err(error) = restored {
            for (path, content) in rollback {
                match content {
                    Some(content) => {
                        let _ = atomic_write(&path, &content);
                    }
                    None => {
                        if path_lexists(&path) {
                            let _ = fs::remove_file(path);
                        }
                    }
                }
            }
            bail!("Undo failed and the current state was restored: {error}")
        }
        let mut inner = self.inner.lock();
        if let Some(index) = inner.rows.iter().position(|item| item.id == record.id)
            && let Some(removed) = inner.rows.remove(index)
        {
            inner.stored_bytes = inner.stored_bytes.saturating_sub(removed.stored_bytes);
        }
        let _ = self.persist_locked(&inner);
        Ok(json!({
            "undone":record.id,
            "created_at":record.created_at,
            "file_count":record.changes.len(),
            "files":record.changes.iter().map(|change|change.path.display().to_string()).collect::<Vec<_>>()
        }))
    }

    fn paths(&self, edit_id: Option<&str>) -> Result<Vec<PathBuf>> {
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
            } else if !entry.file_name().to_string_lossy().starts_with('.') {
                all.push(path)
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
fn backup_existing(path: &Path) -> Result<Option<PathBuf>> {
    if !path_lexists(path) {
        return Ok(None);
    }
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("path");
    let backup = path.with_file_name(format!(".{name}.webjk-backup-{}", Uuid::new_v4().simple()));
    retry_transient_file_lock(|| fs::rename(path, &backup))?;
    Ok(Some(backup))
}
fn restore_backup(path: &Path, backup: Option<&Path>) -> Result<()> {
    if let Some(backup) = backup {
        retry_transient_file_lock(|| fs::rename(backup, path))?;
    }
    Ok(())
}
fn discard_backup(backup: Option<&Path>) -> Result<()> {
    if let Some(backup) = backup {
        remove_path_if_exists(backup)?;
    }
    Ok(())
}
fn copy_path_data(source: &Path, destination: &Path) -> Result<()> {
    if source.is_dir() {
        copy_dir(source, destination)
    } else {
        fs::copy(source, destination)?;
        Ok(())
    }
}
fn move_path_data(source: &Path, destination: &Path) -> Result<()> {
    match retry_transient_file_lock(|| fs::rename(source, destination)) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(error) if error.raw_os_error() == Some(17) => {
            copy_path_data(source, destination)?;
            if let Err(remove_error) = remove_path(source) {
                let _ = remove_path_if_exists(destination);
                return Err(remove_error);
            }
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}
fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for item in fs::read_dir(src)? {
        let item = item?;
        let to = dst.join(item.file_name());
        if item.path().is_dir() {
            copy_dir(&item.path(), &to)?
        } else {
            fs::copy(item.path(), to)?;
        }
    }
    Ok(())
}
#[cfg(test)]
fn bounded(value: &str, max: usize) -> (String, bool, usize) {
    bounded_edges(value, value, value.chars().count(), max)
}
fn bounded_edges(head: &str, tail: &str, total: usize, max: usize) -> (String, bool, usize) {
    if total <= max {
        return (head.chars().take(total).collect(), false, 0);
    }
    let mut omitted = total;
    let mut marker = String::new();
    let (mut head_chars, mut tail_chars) = (0, 0);
    for _ in 0..4 {
        marker = format!("\n...[webjk: output truncated; omitted {omitted} chars]...\n");
        if marker.chars().count() >= max {
            return (marker.chars().take(max).collect(), true, total);
        }
        let budget = max - marker.chars().count();
        head_chars = budget * 2 / 3;
        tail_chars = budget - head_chars;
        let updated = total - head_chars - tail_chars;
        if updated == omitted {
            break;
        }
        omitted = updated;
    }
    let beginning: String = head.chars().take(head_chars).collect();
    let ending: String = tail
        .chars()
        .rev()
        .take(tail_chars)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (format!("{beginning}{marker}{ending}"), true, omitted)
}
struct LimitedOutput {
    code: i32,
    stdout: String,
    stderr: String,
    truncated: bool,
    timed_out: bool,
}

async fn command_limited(
    program: &str,
    args: &[&str],
    max: usize,
    timeout: u64,
) -> Result<LimitedOutput> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags_no_window();
    sanitize_env(&mut command);
    let mut child = command.spawn()?;
    let pid = child.id().unwrap_or(0);
    let mut stdout = child
        .stdout
        .take()
        .context("command stdout pipe was not created")?;
    let stderr = Arc::new(Mutex::new(Capture::new(0, 20_000)));
    let stderr_task = spawn_capture(child.stderr.take(), stderr.clone(), "");
    let mut text = String::new();
    let mut chars = 0usize;
    let mut truncated = false;
    let read = async {
        let mut buffer = [0u8; 8192];
        let mut decoder = Utf8StreamDecoder::default();
        loop {
            let count = stdout.read(&mut buffer).await?;
            if count == 0 {
                for ch in decoder.finish().chars() {
                    if chars >= max {
                        truncated = true;
                        return Ok::<(), std::io::Error>(());
                    }
                    text.push(ch);
                    chars += 1;
                }
                break;
            }
            for ch in decoder.push(&buffer[..count]).chars() {
                if chars >= max {
                    truncated = true;
                    return Ok::<(), std::io::Error>(());
                }
                text.push(ch);
                chars += 1;
            }
        }
        Ok::<(), std::io::Error>(())
    };
    let timed_out = match tokio::time::timeout(Duration::from_secs(timeout), read).await {
        Ok(value) => {
            value?;
            false
        }
        Err(_) => true,
    };
    if truncated || timed_out {
        terminate_tree(pid).await;
    }
    let status = child.wait().await?;
    let _ = tokio::time::timeout(Duration::from_secs(2), stderr_task).await;
    let stderr = stderr.lock().tail(20_000);
    Ok(LimitedOutput {
        code: status.code().unwrap_or(-1),
        stdout: text,
        stderr,
        truncated,
        timed_out,
    })
}

async fn git_piece(
    repo: &str,
    args: &[&str],
    remaining: &mut usize,
    any: &mut bool,
) -> Result<String> {
    if *remaining == 0 {
        *any = true;
        return Ok(String::new());
    }
    let mut full = vec!["-C", repo];
    full.extend_from_slice(args);
    let result = command_limited("git", &full, *remaining, 30).await?;
    if result.timed_out {
        bail!("git {} timed out", args.join(" "));
    }
    if result.code != 0 && !result.truncated {
        bail!(
            "{}",
            if result.stderr.trim().is_empty() {
                format!("git {} failed", args.join(" "))
            } else {
                result.stderr.trim().to_string()
            }
        );
    }
    let used = result.stdout.chars().count();
    *remaining = (*remaining).saturating_sub(used);
    *any |= result.truncated;
    Ok(result.stdout)
}

trait NoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}
impl NoWindow for Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            self.creation_flags(0x08000000);
        }
        self
    }
}

#[derive(Default)]
struct Utf8StreamDecoder {
    pending: Vec<u8>,
}
impl Utf8StreamDecoder {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut output = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(text) => {
                    output.push_str(text);
                    self.pending.clear();
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    if valid > 0 {
                        output.push_str(unsafe {
                            std::str::from_utf8_unchecked(&self.pending[..valid])
                        });
                        self.pending.drain(..valid);
                    }
                    match error.error_len() {
                        Some(length) => {
                            output.push('\u{fffd}');
                            self.pending.drain(..length);
                        }
                        None => break,
                    }
                }
            }
        }
        output
    }

    fn finish(&mut self) -> String {
        let output = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        output
    }
}

struct Capture {
    head: String,
    head_chars: usize,
    tail: VecDeque<char>,
    total: usize,
    head_limit: usize,
    tail_limit: usize,
    spill_path: Option<PathBuf>,
    spill_threshold: usize,
    spill_file: Option<fs::File>,
    complete: String,
    spill_failed: bool,
}
impl Capture {
    fn new(head_limit: usize, tail_limit: usize) -> Self {
        Self {
            head: String::new(),
            head_chars: 0,
            tail: VecDeque::new(),
            total: 0,
            head_limit,
            tail_limit,
            spill_path: None,
            spill_threshold: usize::MAX,
            spill_file: None,
            complete: String::new(),
            spill_failed: false,
        }
    }
    fn with_spill(mut self, path: PathBuf, threshold: usize) -> Self {
        self.spill_path = Some(path);
        self.spill_threshold = threshold.max(1);
        self
    }
    fn append(&mut self, text: &str) {
        if let Some(path) = self.spill_path.as_ref()
            && !self.spill_failed
        {
            if let Some(file) = self.spill_file.as_mut() {
                if file.write_all(text.as_bytes()).is_err() {
                    self.spill_failed = true;
                }
            } else {
                self.complete.push_str(text);
                if self.total + text.chars().count() > self.spill_threshold {
                    let opened = path
                        .parent()
                        .map(fs::create_dir_all)
                        .transpose()
                        .and_then(|_| fs::File::create(path));
                    match opened {
                        Ok(mut file) => {
                            if file.write_all(self.complete.as_bytes()).is_ok() {
                                self.complete.clear();
                                self.spill_file = Some(file);
                            } else {
                                self.spill_failed = true;
                            }
                        }
                        Err(_) => self.spill_failed = true,
                    }
                }
            }
        }
        for ch in text.chars() {
            self.total += 1;
            if self.head_chars < self.head_limit {
                self.head.push(ch);
                self.head_chars += 1
            }
            if self.tail_limit > 0 {
                self.tail.push_back(ch);
                if self.tail.len() > self.tail_limit {
                    self.tail.pop_front();
                }
            }
        }
    }
    fn render(&self, max: usize) -> (String, bool, usize) {
        let tail = self.tail.iter().collect::<String>();
        bounded_edges(&self.head, &tail, self.total, max)
    }
    fn tail(&self, max: usize) -> String {
        self.tail
            .iter()
            .rev()
            .take(max)
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }
    fn since(&self, cursor: Option<usize>, max: usize) -> (String, usize, usize, bool) {
        let tail_start = self.total.saturating_sub(self.tail.len());
        let requested = cursor.unwrap_or(0);
        let dropped = tail_start.saturating_sub(requested);
        let start = requested.max(tail_start).min(self.total);
        let available = self.total.saturating_sub(start);
        let take = available.min(max);
        let output = self
            .tail
            .iter()
            .skip(start.saturating_sub(tail_start))
            .take(take)
            .collect::<String>();
        let next = start + take;
        (
            compress_repeated_lines(&output),
            next,
            dropped,
            next < self.total,
        )
    }
    fn artifact_path(&mut self, force: bool) -> Option<String> {
        if self.spill_failed {
            return None;
        }
        if force && self.spill_file.is_none() && !self.complete.is_empty() {
            let path = self.spill_path.as_ref()?;
            if path.parent().map(fs::create_dir_all).transpose().is_err() {
                self.spill_failed = true;
                return None;
            }
            match fs::File::create(path)
                .and_then(|mut file| file.write_all(self.complete.as_bytes()).map(|_| file))
            {
                Ok(file) => {
                    self.complete.clear();
                    self.spill_file = Some(file);
                }
                Err(_) => {
                    self.spill_failed = true;
                    return None;
                }
            }
        }
        if let Some(file) = self.spill_file.as_mut() {
            let _ = file.flush();
            return self
                .spill_path
                .as_ref()
                .map(|path| path.display().to_string());
        }
        None
    }
}

fn compress_repeated_lines(value: &str) -> String {
    fn append_run(output: &mut String, line: &str, count: usize) {
        if count <= 1 {
            output.push_str(line);
            return;
        }
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        output.push_str(body);
        let _ = write!(output, " [webjk: ×{count}]");
        output.push_str(ending);
    }
    let mut output = String::with_capacity(value.len());
    let mut previous: Option<&str> = None;
    let mut count = 0usize;
    for line in value.split_inclusive('\n') {
        if previous == Some(line) {
            count += 1;
        } else {
            if let Some(previous) = previous {
                append_run(&mut output, previous, count);
            }
            previous = Some(line);
            count = 1;
        }
    }
    if let Some(previous) = previous {
        append_run(&mut output, previous, count);
    }
    output
}

#[cfg(windows)]
struct ProcessJobObject {
    handle: OwnedHandle,
}

#[cfg(windows)]
impl ProcessJobObject {
    fn attach(pid: u32) -> Result<Self> {
        use windows_sys::Win32::System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE},
        };
        if pid == 0 {
            bail!("cannot attach a zero process id to a Job Object")
        }
        let raw_job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw_job.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw_job as _) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle() as _,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let raw_process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
        if raw_process.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let process = unsafe { OwnedHandle::from_raw_handle(raw_process as _) };
        let assigned = unsafe {
            AssignProcessToJobObject(handle.as_raw_handle() as _, process.as_raw_handle() as _)
        };
        if assigned == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self { handle })
    }

    fn terminate(&self) -> bool {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        unsafe { TerminateJobObject(self.handle.as_raw_handle() as _, 1) != 0 }
    }
}

#[cfg(not(windows))]
struct ProcessJobObject;

#[cfg(not(windows))]
impl ProcessJobObject {
    fn attach(_pid: u32) -> Result<Self> {
        Ok(Self)
    }
    fn terminate(&self) -> bool {
        false
    }
}

pub struct ProcessJob {
    pub id: String,
    pub pid: u32,
    pub command: String,
    pub cwd: String,
    pub started_at: u64,
    pub child: tokio::sync::Mutex<Child>,
    output: Arc<Mutex<Capture>>,
    ended_at: Mutex<Option<u64>>,
    stopped: Mutex<bool>,
    job_object: Option<ProcessJobObject>,
}
pub struct Processes {
    jobs: Mutex<HashMap<String, Arc<ProcessJob>>>,
    output_dir: PathBuf,
}
impl Processes {
    pub fn new(output_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&output_dir);
        let result = Self {
            jobs: Mutex::new(HashMap::new()),
            output_dir,
        };
        result.cleanup_output_files();
        result
    }
    fn artifact(&self, id: &str, stream: &str) -> PathBuf {
        self.output_dir.join(format!("{id}-{stream}.log"))
    }
    fn cleanup_output_files(&self) {
        let Ok(entries) = fs::read_dir(&self.output_dir) else {
            return;
        };
        let mut files = entries
            .flatten()
            .filter_map(|entry| {
                let metadata = entry.metadata().ok()?;
                metadata.is_file().then(|| {
                    (
                        entry.path(),
                        metadata.modified().unwrap_or(std::time::UNIX_EPOCH),
                    )
                })
            })
            .collect::<Vec<_>>();
        files.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
        let cutoff = std::time::SystemTime::now()
            .checked_sub(Duration::from_secs(7 * 86_400))
            .unwrap_or(std::time::UNIX_EPOCH);
        for (index, (path, modified)) in files.into_iter().enumerate() {
            if index >= 128 || modified < cutoff {
                let _ = fs::remove_file(path);
            }
        }
    }
    pub async fn run(&self, command: &str, cwd: &Path, timeout: u64, max: usize) -> Result<Value> {
        if !cwd.is_dir() {
            bail!("{} is not a directory", cwd.display())
        }
        let output_limit = max.clamp(1000, MAX_TOOL_OUTPUT);
        let started = Instant::now();
        let mut child = powershell(command, cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let pid = child.id().unwrap_or(0);
        let job_object = ProcessJobObject::attach(pid).ok();
        let process_isolation = if job_object.is_some() {
            "job_object"
        } else {
            "process_tree_fallback"
        };
        let run_id = Uuid::new_v4().simple().to_string();
        let stdout = Arc::new(Mutex::new(
            Capture::new(output_limit, output_limit)
                .with_spill(self.artifact(&run_id, "stdout"), output_limit),
        ));
        let stderr = Arc::new(Mutex::new(
            Capture::new(output_limit, output_limit)
                .with_spill(self.artifact(&run_id, "stderr"), output_limit),
        ));
        let stdout_task = spawn_capture(child.stdout.take(), stdout.clone(), "");
        let stderr_task = spawn_capture(child.stderr.take(), stderr.clone(), "");
        let wait =
            tokio::time::timeout(Duration::from_secs(timeout.clamp(1, 3600)), child.wait()).await;
        let (timed_out, return_code) = match wait {
            Ok(status) => (false, status?.code()),
            Err(_) => {
                terminate_managed_tree(pid, job_object.as_ref()).await;
                let _ = child.wait().await;
                (true, None)
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), stdout_task).await;
        let _ = tokio::time::timeout(Duration::from_secs(5), stderr_task).await;
        let mut out = stdout.lock();
        let mut err = stderr.lock();
        let stdout_chars = out.total;
        let stderr_chars = err.total;
        let mut stdout_budget = stdout_chars.min(if stderr_chars > 0 {
            output_limit / 2
        } else {
            output_limit
        });
        let mut stderr_budget = stderr_chars.min(output_limit - stdout_budget);
        let mut remaining = output_limit - stdout_budget - stderr_budget;
        let extra = remaining.min(stdout_chars - stdout_budget);
        stdout_budget += extra;
        remaining -= extra;
        stderr_budget += remaining.min(stderr_chars - stderr_budget);
        let (raw_stdout, stdout_truncated, stdout_omitted) = out.render(stdout_budget);
        let (raw_stderr, stderr_truncated, stderr_omitted) = err.render(stderr_budget);
        let raw_returned_chars = raw_stdout.chars().count() + raw_stderr.chars().count();
        let returned_stdout = compress_repeated_lines(&raw_stdout);
        let returned_stderr = compress_repeated_lines(&raw_stderr);
        let output_compressed =
            returned_stdout.chars().count() + returned_stderr.chars().count() < raw_returned_chars;
        let stdout_artifact_path = out.artifact_path(stdout_truncated);
        let stderr_artifact_path = err.artifact_path(stderr_truncated);
        Ok(
            json!({"cwd":cwd.display().to_string(),"command":command,"return_code":return_code,"timed_out":timed_out,"duration_ms":started.elapsed().as_millis(),"process_isolation":process_isolation,"stdout":returned_stdout,"stderr":returned_stderr,"stdout_chars":stdout_chars,"stderr_chars":stderr_chars,"returned_output_chars":returned_stdout.chars().count()+returned_stderr.chars().count(),"stdout_truncated":stdout_truncated,"stderr_truncated":stderr_truncated,"stdout_omitted_chars":stdout_omitted,"stderr_omitted_chars":stderr_omitted,"output_truncated":stdout_truncated||stderr_truncated,"output_compressed":output_compressed,"stdout_artifact_path":stdout_artifact_path,"stderr_artifact_path":stderr_artifact_path}),
        )
    }
    pub fn start(&self, command: &str, cwd: &Path) -> Result<Value> {
        if !cwd.is_dir() {
            bail!("{} is not a directory", cwd.display())
        }
        self.cleanup_stale();
        let mut child = powershell(command, cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let pid = child.id().unwrap_or(0);
        let job_object = ProcessJobObject::attach(pid).ok();
        let id = Uuid::new_v4().simple().to_string();
        let output = Arc::new(Mutex::new(
            Capture::new(0, PROCESS_TAIL_LIMIT)
                .with_spill(self.artifact(&id, "combined"), PROCESS_TAIL_LIMIT),
        ));
        spawn_capture(child.stdout.take(), output.clone(), "");
        spawn_capture(child.stderr.take(), output.clone(), "[stderr] ");
        let job = Arc::new(ProcessJob {
            id: id.clone(),
            pid,
            command: command.into(),
            cwd: cwd.display().to_string(),
            started_at: now(),
            child: tokio::sync::Mutex::new(child),
            output,
            ended_at: Mutex::new(None),
            stopped: Mutex::new(false),
            job_object,
        });
        self.jobs.lock().insert(id.clone(), job.clone());
        Ok(job_row(&job, None))
    }
    pub async fn status(&self, id: &str, tail: usize, cursor: Option<usize>) -> Result<Value> {
        let job = self
            .jobs
            .lock()
            .get(id)
            .cloned()
            .context("unknown process_id")?;
        let mut child = job.child.lock().await;
        let code = child.try_wait()?.and_then(|s| s.code());
        if code.is_some() && job.ended_at.lock().is_none() {
            *job.ended_at.lock() = Some(now())
        }
        let mut row = job_row(&job, code);
        let mut output = job.output.lock();
        let (text, next_cursor, dropped, truncated) =
            output.since(cursor, tail.clamp(1000, MAX_TOOL_OUTPUT));
        let artifact_path = output.artifact_path(false);
        let object = row.as_object_mut().unwrap();
        object.insert("output".into(), json!(text));
        object.insert("output_cursor".into(), json!(cursor));
        object.insert("next_output_cursor".into(), json!(next_cursor));
        object.insert("output_dropped_chars".into(), json!(dropped));
        object.insert("output_truncated".into(), json!(truncated || dropped > 0));
        object.insert("output_artifact_path".into(), json!(artifact_path));
        Ok(row)
    }
    pub async fn list(&self) -> Value {
        let jobs: Vec<_> = self.jobs.lock().values().cloned().collect();
        let mut rows = Vec::new();
        for j in jobs {
            if let Ok(v) = self.status(&j.id, 2000, None).await {
                rows.push(v)
            }
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row["started_at"].as_u64().unwrap_or(0)));
        self.cleanup_stale();
        json!({"processes":rows})
    }
    pub async fn stop(&self, id: &str) -> Result<Value> {
        let job = self
            .jobs
            .lock()
            .get(id)
            .cloned()
            .context("unknown process_id")?;
        let mut child = job.child.lock().await;
        if child.try_wait()?.is_none() {
            terminate_managed_tree(job.pid, job.job_object.as_ref()).await;
            let _ = child.wait().await;
            *job.stopped.lock() = true;
            *job.ended_at.lock() = Some(now())
        } else if job.ended_at.lock().is_none() {
            *job.ended_at.lock() = Some(now())
        }
        Ok(job_row(&job, child.try_wait()?.and_then(|s| s.code())))
    }
    pub fn count(&self) -> usize {
        self.jobs
            .lock()
            .values()
            .filter(|j| {
                j.child
                    .try_lock()
                    .is_ok_and(|mut c| c.try_wait().ok().flatten().is_none())
            })
            .count()
    }
    pub async fn shutdown(&self) {
        let jobs: Vec<_> = self.jobs.lock().values().cloned().collect();
        for job in jobs {
            let mut child = job.child.lock().await;
            if child.try_wait().ok().flatten().is_none() {
                terminate_managed_tree(job.pid, job.job_object.as_ref()).await;
                let _ = child.wait().await;
            }
        }
    }
    fn cleanup_stale(&self) {
        let cutoff = now().saturating_sub(3600);
        self.jobs
            .lock()
            .retain(|_, job| job.ended_at.lock().is_none_or(|ended| ended >= cutoff));
    }
}
fn job_row(job: &ProcessJob, code: Option<i32>) -> Value {
    let stopped = *job.stopped.lock();
    json!({"process_id":job.id,"command":job.command,"cwd":job.cwd,"pid":job.pid,"process_isolation":if job.job_object.is_some(){"job_object"}else{"process_tree_fallback"},"status":if stopped{"stopped"}else if code.is_none(){"running"}else if code==Some(0){"completed"}else{"failed"},"return_code":code,"started_at":job.started_at,"ended_at":*job.ended_at.lock()})
}
fn spawn_capture<R>(
    stream: Option<R>,
    capture: Arc<Mutex<Capture>>,
    prefix: &'static str,
) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        if let Some(mut stream) = stream {
            let mut buf = vec![0u8; 65_536].into_boxed_slice();
            let mut decoder = Utf8StreamDecoder::default();
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) => {
                        let text = decoder.finish();
                        if !text.is_empty() {
                            if !prefix.is_empty() {
                                capture.lock().append(prefix)
                            }
                            capture.lock().append(&text)
                        }
                        break;
                    }
                    Err(_) => break,
                    Ok(n) => {
                        let text = decoder.push(&buf[..n]);
                        if !text.is_empty() {
                            if !prefix.is_empty() {
                                capture.lock().append(prefix)
                            }
                            capture.lock().append(&text)
                        }
                    }
                }
            }
        }
    })
}
async fn terminate_managed_tree(pid: u32, job_object: Option<&ProcessJobObject>) {
    if job_object.is_some_and(ProcessJobObject::terminate) {
        return;
    }
    terminate_tree(pid).await;
}

async fn terminate_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill.exe")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags_no_window()
            .output()
            .await;
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .output()
            .await;
    }
}
fn powershell(command: &str, cwd: &Path) -> Command {
    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        command,
    ])
    .current_dir(cwd)
    .kill_on_drop(true)
    .creation_flags_no_window();
    sanitize_env(&mut cmd);
    cmd
}
fn sanitize_env(cmd: &mut Command) {
    for (k, _) in env::vars() {
        if blocked_env_name(&k) {
            cmd.env_remove(k);
        }
    }
}
fn blocked_env_name(name: &str) -> bool {
    static SENSITIVE: OnceLock<regex::Regex> = OnceLock::new();
    let upper = name.to_ascii_uppercase();
    let injection = [
        "BASH_ENV",
        "ENV",
        "GIT_ASKPASS",
        "NODE_OPTIONS",
        "PROMPT_COMMAND",
        "PYTHONHOME",
        "PYTHONINSPECT",
        "PYTHONPATH",
        "PYTHONSTARTUP",
        "RUBYOPT",
        "SSH_ASKPASS",
    ];
    let prefixes = [
        "MCP_",
        "OPENAI_",
        "ANTHROPIC_",
        "GEMINI_",
        "GOOGLE_",
        "GITHUB_",
        "GH_",
        "AWS_",
        "AZURE_",
        "CLOUDFLARE_",
        "TELEGRAM_",
        "TAILSCALE_",
    ];
    injection.contains(&upper.as_str())||SENSITIVE.get_or_init(||regex::Regex::new(r"(^|_)(TOKEN|SECRET|PASSWORD|PASSWD|API_?KEY|AUTH|COOKIE|CREDENTIAL|PRIVATE_?KEY|ACCESS_?KEY|CLIENT_?SECRET)($|_)").unwrap()).is_match(&upper)||prefixes.iter().any(|p|upper.starts_with(p))
}
pub fn environment_self_check() -> bool {
    !blocked_env_name("WEBJK_SAFE_VALUE")
        && blocked_env_name("OPENAI_API_KEY")
        && blocked_env_name("NODE_OPTIONS")
}

#[cfg(test)]
mod tests {
    use super::*;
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
            paths.resolve(Some(&reference)),
            root.join("note.txt").canonicalize()?
        );
        let written = paths.write_text(&reference, "after", false, None)?;
        let undo_id = written["undo_id"].as_str().unwrap().to_string();
        assert_eq!(fs::read_to_string(root.join("note.txt"))?, "after");
        paths.undo_edit(Some(&undo_id), None)?;
        assert_eq!(fs::read_to_string(root.join("note.txt"))?, "before");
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
        assert_eq!(restored.resolve(Some(&reference)), file.canonicalize()?);
        restored.undo_edit(Some(&undo_id), None)?;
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
        assert!(paths.undo_edit(Some(undo_id), None).is_err());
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
