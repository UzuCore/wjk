use crate::{
    instructions,
    state::now,
    storage::{atomic_write_checked, check_file_state, delete_checked, file_state, sha256},
    tools::{MAX_READ_CHARS, MAX_TEXT_BYTES, Paths},
};
use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const SCHEMA_VERSION: u32 = 1;
const JOURNAL_VERSION: u32 = 2;
const DEFAULT_BATCH_LINES: usize = 250;
const MAX_BATCH_LINES: usize = 1_000;
const DEFAULT_BATCH_CHARS: usize = 40_000;
const MAX_BATCH_CHARS: usize = 80_000;
const MAX_LEDGER_BYTES: usize = 1024 * 1024;
const MAX_NOTE_CHARS: usize = 2_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WorkflowKind {
    Translation,
    Review,
}

impl WorkflowKind {
    fn name(self) -> &'static str {
        match self {
            Self::Translation => "translation",
            Self::Review => "translation_review",
        }
    }

    fn ledger_suffix(self) -> &'static str {
        match self {
            Self::Translation => "webjk-translation.json",
            Self::Review => "webjk-translation-review.json",
        }
    }
}

#[derive(Clone, Debug)]
struct TextLine {
    content: String,
    ending: String,
}

#[derive(Clone, Debug, Default)]
struct TextDocument {
    lines: Vec<TextLine>,
}

impl TextDocument {
    fn parse(payload: &[u8], path: &Path) -> Result<Self> {
        if payload.len() > MAX_TEXT_BYTES {
            bail!("{} is larger than {MAX_TEXT_BYTES} bytes", path.display())
        }
        if payload.iter().take(8192).any(|byte| *byte == 0) {
            bail!("{} is a binary file", path.display())
        }
        let payload = payload.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(payload);
        let text = std::str::from_utf8(payload)
            .with_context(|| format!("{} is not valid UTF-8", path.display()))?;
        let mut lines = Vec::new();
        for raw in text.split_inclusive('\n') {
            if let Some(content) = raw.strip_suffix("\r\n") {
                lines.push(TextLine {
                    content: content.to_string(),
                    ending: "\r\n".into(),
                });
            } else if let Some(content) = raw.strip_suffix('\n') {
                lines.push(TextLine {
                    content: content.to_string(),
                    ending: "\n".into(),
                });
            } else {
                lines.push(TextLine {
                    content: raw.to_string(),
                    ending: String::new(),
                });
            }
        }
        Ok(Self { lines })
    }

    fn render(&self) -> Vec<u8> {
        let capacity: usize = self
            .lines
            .iter()
            .map(|line| line.content.len() + line.ending.len())
            .sum();
        let mut output = String::with_capacity(capacity);
        for line in &self.lines {
            output.push_str(&line.content);
            output.push_str(&line.ending);
        }
        output.into_bytes()
    }

    fn default_ending(&self) -> &str {
        self.lines
            .iter()
            .find_map(|line| (!line.ending.is_empty()).then_some(line.ending.as_str()))
            .unwrap_or("\n")
    }

    fn set_line(&mut self, line_number: usize, text: String, source: &TextDocument) {
        let default_ending = source.default_ending().to_string();
        while self.lines.len() < line_number {
            if let Some(last) = self.lines.last_mut()
                && last.ending.is_empty()
            {
                last.ending = default_ending.clone();
            }
            let index = self.lines.len();
            let ending = source
                .lines
                .get(index)
                .map(|line| line.ending.clone())
                .unwrap_or_else(|| default_ending.clone());
            self.lines.push(TextLine {
                content: String::new(),
                ending,
            });
        }
        self.lines[line_number - 1].content = text;
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct PendingBatch {
    batch_id: String,
    start_line: usize,
    end_line: usize,
    target_sha256: String,
    target_existed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct CommitRecord {
    start_line: usize,
    end_line: usize,
    verdict: String,
    changed_lines: usize,
    note: String,
    committed_at: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct WorkflowLedger {
    schema_version: u32,
    workflow: String,
    source_path: String,
    target_path: String,
    source_sha256: String,
    total_lines: usize,
    completed_through: usize,
    next_line: usize,
    batches_completed: u64,
    changed_lines: u64,
    updated_at: u64,
    pending: Option<PendingBatch>,
    last_commit: Option<CommitRecord>,
}

#[derive(Serialize, Deserialize)]
struct TransactionJournal {
    schema_version: u32,
    target_path: String,
    ledger_path: String,
    target_existed: bool,
    ledger_existed: bool,
    target_backup: String,
    ledger_backup: String,
    new_target_sha256: String,
    new_ledger_sha256: String,
    #[serde(default)]
    old_target_sha256: Option<String>,
    #[serde(default)]
    old_ledger_sha256: Option<String>,
}

struct FileCommit<'a> {
    path: &'a Path,
    old: &'a [u8],
    existed: bool,
    new: &'a [u8],
}

fn workflow_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn read_payload(path: &Path, missing_ok: bool) -> Result<(Vec<u8>, bool)> {
    match file_state(path, MAX_TEXT_BYTES).with_context(|| path.display().to_string())? {
        Some(payload) => Ok((payload, true)),
        None if missing_ok => Ok((Vec::new(), false)),
        None => bail!("file not found: {}", path.display()),
    }
}

fn read_document(path: &Path, missing_ok: bool) -> Result<(TextDocument, Vec<u8>, bool)> {
    let (payload, existed) = read_payload(path, missing_ok)?;
    let document = TextDocument::parse(&payload, path)?;
    Ok((document, payload, existed))
}

fn ledger_path(
    paths: &Paths,
    target: &Path,
    value: Option<&str>,
    kind: WorkflowKind,
) -> Result<PathBuf> {
    value.map_or_else(
        || {
            Ok(PathBuf::from(format!(
                "{}.{}",
                target.display(),
                kind.ledger_suffix()
            )))
        },
        |path| paths.resolve(Some(path)),
    )
}

fn journal_path(ledger: &Path) -> PathBuf {
    PathBuf::from(format!("{}.txn", ledger.display()))
}

fn backup_path(ledger: &Path, role: &str, id: &str) -> PathBuf {
    PathBuf::from(format!("{}.{}.{}.bak", ledger.display(), role, id))
}

// Recovery is a mutation, even if the caller only asks for status. Every
// derived artifact must obey the same policy as the two destination files.
fn authorize_artifact(paths: &Paths, path: &Path) -> Result<()> {
    paths.require_read(path)?;
    paths.require_write(path)
}

fn backup_id(candidate: &Path, ledger: &Path, role: &str) -> Option<String> {
    let candidate_parent = candidate.parent()?;
    let ledger_parent = ledger.parent()?;
    if !same_path(candidate_parent, ledger_parent) {
        return None;
    }
    let prefix = format!("{}.{role}.", ledger.file_name()?.to_string_lossy());
    let name = candidate.file_name()?.to_str()?;
    let id = name.strip_prefix(&prefix)?.strip_suffix(".bak")?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(id.to_owned())
}

fn digest_is(value: &str, bytes: &[u8]) -> bool {
    value.len() == 64 && value == sha256(bytes)
}

fn cleanup_transaction(
    paths: &Paths,
    journal: &Path,
    journal_bytes: &[u8],
    target_backup: &Path,
    target_bytes: &[u8],
    ledger_backup: &Path,
    ledger_bytes: &[u8],
) -> Result<()> {
    for path in [journal, target_backup, ledger_backup] {
        authorize_artifact(paths, path)?;
    }
    check_file_state(journal, Some(journal_bytes))?;
    check_file_state(target_backup, Some(target_bytes))?;
    check_file_state(ledger_backup, Some(ledger_bytes))?;
    // Journal first. If it cannot be removed, retain both backups.
    delete_checked(journal, journal_bytes)?;
    // The transaction is already resolved; failed cleanup must not turn a
    // committed effect into a retryable failure or remove changed backups.
    let _ = delete_checked(target_backup, target_bytes);
    let _ = delete_checked(ledger_backup, ledger_bytes);
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageState {
    Before,
    After,
}

fn image_state(
    path: &Path,
    current: Option<&[u8]>,
    old: Option<&[u8]>,
    new_hash: &str,
) -> Result<ImageState> {
    if current == old {
        return Ok(ImageState::Before);
    }
    if current.is_some_and(|bytes| digest_is(new_hash, bytes)) {
        return Ok(ImageState::After);
    }
    Err(crate::tool_error::user(
        crate::tool_error::ToolErrorKind::InvalidInput,
        format!(
            "translation recovery conflict: {} differs from both transaction images; journal and backups preserved",
            path.display()
        ),
    ))
}

fn recover_transaction(paths: &Paths, target: &Path, ledger: &Path) -> Result<bool> {
    let journal = journal_path(ledger);
    paths.require_read(&journal)?;
    let Some(payload) = file_state(&journal, MAX_LEDGER_BYTES)? else {
        return Ok(false);
    };
    for path in [target, ledger, &journal] {
        authorize_artifact(paths, path)?;
    }
    let transaction: TransactionJournal = serde_json::from_slice(&payload)
        .context("translation workflow transaction journal is invalid")?;
    if !matches!(transaction.schema_version, SCHEMA_VERSION | JOURNAL_VERSION)
        || !same_path(Path::new(&transaction.target_path), target)
        || !same_path(Path::new(&transaction.ledger_path), ledger)
    {
        bail!("translation workflow transaction journal does not match the requested files")
    }
    let target_backup = PathBuf::from(&transaction.target_backup);
    let ledger_backup = PathBuf::from(&transaction.ledger_backup);
    let id = backup_id(&target_backup, ledger, "target");
    if id.is_none() || id != backup_id(&ledger_backup, ledger, "ledger") {
        bail!("translation workflow transaction backup paths are invalid")
    }
    for path in [&target_backup, &ledger_backup] {
        authorize_artifact(paths, path)?;
    }
    let old_target =
        file_state(&target_backup, MAX_TEXT_BYTES)?.context("target recovery backup missing")?;
    let old_ledger =
        file_state(&ledger_backup, MAX_LEDGER_BYTES)?.context("ledger recovery backup missing")?;
    let current_target = file_state(target, MAX_TEXT_BYTES)?;
    let current_ledger = file_state(ledger, MAX_LEDGER_BYTES)?;
    let committed = current_target
        .as_ref()
        .is_some_and(|bytes| digest_is(&transaction.new_target_sha256, bytes))
        && current_ledger
            .as_ref()
            .is_some_and(|bytes| digest_is(&transaction.new_ledger_sha256, bytes));
    // Version 1 lacked backup hashes. Only the fully committed pair can be
    // verified from that journal; leave incomplete legacy data for inspection.
    if transaction.schema_version == SCHEMA_VERSION {
        if !committed {
            bail!(
                "legacy translation journal lacks verified backup hashes; manual recovery required; all files preserved"
            );
        }
    } else {
        if !transaction
            .old_target_sha256
            .as_ref()
            .is_some_and(|hash| digest_is(hash, &old_target))
            || !transaction
                .old_ledger_sha256
                .as_ref()
                .is_some_and(|hash| digest_is(hash, &old_ledger))
            || (!transaction.target_existed && !old_target.is_empty())
            || (!transaction.ledger_existed && !old_ledger.is_empty())
        {
            bail!("translation recovery backup hash mismatch; all files preserved")
        }
        if !committed {
            let target_before = transaction.target_existed.then_some(old_target.as_slice());
            let ledger_before = transaction.ledger_existed.then_some(old_ledger.as_slice());
            let t = image_state(
                target,
                current_target.as_deref(),
                target_before,
                &transaction.new_target_sha256,
            )?;
            let l = image_state(
                ledger,
                current_ledger.as_deref(),
                ledger_before,
                &transaction.new_ledger_sha256,
            )?;
            // Preflight BOTH images before changing either. Each restore is
            // conditional again; a partial restore can be safely retried.
            check_file_state(&journal, Some(&payload))?;
            check_file_state(target, current_target.as_deref())?;
            check_file_state(ledger, current_ledger.as_deref())?;
            if t == ImageState::After {
                authorize_artifact(paths, target)?;
                crate::patch::restore_if_unchanged(
                    target,
                    target_before,
                    current_target.as_deref(),
                )?;
            }
            if l == ImageState::After {
                authorize_artifact(paths, ledger)?;
                crate::patch::restore_if_unchanged(
                    ledger,
                    ledger_before,
                    current_ledger.as_deref(),
                )?;
            }
            check_file_state(target, target_before)?;
            check_file_state(ledger, ledger_before)?;
        }
    }
    cleanup_transaction(
        paths,
        &journal,
        &payload,
        &target_backup,
        &old_target,
        &ledger_backup,
        &old_ledger,
    )?;
    Ok(true)
}

fn transactional_write(
    paths: &Paths,
    target: FileCommit<'_>,
    ledger: FileCommit<'_>,
) -> Result<()> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let journal = journal_path(ledger.path);
    let target_backup = backup_path(ledger.path, "target", &id);
    let ledger_backup = backup_path(ledger.path, "ledger", &id);
    for path in [
        target.path,
        ledger.path,
        &journal,
        &target_backup,
        &ledger_backup,
    ] {
        authorize_artifact(paths, path)?;
    }
    let target_before = target.existed.then_some(target.old);
    let ledger_before = ledger.existed.then_some(ledger.old);
    check_file_state(target.path, target_before)?;
    check_file_state(ledger.path, ledger_before)?;
    check_file_state(&journal, None)?;
    let transaction = TransactionJournal {
        schema_version: JOURNAL_VERSION,
        target_path: target.path.display().to_string(),
        ledger_path: ledger.path.display().to_string(),
        target_existed: target.existed,
        ledger_existed: ledger.existed,
        target_backup: target_backup.display().to_string(),
        ledger_backup: ledger_backup.display().to_string(),
        new_target_sha256: sha256(target.new),
        new_ledger_sha256: sha256(ledger.new),
        old_target_sha256: Some(sha256(target.old)),
        old_ledger_sha256: Some(sha256(ledger.old)),
    };
    let journal_payload = serde_json::to_vec_pretty(&transaction)?;
    atomic_write_checked(&target_backup, target.old, None)?;
    if let Err(error) = atomic_write_checked(&ledger_backup, ledger.old, None) {
        let _ = delete_checked(&target_backup, target.old);
        return Err(error);
    }
    if let Err(error) = atomic_write_checked(&journal, &journal_payload, None) {
        // Never remove a journal that another process created. Our own unique
        // backups remain available if the filesystem outcome is uncertain.
        return Err(error)
            .context("could not publish translation journal; recovery backups preserved");
    }
    let result = (|| {
        authorize_artifact(paths, target.path)?;
        atomic_write_checked(target.path, target.new, target_before)?;
        authorize_artifact(paths, ledger.path)?;
        atomic_write_checked(ledger.path, ledger.new, ledger_before)
    })();
    if let Err(error) = result {
        return match recover_transaction(paths, target.path, ledger.path) {
            Ok(_) => Err(error),
            Err(rollback_error) => bail!(
                "translation workflow commit failed ({error}); rollback failed ({rollback_error})"
            ),
        };
    }
    // Successful pair commit remains successful even if journal cleanup fails.
    // A later authorized operation can recognize and clean the committed pair.
    if let Err(error) = cleanup_transaction(
        paths,
        &journal,
        &journal_payload,
        &target_backup,
        target.old,
        &ledger_backup,
        ledger.old,
    ) {
        eprintln!("warning: translation commit completed; journal cleanup deferred: {error}");
    }
    Ok(())
}

fn same_path(left: &Path, right: &Path) -> bool {
    let left = left.to_string_lossy();
    let right = right.to_string_lossy();
    if cfg!(windows) {
        left.eq_ignore_ascii_case(&right)
    } else {
        left == right
    }
}

fn load_ledger(path: &Path) -> Result<(WorkflowLedger, Vec<u8>)> {
    let payload =
        file_state(path, MAX_LEDGER_BYTES)?.context("translation workflow ledger missing")?;
    let ledger: WorkflowLedger =
        serde_json::from_slice(&payload).context("translation workflow ledger is invalid")?;
    if ledger.schema_version != SCHEMA_VERSION {
        bail!("translation workflow ledger schema is not supported")
    }
    Ok((ledger, payload))
}

fn serialize_ledger(ledger: &WorkflowLedger) -> Result<Vec<u8>> {
    let mut payload = serde_json::to_vec_pretty(ledger)?;
    payload.push(b'\n');
    if payload.len() > MAX_LEDGER_BYTES {
        bail!("translation workflow ledger exceeds {MAX_LEDGER_BYTES} bytes")
    }
    Ok(payload)
}

fn validate_ledger(
    ledger: &WorkflowLedger,
    kind: WorkflowKind,
    source: &Path,
    target: &Path,
    source_sha256: &str,
    total_lines: usize,
) -> Result<()> {
    if ledger.workflow != kind.name() {
        bail!("ledger belongs to a different translation workflow")
    }
    if !same_path(Path::new(&ledger.source_path), source)
        || !same_path(Path::new(&ledger.target_path), target)
    {
        bail!("ledger source_path or target_path does not match")
    }
    if ledger.source_sha256 != source_sha256 || ledger.total_lines != total_lines {
        bail!("source file changed after the translation workflow started")
    }
    Ok(())
}

fn batch_limits(args: &Value) -> (usize, usize) {
    let lines = args
        .get("batch_lines")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_BATCH_LINES as u64)
        .clamp(1, MAX_BATCH_LINES as u64) as usize;
    let chars = args
        .get("max_chars")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_BATCH_CHARS as u64)
        .clamp(2_000, MAX_BATCH_CHARS as u64) as usize;
    (lines, chars)
}

fn make_pending(
    ledger: &WorkflowLedger,
    source: &TextDocument,
    target: &TextDocument,
    target_payload: &[u8],
    target_existed: bool,
    batch_lines: usize,
    max_chars: usize,
) -> Option<PendingBatch> {
    if ledger.next_line == 0 || ledger.next_line > ledger.total_lines {
        return None;
    }
    let start = ledger.next_line;
    let mut end = start;
    let mut used = 0usize;
    for line_number in start..=ledger.total_lines {
        if line_number - start >= batch_lines {
            break;
        }
        let source_chars = source
            .lines
            .get(line_number - 1)
            .map(|line| line.content.chars().count())
            .unwrap_or(0);
        let target_chars = target
            .lines
            .get(line_number - 1)
            .map(|line| line.content.chars().count())
            .unwrap_or(0);
        let next = source_chars + target_chars + 24;
        if line_number > start && used + next > max_chars {
            break;
        }
        used += next;
        end = line_number;
    }
    let target_sha256 = sha256(target_payload);
    let raw = format!(
        "{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
        ledger.workflow,
        ledger.source_path,
        ledger.target_path,
        ledger.source_sha256,
        target_sha256,
        target_existed,
        start,
        end,
        ledger.batches_completed
    );
    Some(PendingBatch {
        batch_id: sha256(raw.as_bytes()),
        start_line: start,
        end_line: end,
        target_sha256,
        target_existed,
    })
}

fn pending_result(
    ledger: &WorkflowLedger,
    source: &TextDocument,
    target: &TextDocument,
    ledger_path: &Path,
) -> Value {
    let Some(pending) = &ledger.pending else {
        return json!({
            "workflow": ledger.workflow,
            "ledger_path": ledger_path.display().to_string(),
            "completed_through": ledger.completed_through,
            "next_line": ledger.next_line,
            "total_lines": ledger.total_lines,
            "batches_completed": ledger.batches_completed,
            "changed_lines": ledger.changed_lines,
            "done": true,
            "pending": Value::Null,
        });
    };
    let rows = (pending.start_line..=pending.end_line)
        .map(|line_number| {
            json!([
                line_number,
                source
                    .lines
                    .get(line_number - 1)
                    .map(|line| line.content.as_str()),
                target
                    .lines
                    .get(line_number - 1)
                    .map(|line| line.content.as_str()),
            ])
        })
        .collect::<Vec<_>>();
    json!({
        "workflow": ledger.workflow,
        "ledger_path": ledger_path.display().to_string(),
        "completed_through": ledger.completed_through,
        "next_line": ledger.next_line,
        "total_lines": ledger.total_lines,
        "batches_completed": ledger.batches_completed,
        "changed_lines": ledger.changed_lines,
        "done": false,
        "pending": {
            "batch_id": pending.batch_id,
            "start_line": pending.start_line,
            "end_line": pending.end_line,
            "row_count": pending.end_line - pending.start_line + 1,
            "columns": ["line", "source", "target"],
            "rows": rows,
        },
    })
}

fn status_result(ledger: &WorkflowLedger, ledger_path: &Path) -> Value {
    json!({
        "workflow": ledger.workflow,
        "ledger_path": ledger_path.display().to_string(),
        "source_path": ledger.source_path,
        "target_path": ledger.target_path,
        "completed_through": ledger.completed_through,
        "next_line": ledger.next_line,
        "total_lines": ledger.total_lines,
        "batches_completed": ledger.batches_completed,
        "changed_lines": ledger.changed_lines,
        "done": ledger.pending.is_none() && ledger.next_line > ledger.total_lines,
        "pending": ledger.pending,
        "last_commit": ledger.last_commit,
    })
}

fn validate_line_text(text: &str) -> Result<()> {
    if text.contains(['\r', '\n']) {
        bail!("translation line text cannot contain CR or LF")
    }
    if text.chars().count() > MAX_READ_CHARS {
        bail!("translation line text is too large")
    }
    Ok(())
}

fn translation_updates(args: &Value, pending: &PendingBatch) -> Result<Vec<(usize, String)>> {
    let values = args
        .get("translations")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("translations is required for commit_next"))?;
    let expected = pending.end_line - pending.start_line + 1;
    if values.len() != expected {
        bail!("translations must contain exactly one item for every pending source line")
    }
    let mut seen = HashSet::new();
    let mut updates = Vec::with_capacity(values.len());
    for item in values {
        let line = item
            .get("line")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow::anyhow!("translation line is required"))?
            as usize;
        let text = item
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("translation text is required"))?;
        if !(pending.start_line..=pending.end_line).contains(&line) || !seen.insert(line) {
            bail!("translations contain a duplicate or out-of-range line")
        }
        validate_line_text(text)?;
        updates.push((line, text.to_string()));
    }
    updates.sort_by_key(|item| item.0);
    if updates
        .iter()
        .enumerate()
        .any(|(index, item)| item.0 != pending.start_line + index)
    {
        bail!("translations must cover the pending range without gaps")
    }
    Ok(updates)
}

fn review_updates(args: &Value, pending: &PendingBatch) -> Result<(String, Vec<(usize, String)>)> {
    let verdict = args
        .get("verdict")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("verdict is required for commit_next"))?;
    if !matches!(verdict, "pass" | "corrected") {
        bail!("review verdict must be pass or corrected")
    }
    let values = args
        .get("corrections")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if verdict == "pass" && !values.is_empty() {
        bail!("review verdict pass cannot include corrections")
    }
    if verdict == "corrected" && values.is_empty() {
        bail!("review verdict corrected requires corrections")
    }
    let mut seen = HashSet::new();
    let mut updates = Vec::with_capacity(values.len());
    for item in values {
        let line = item
            .get("line")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow::anyhow!("correction line is required"))?
            as usize;
        let text = item
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("correction text is required"))?;
        if !(pending.start_line..=pending.end_line).contains(&line) || !seen.insert(line) {
            bail!("corrections contain a duplicate or out-of-range line")
        }
        validate_line_text(text)?;
        updates.push((line, text.to_string()));
    }
    updates.sort_by_key(|item| item.0);
    Ok((verdict.to_string(), updates))
}

fn note(args: &Value) -> String {
    args.get("note")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(MAX_NOTE_CHARS)
        .collect()
}

pub fn execute(paths: &Paths, kind: WorkflowKind, args: &Value) -> Result<Value> {
    let _guard = workflow_lock().lock();
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("action is required"))?;
    if !matches!(action, "start" | "commit_next" | "status") {
        bail!("translation workflow action must be start, commit_next, or status")
    }
    let source_path = paths.resolve(Some(
        args.get("source_path")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("source_path is required"))?,
    ))?;
    let target_path = paths.resolve(Some(
        args.get("target_path")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("target_path is required"))?,
    ))?;
    let ledger_path = ledger_path(
        paths,
        &target_path,
        args.get("ledger_path").and_then(Value::as_str),
        kind,
    )?;
    paths.require_read(&source_path)?;
    paths.require_read(&target_path)?;
    if action == "status" {
        paths.require_read(&ledger_path)?;
    } else {
        authorize_artifact(paths, &target_path)?;
        authorize_artifact(paths, &ledger_path)?;
    }
    if same_path(&source_path, &target_path)
        || same_path(&source_path, &ledger_path)
        || same_path(&target_path, &ledger_path)
    {
        bail!("translation workflow source, target, and ledger paths must be different")
    }
    let journal = journal_path(&ledger_path);
    if [&source_path, &target_path, &ledger_path]
        .iter()
        .any(|p| same_path(p, &journal))
    {
        bail!("translation journal path overlaps an input file");
    }
    paths.require_read(&journal)?;
    let has_journal = file_state(&journal, MAX_LEDGER_BYTES)?.is_some();
    if action == "status" && has_journal {
        return Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            "translation transaction recovery required; use an authorized start or commit_next; status is read-only",
        ));
    }
    if action != "status" {
        instructions::require_digest(
            &[
                source_path.clone(),
                target_path.clone(),
                ledger_path.clone(),
            ],
            args.get("instructions_digest").and_then(Value::as_str),
        )?;
    }
    let recovered = if has_journal {
        recover_transaction(paths, &target_path, &ledger_path)?
    } else {
        false
    };
    let (source, source_payload, _) = read_document(&source_path, false)?;
    let (mut target, target_payload, target_existed) =
        read_document(&target_path, kind == WorkflowKind::Translation)?;
    if kind == WorkflowKind::Review && !target_existed {
        bail!("translation review requires an existing target file")
    }
    let source_hash = sha256(&source_payload);
    let total_lines = if kind == WorkflowKind::Translation {
        source.lines.len()
    } else {
        source.lines.len().max(target.lines.len())
    };

    if action == "status" {
        let (ledger, _) = load_ledger(&ledger_path)?;
        validate_ledger(
            &ledger,
            kind,
            &source_path,
            &target_path,
            &source_hash,
            total_lines,
        )?;
        let mut result = status_result(&ledger, &ledger_path);
        result
            .as_object_mut()
            .unwrap()
            .insert("recovered_transaction".into(), json!(recovered));
        return Ok(result);
    }

    let (batch_lines, max_chars) = batch_limits(args);
    if action == "start" {
        let before_ledger = file_state(&ledger_path, MAX_LEDGER_BYTES)?;
        let mut ledger = if let Some(bytes) = &before_ledger {
            let ledger: WorkflowLedger =
                serde_json::from_slice(bytes).context("translation workflow ledger is invalid")?;
            if ledger.schema_version != SCHEMA_VERSION {
                bail!("translation workflow ledger schema is not supported");
            }
            validate_ledger(
                &ledger,
                kind,
                &source_path,
                &target_path,
                &source_hash,
                total_lines,
            )?;
            ledger
        } else {
            let start_line = args.get("start_line").and_then(Value::as_u64).unwrap_or(1) as usize;
            if start_line == 0 || start_line > total_lines.saturating_add(1) {
                bail!("start_line is outside the translation workflow range")
            }
            WorkflowLedger {
                schema_version: SCHEMA_VERSION,
                workflow: kind.name().into(),
                source_path: source_path.display().to_string(),
                target_path: target_path.display().to_string(),
                source_sha256: source_hash.clone(),
                total_lines,
                completed_through: start_line.saturating_sub(1),
                next_line: start_line,
                batches_completed: 0,
                changed_lines: 0,
                updated_at: now(),
                pending: None,
                last_commit: None,
            }
        };
        if let Some(pending) = &ledger.pending
            && (pending.target_sha256 != sha256(&target_payload)
                || pending.target_existed != target_existed)
        {
            bail!("target file changed after the pending translation batch was returned")
        }
        if ledger.pending.is_none()
            && (before_ledger.is_none() || ledger.next_line <= ledger.total_lines)
        {
            ledger.pending = make_pending(
                &ledger,
                &source,
                &target,
                &target_payload,
                target_existed,
                batch_lines,
                max_chars,
            );
            ledger.updated_at = now();
            check_file_state(&source_path, Some(&source_payload))?;
            check_file_state(
                &target_path,
                target_existed.then_some(target_payload.as_slice()),
            )?;
            authorize_artifact(paths, &ledger_path)?;
            atomic_write_checked(
                &ledger_path,
                &serialize_ledger(&ledger)?,
                before_ledger.as_deref(),
            )?;
        }
        let mut result = pending_result(&ledger, &source, &target, &ledger_path);
        result
            .as_object_mut()
            .unwrap()
            .insert("recovered_transaction".into(), json!(recovered));
        return Ok(result);
    }

    let (mut ledger, old_ledger) = load_ledger(&ledger_path)?;
    validate_ledger(
        &ledger,
        kind,
        &source_path,
        &target_path,
        &source_hash,
        total_lines,
    )?;
    let pending = ledger
        .pending
        .clone()
        .ok_or_else(|| anyhow::anyhow!("translation workflow is already complete"))?;
    let batch_id = args
        .get("batch_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("batch_id is required for commit_next"))?;
    if pending.batch_id != batch_id {
        bail!("batch_id is stale or does not match the pending translation batch")
    }
    if pending.target_sha256 != sha256(&target_payload) || pending.target_existed != target_existed
    {
        bail!("target file changed after the pending translation batch was returned")
    }

    let (verdict, updates) = if kind == WorkflowKind::Translation {
        (
            "translated".to_string(),
            translation_updates(args, &pending)?,
        )
    } else {
        review_updates(args, &pending)?
    };
    let changed_lines = updates
        .iter()
        .filter(|(line, text)| {
            target
                .lines
                .get(line - 1)
                .is_none_or(|current| current.content != *text)
        })
        .count();
    if kind == WorkflowKind::Review && verdict == "corrected" && changed_lines == 0 {
        bail!("review corrections do not change the target text")
    }
    for (line, text) in &updates {
        target.set_line(*line, text.clone(), &source);
    }
    let new_target = target.render();
    if new_target.len() > MAX_TEXT_BYTES {
        bail!("translated target would exceed {MAX_TEXT_BYTES} bytes")
    }
    ledger.completed_through = pending.end_line;
    ledger.next_line = pending.end_line.saturating_add(1);
    ledger.batches_completed += 1;
    ledger.changed_lines += changed_lines as u64;
    ledger.updated_at = now();
    ledger.last_commit = Some(CommitRecord {
        start_line: pending.start_line,
        end_line: pending.end_line,
        verdict: verdict.clone(),
        changed_lines,
        note: note(args),
        committed_at: ledger.updated_at,
    });
    ledger.pending = make_pending(
        &ledger,
        &source,
        &target,
        &new_target,
        true,
        batch_lines,
        max_chars,
    );
    let new_ledger = serialize_ledger(&ledger)?;
    check_file_state(&source_path, Some(&source_payload))?;
    check_file_state(
        &target_path,
        target_existed.then_some(target_payload.as_slice()),
    )?;
    check_file_state(&ledger_path, Some(&old_ledger))?;
    if target_existed && new_target == target_payload {
        authorize_artifact(paths, &ledger_path)?;
        atomic_write_checked(&ledger_path, &new_ledger, Some(&old_ledger))?;
    } else {
        transactional_write(
            paths,
            FileCommit {
                path: &target_path,
                old: &target_payload,
                existed: target_existed,
                new: &new_target,
            },
            FileCommit {
                path: &ledger_path,
                old: &old_ledger,
                existed: true,
                new: &new_ledger,
            },
        )?;
    }
    let mut result = pending_result(&ledger, &source, &target, &ledger_path);
    result.as_object_mut().unwrap().insert(
        "committed".into(),
        json!({
            "start_line": pending.start_line,
            "end_line": pending.end_line,
            "verdict": verdict,
            "submitted_lines": updates.len(),
            "changed_lines": changed_lines,
        }),
    );
    result
        .as_object_mut()
        .unwrap()
        .insert("recovered_transaction".into(), json!(recovered));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::PathRule, storage::atomic_write};
    use std::fs;

    fn temp_paths() -> (PathBuf, Paths) {
        let root = std::env::temp_dir().join(format!(
            "webjk-translation-workflow-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&root).unwrap();
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        (root, paths)
    }

    #[test]
    fn translation_commit_returns_next_batch_and_resumes() {
        let (root, paths) = temp_paths();
        let source = root.join("source.txt");
        let target = root.join("target.txt");
        fs::write(&source, "one\ntwo\nthree\n").unwrap();
        let started = execute(
            &paths,
            WorkflowKind::Translation,
            &json!({"action":"start","source_path":source,"target_path":target,"batch_lines":2}),
        )
        .unwrap();
        let batch_id = started["pending"]["batch_id"].as_str().unwrap();
        assert_eq!(started["pending"]["row_count"], 2);
        let committed = execute(
            &paths,
            WorkflowKind::Translation,
            &json!({
                "action":"commit_next",
                "source_path":source,
                "target_path":target,
                "batch_lines":2,
                "batch_id":batch_id,
                "translations":[{"line":1,"text":"하나"},{"line":2,"text":"둘"}]
            }),
        )
        .unwrap();
        assert_eq!(committed["completed_through"], 2);
        assert_eq!(committed["pending"]["start_line"], 3);
        assert_eq!(fs::read_to_string(&target).unwrap(), "하나\n둘\n");
        let resumed = execute(
            &paths,
            WorkflowKind::Translation,
            &json!({"action":"start","source_path":source,"target_path":target}),
        )
        .unwrap();
        assert_eq!(
            resumed["pending"]["batch_id"],
            committed["pending"]["batch_id"]
        );
        let _ = fs::remove_dir_all(root);
    }

    fn journal_fixture(
        root: &Path,
        version: u32,
        target_existed: bool,
    ) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let target = root.join("target.txt");
        let ledger = root.join("ledger.json");
        let id = uuid::Uuid::new_v4().simple().to_string();
        let t = backup_path(&ledger, "target", &id);
        let l = backup_path(&ledger, "ledger", &id);
        let before = if target_existed {
            b"old".as_slice()
        } else {
            b"".as_slice()
        };
        atomic_write(&t, before).unwrap();
        atomic_write(&l, b"old-ledger").unwrap();
        let transaction = TransactionJournal {
            schema_version: version,
            target_path: target.display().to_string(),
            ledger_path: ledger.display().to_string(),
            target_existed,
            ledger_existed: true,
            target_backup: t.display().to_string(),
            ledger_backup: l.display().to_string(),
            new_target_sha256: sha256(b"new"),
            new_ledger_sha256: sha256(b"new-ledger"),
            old_target_sha256: (version == JOURNAL_VERSION).then(|| sha256(before)),
            old_ledger_sha256: (version == JOURNAL_VERSION).then(|| sha256(b"old-ledger")),
        };
        atomic_write(
            &journal_path(&ledger),
            &serde_json::to_vec(&transaction).unwrap(),
        )
        .unwrap();
        (target, ledger, t, l)
    }

    #[test]
    fn completed_start_does_not_rewrite_ledger() {
        let (root, paths) = temp_paths();
        let source = root.join("source.txt");
        let target = root.join("target.txt");
        fs::write(&source, b"one\n").unwrap();
        let started = execute(
            &paths,
            WorkflowKind::Translation,
            &json!({"action":"start","source_path":source,"target_path":target}),
        )
        .unwrap();
        let result = execute(
            &paths,
            WorkflowKind::Translation,
            &json!({"action":"commit_next","source_path":source,"target_path":target,
            "batch_id":started["pending"]["batch_id"],"translations":[{"line":1,"text":"one"}]}),
        )
        .unwrap();
        assert_eq!(result["done"], true);
        let ledger_path = PathBuf::from(result["ledger_path"].as_str().unwrap());
        let (mut ledger, _) = load_ledger(&ledger_path).unwrap();
        ledger.updated_at = 1;
        let bytes = serialize_ledger(&ledger).unwrap();
        atomic_write(&ledger_path, &bytes).unwrap();
        assert_eq!(
            execute(
                &paths,
                WorkflowKind::Translation,
                &json!({"action":"start","source_path":source,"target_path":target})
            )
            .unwrap()["done"],
            true
        );
        assert_eq!(fs::read(ledger_path).unwrap(), bytes);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_ledger_preflight_never_creates_journal_or_mutates_target() {
        let (root, paths) = temp_paths();
        let target = root.join("target.txt");
        let ledger = root.join("ledger.json");
        fs::write(&target, b"old").unwrap();
        fs::create_dir(&ledger).unwrap();
        assert!(
            transactional_write(
                &paths,
                FileCommit {
                    path: &target,
                    old: b"old",
                    existed: true,
                    new: b"new"
                },
                FileCommit {
                    path: &ledger,
                    old: b"old-ledger",
                    existed: true,
                    new: b"new-ledger"
                },
            )
            .is_err()
        );
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert!(!journal_path(&ledger).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_conflict_and_corrupt_backup_leave_both_files_and_journal_untouched() {
        let (root, paths) = temp_paths();
        let (target, ledger, t, l) = journal_fixture(&root, JOURNAL_VERSION, true);
        fs::write(&target, b"new").unwrap();
        fs::write(&ledger, b"external").unwrap();
        assert!(recover_transaction(&paths, &target, &ledger).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read(&ledger).unwrap(), b"external");
        assert!(t.exists() && l.exists() && journal_path(&ledger).exists());
        fs::write(&ledger, b"old-ledger").unwrap();
        fs::write(&t, b"corrupt").unwrap();
        assert!(recover_transaction(&paths, &target, &ledger).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(journal_path(&ledger).exists());
        fs::write(&t, b"old").unwrap();
        assert!(recover_transaction(&paths, &target, &ledger).unwrap());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert!(!journal_path(&ledger).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_checks_artifact_permissions_and_status_is_read_only() {
        let (root, paths) = temp_paths();
        let (target, ledger, t, l) = journal_fixture(&root, JOURNAL_VERSION, true);
        let source = root.join("source.txt");
        fs::write(&source, b"source").unwrap();
        fs::write(&target, b"new").unwrap();
        fs::write(&ledger, b"old-ledger").unwrap();
        let args = json!({"action":"status","source_path":source,"target_path":target,"ledger_path":ledger});
        assert!(
            execute(&paths, WorkflowKind::Translation, &args)
                .unwrap_err()
                .to_string()
                .contains("status is read-only")
        );
        let restricted = Paths::new_with_rules(
            root.clone(),
            &root,
            root.join("restricted-state"),
            vec![PathRule {
                path: t.clone(),
                read: true,
                write: false,
            }],
        );
        assert!(recover_transaction(&restricted, &target, &ledger).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(t.exists() && l.exists() && journal_path(&ledger).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_handles_missing_before_and_committed_pair_without_rewriting() {
        let (root, paths) = temp_paths();
        let (target, ledger, _, _) = journal_fixture(&root, JOURNAL_VERSION, false);
        fs::write(&target, b"new").unwrap();
        fs::write(&ledger, b"old-ledger").unwrap();
        assert!(recover_transaction(&paths, &target, &ledger).unwrap());
        assert!(!target.exists());
        let (target, ledger, _, _) = journal_fixture(&root, JOURNAL_VERSION, false);
        fs::write(&target, b"new").unwrap();
        fs::write(&ledger, b"new-ledger").unwrap();
        assert!(recover_transaction(&paths, &target, &ledger).unwrap());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read(&ledger).unwrap(), b"new-ledger");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_incomplete_journal_is_preserved_but_committed_pair_can_be_cleaned() {
        let (root, paths) = temp_paths();
        let (target, ledger, t, l) = journal_fixture(&root, SCHEMA_VERSION, true);
        fs::write(&target, b"new").unwrap();
        fs::write(&ledger, b"old-ledger").unwrap();
        assert!(recover_transaction(&paths, &target, &ledger).is_err());
        assert!(t.exists() && l.exists() && journal_path(&ledger).exists());
        fs::write(&ledger, b"new-ledger").unwrap();
        assert!(recover_transaction(&paths, &target, &ledger).unwrap());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn review_pass_and_corrections_use_separate_contract() {
        let (root, paths) = temp_paths();
        let source = root.join("source.txt");
        let target = root.join("target.txt");
        fs::write(&source, "one\ntwo\nthree\n").unwrap();
        fs::write(&target, "하나\n오역\n셋\n").unwrap();
        let started = execute(
            &paths,
            WorkflowKind::Review,
            &json!({"action":"start","source_path":source,"target_path":target,"batch_lines":2}),
        )
        .unwrap();
        let corrected = execute(
            &paths,
            WorkflowKind::Review,
            &json!({
                "action":"commit_next",
                "source_path":source,
                "target_path":target,
                "batch_lines":2,
                "batch_id":started["pending"]["batch_id"],
                "verdict":"corrected",
                "corrections":[{"line":2,"text":"둘"}],
                "note":"2행 오역 수정"
            }),
        )
        .unwrap();
        assert_eq!(corrected["completed_through"], 2);
        let finished = execute(
            &paths,
            WorkflowKind::Review,
            &json!({
                "action":"commit_next",
                "source_path":source,
                "target_path":target,
                "batch_id":corrected["pending"]["batch_id"],
                "verdict":"pass"
            }),
        )
        .unwrap();
        assert_eq!(finished["done"], true);
        assert_eq!(fs::read_to_string(&target).unwrap(), "하나\n둘\n셋\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stale_batch_is_rejected_without_writing() {
        let (root, paths) = temp_paths();
        let source = root.join("source.txt");
        let target = root.join("target.txt");
        fs::write(&source, "one\n").unwrap();
        let started = execute(
            &paths,
            WorkflowKind::Translation,
            &json!({"action":"start","source_path":source,"target_path":target}),
        )
        .unwrap();
        fs::write(&target, "external\n").unwrap();
        let error = execute(
            &paths,
            WorkflowKind::Translation,
            &json!({
                "action":"commit_next",
                "source_path":source,
                "target_path":target,
                "batch_id":started["pending"]["batch_id"],
                "translations":[{"line":1,"text":"하나"}]
            }),
        )
        .unwrap_err();
        assert!(error.to_string().contains("target file changed"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "external\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn journal_recovery_restores_incomplete_pair() {
        let (root, paths) = temp_paths();
        let target = root.join("target.txt");
        let ledger = root.join("ledger.json");
        atomic_write(&target, b"old target\n").unwrap();
        atomic_write(&ledger, b"old ledger\n").unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let target_backup = backup_path(&ledger, "target", id);
        let ledger_backup = backup_path(&ledger, "ledger", id);
        atomic_write(&target_backup, b"old target\n").unwrap();
        atomic_write(&ledger_backup, b"old ledger\n").unwrap();
        let transaction = TransactionJournal {
            schema_version: JOURNAL_VERSION,
            target_path: target.display().to_string(),
            ledger_path: ledger.display().to_string(),
            target_existed: true,
            ledger_existed: true,
            target_backup: target_backup.display().to_string(),
            ledger_backup: ledger_backup.display().to_string(),
            new_target_sha256: sha256(b"new target\n"),
            new_ledger_sha256: sha256(b"new ledger\n"),
            old_target_sha256: Some(sha256(b"old target\n")),
            old_ledger_sha256: Some(sha256(b"old ledger\n")),
        };
        atomic_write(
            &journal_path(&ledger),
            &serde_json::to_vec(&transaction).unwrap(),
        )
        .unwrap();
        atomic_write(&target, b"new target\n").unwrap();
        assert!(recover_transaction(&paths, &target, &ledger).unwrap());
        assert_eq!(fs::read(&target).unwrap(), b"old target\n");
        assert_eq!(fs::read(&ledger).unwrap(), b"old ledger\n");
        assert!(!journal_path(&ledger).exists());
        let _ = paths;
        let _ = fs::remove_dir_all(root);
    }
}
