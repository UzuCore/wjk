use crate::{
    storage::{atomic_write_checked, check_file_state, delete_checked, file_state},
    tools::{MAX_TEXT_BYTES, Paths},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

const MAX_PATCH_BYTES: usize = 8 * 1024 * 1024;
const MAX_PATCH_FILES: usize = 200;
const MAX_PATCH_TRANSACTION_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone)]
struct Hunk {
    old: Vec<String>,
    new: Vec<String>,
    markers: Vec<char>,
    additions: usize,
    removals: usize,
    eof: bool,
}
#[derive(Clone)]
struct Operation {
    kind: &'static str,
    path: String,
    moveto: Option<String>,
    content: Vec<String>,
    hunks: Vec<Hunk>,
}
struct Change {
    kind: &'static str,
    source: PathBuf,
    destination: Option<PathBuf>,
    original: Option<Vec<u8>>,
    payload: Option<Vec<u8>>,
    additions: usize,
    removals: usize,
}

fn parse(patch: &str) -> Result<Vec<Operation>> {
    if patch.len() > MAX_PATCH_BYTES {
        bail!("Patch is larger than {MAX_PATCH_BYTES} bytes")
    }
    let normalized = patch.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = normalized.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    if lines.len() < 2 || lines[0] != "*** Begin Patch" || lines.last() != Some(&"*** End Patch") {
        bail!("Patch must start with '*** Begin Patch' and end with '*** End Patch'")
    }
    let headers = [
        ("*** Add File: ", "add"),
        ("*** Update File: ", "update"),
        ("*** Delete File: ", "delete"),
    ];
    let mut out = Vec::new();
    let mut i = 1;
    while i < lines.len() - 1 {
        let (prefix, kind) = headers
            .iter()
            .find(|(p, _)| lines[i].starts_with(p))
            .copied()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Expected a patch file header at line {}: {}",
                    i + 1,
                    lines[i]
                )
            })?;
        let path = lines[i][prefix.len()..].trim().to_string();
        if path.is_empty() {
            bail!("Patch path is empty at line {}", i + 1)
        }
        i += 1;
        let mut body = Vec::new();
        while i < lines.len() - 1 && !headers.iter().any(|(p, _)| lines[i].starts_with(p)) {
            body.push(lines[i]);
            i += 1
        }
        if kind == "add" {
            if body.iter().any(|l| !l.starts_with('+')) {
                bail!("Every added-file line must start with '+': {path}")
            }
            out.push(Operation {
                kind,
                path,
                moveto: None,
                content: body.iter().map(|l| l[1..].to_string()).collect(),
                hunks: Vec::new(),
            });
            continue;
        }
        if kind == "delete" {
            if !body.is_empty() {
                bail!("Delete File does not accept a body: {path}")
            }
            out.push(Operation {
                kind,
                path,
                moveto: None,
                content: Vec::new(),
                hunks: Vec::new(),
            });
            continue;
        }
        let mut moveto = None;
        if body.first().is_some_and(|l| l.starts_with("*** Move to: ")) {
            let dest = body.remove(0)["*** Move to: ".len()..].trim().to_string();
            if dest.is_empty() {
                bail!("Move destination is empty: {path}")
            }
            moveto = Some(dest)
        }
        let mut hunks = Vec::new();
        let mut j = 0;
        while j < body.len() {
            if !body[j].starts_with("@@") {
                bail!("Update hunk must start with '@@': {path}")
            }
            j += 1;
            let (mut old, mut new, mut adds, mut removes, mut eof) =
                (Vec::new(), Vec::new(), 0, 0, false);
            let mut markers = Vec::new();
            while j < body.len() && !body[j].starts_with("@@") {
                let line = body[j];
                j += 1;
                if line == "*** End of File" {
                    if j != body.len() {
                        bail!("'*** End of File' must finish the last hunk: {path}")
                    }
                    eof = true;
                    break;
                }
                let marker = line
                    .chars()
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("Invalid update line in {path}"))?;
                if !matches!(marker, ' ' | '+' | '-') {
                    bail!("Invalid update line in {path}: {line}")
                }
                markers.push(marker);
                let value = line[1..].to_string();
                if matches!(marker, ' ' | '-') {
                    old.push(value.clone())
                }
                if matches!(marker, ' ' | '+') {
                    new.push(value)
                }
                if marker == '+' {
                    adds += 1
                }
                if marker == '-' {
                    removes += 1
                }
            }
            if old.is_empty() && new.is_empty() {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    format!("Empty update hunk: {path}"),
                ));
            }
            hunks.push(Hunk {
                old,
                new,
                markers,
                additions: adds,
                removals: removes,
                eof,
            })
        }
        if hunks.is_empty() && moveto.is_none() {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                format!("Update File needs a hunk or Move to: {path}"),
            ));
        }
        out.push(Operation {
            kind,
            path,
            moveto,
            content: Vec::new(),
            hunks,
        });
    }
    if out.is_empty() {
        bail!("Patch contains no file operations")
    }
    if !out.iter().any(|op| {
        op.kind != "update"
            || op.moveto.is_some()
            || op.hunks.iter().any(|h| h.additions != 0 || h.removals != 0)
    }) {
        return Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            "Patch contains only context assertions; no file changes requested",
        ));
    }
    if out.len() > MAX_PATCH_FILES {
        bail!("Patch contains more than {MAX_PATCH_FILES} file operations")
    }
    Ok(out)
}

fn context_hint(lines: &[String], old: &[String], cursor: usize) -> String {
    // Look for an exact nonblank anchor only. Do not guess a replacement.
    // Return a line number, not private file contents, and bound the scan.
    for (offset, anchor) in old.iter().enumerate().take(8) {
        if anchor.trim().is_empty() {
            continue;
        }
        if let Some((index, _)) = lines
            .iter()
            .enumerate()
            .skip(cursor)
            .take(20_000)
            .find(|(_, line)| line.as_str() == anchor.as_str())
        {
            return format!(
                "Matching context anchor near line {}; reread lines around {} before retrying.",
                index + 1,
                index.saturating_sub(offset) + 1
            );
        }
    }
    "Reread the target and use its exact current lines before retrying.".into()
}

// Retain each original terminator rather than normalizing the entire file.
// The BOM is an encoding signature, not part of the first patch context.
fn split_exact_lines(text: &str) -> (Vec<String>, Vec<&'static str>) {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut endings = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let (ending, width) = match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => ("\r\n", 2),
            b'\r' => ("\r", 1),
            b'\n' => ("\n", 1),
            _ => {
                i += 1;
                continue;
            }
        };
        lines.push(text[start..i].to_owned());
        endings.push(ending);
        i += width;
        start = i;
    }
    if start < bytes.len() || bytes.is_empty() {
        lines.push(text[start..].to_owned());
        endings.push("");
    }
    (lines, endings)
}

fn hunk_endings(h: &Hunk, old: &[&'static str], nearby: &'static str) -> Vec<&'static str> {
    let mut result = Vec::with_capacity(h.new.len());
    let mut old_index = 0;
    let mut i = 0;
    while i < h.markers.len() {
        if h.markers[i] == ' ' {
            result.push(old[old_index]);
            old_index += 1;
            i += 1;
            continue;
        }
        let start = old_index;
        let mut added = 0;
        while i < h.markers.len() && h.markers[i] != ' ' {
            match h.markers[i] {
                '-' => old_index += 1,
                '+' => added += 1,
                _ => unreachable!(),
            }
            i += 1;
        }
        let removed = &old[start..old_index];
        let style = removed
            .iter()
            .copied()
            .find(|e| !e.is_empty())
            .or_else(|| old.get(old_index).copied().filter(|e| !e.is_empty()))
            .or_else(|| {
                start
                    .checked_sub(1)
                    .and_then(|n| old.get(n).copied())
                    .filter(|e| !e.is_empty())
            })
            .unwrap_or(nearby);
        for n in 0..added {
            result.push(removed.get(n).copied().unwrap_or(style));
        }
    }
    result
}

fn patch_payload(
    payload: &[u8],
    op: &Operation,
    path: &Path,
    strict_context: bool,
) -> Result<Vec<u8>> {
    if payload.len() > MAX_TEXT_BYTES {
        bail!(
            "File is larger than {MAX_TEXT_BYTES} bytes: {}",
            path.display()
        )
    }
    if payload.iter().take(8192).any(|b| *b == 0) {
        bail!("Binary files cannot be patched: {}", path.display())
    }
    let text = std::str::from_utf8(payload)
        .map_err(|_| anyhow::anyhow!("File is not valid UTF-8: {}", path.display()))?;
    let (text, bom) = text
        .strip_prefix('\u{feff}')
        .map_or((text, false), |s| (s, true));
    let (mut lines, mut endings) = split_exact_lines(text);
    let trailing = endings.last().is_some_and(|e| !e.is_empty());
    let newline = endings
        .iter()
        .copied()
        .find(|e| !e.is_empty())
        .unwrap_or("\n");
    let mut cursor = 0;
    for (number, h) in op.hunks.iter().enumerate() {
        let mut candidates = (cursor..=lines.len().saturating_sub(h.old.len()))
            .filter(|&idx| lines.get(idx..idx + h.old.len()) == Some(h.old.as_slice()))
            .filter(|&idx| !strict_context || !h.eof || idx + h.old.len() == lines.len());
        let position = candidates.next().ok_or_else(|| {
            anyhow::anyhow!(
                "Patch context was not found in {} (hunk {}). {}",
                path.display(),
                number + 1,
                context_hint(&lines, &h.old, cursor)
            )
        })?;
        if strict_context {
            if let Some(second) = candidates.next() {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    format!(
                        "Ambiguous patch context in {} (hunk {}): matches at lines {} and {}; add more exact context or an EOF anchor. No files changed.",
                        path.display(),
                        number + 1,
                        position + 1,
                        second + 1
                    ),
                ));
            }
        }
        if h.eof && position + h.old.len() != lines.len() {
            bail!(
                "Patch hunk {} did not match the end of {}",
                number + 1,
                path.display()
            )
        }
        if h.old != h.new {
            let nearby = endings
                .get(position)
                .copied()
                .filter(|e| !e.is_empty())
                .or_else(|| {
                    position
                        .checked_sub(1)
                        .and_then(|n| endings.get(n).copied())
                        .filter(|e| !e.is_empty())
                })
                .unwrap_or(newline);
            let replacement_endings =
                hunk_endings(h, &endings[position..position + h.old.len()], nearby);
            lines.splice(position..position + h.old.len(), h.new.clone());
            endings.splice(position..position + h.old.len(), replacement_endings);
        }
        cursor = position + h.new.len();
    }
    if op.hunks.iter().all(|h| h.old == h.new) {
        return Ok(payload.to_vec());
    }
    let mut result = String::new();
    if bom {
        result.push('\u{feff}');
    }
    let count = lines.len();
    for (i, (line, ending)) in lines.iter().zip(endings.iter().copied()).enumerate() {
        result.push_str(line);
        if i + 1 == count {
            if trailing {
                result.push_str(if ending.is_empty() { newline } else { ending });
            }
        } else {
            result.push_str(if ending.is_empty() { newline } else { ending });
        }
        if result.len() > MAX_TEXT_BYTES {
            bail!(
                "Patched file is larger than {MAX_TEXT_BYTES} bytes: {}",
                path.display()
            );
        }
    }
    if result.len() > MAX_TEXT_BYTES {
        bail!(
            "Patched file is larger than {MAX_TEXT_BYTES} bytes: {}",
            path.display()
        )
    }
    Ok(result.into_bytes())
}

fn plan(paths: &Paths, ops: &[Operation], strict_context: bool) -> Result<Vec<Change>> {
    let mut reserved = HashSet::new();
    let mut planned = Vec::new();
    let mut total = 0;
    for op in ops {
        let source = paths.resolve(Some(&op.path))?;
        let destination = op
            .moveto
            .as_deref()
            .map(|p| paths.resolve(Some(p)))
            .transpose()?;
        for identity in std::iter::once(&source).chain(destination.iter()) {
            if !reserved.insert(
                Paths::policy_path(identity)
                    .to_string_lossy()
                    .to_lowercase(),
            ) {
                bail!("A patch path is used more than once: {}", op.path)
            }
        }
        paths.require_read(&source)?;
        let change = if op.kind == "add" {
            if file_state(&source, MAX_TEXT_BYTES)?.is_some() {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::InvalidInput,
                    format!("File already exists: {}", source.display()),
                ));
            }
            let payload = if op.content.is_empty() {
                Vec::new()
            } else {
                format!("{}\n", op.content.join("\n")).into_bytes()
            };
            if payload.len() > MAX_TEXT_BYTES {
                bail!(
                    "Added file is larger than {MAX_TEXT_BYTES} bytes: {}",
                    source.display()
                )
            }
            Change {
                kind: "add",
                source,
                destination: None,
                original: None,
                additions: op.content.len(),
                removals: 0,
                payload: Some(payload),
            }
        } else {
            if !source.is_file() {
                return Err(crate::tool_error::user(
                    crate::tool_error::ToolErrorKind::NotFound,
                    format!(
                        "Patch target is not a file or does not exist: {}",
                        source.display()
                    ),
                ));
            }
            let original = file_state(&source, MAX_TEXT_BYTES)?
                .ok_or_else(|| anyhow::anyhow!("patch source disappeared"))?;
            if op.kind == "delete" {
                let removals = String::from_utf8_lossy(&original).lines().count();
                Change {
                    kind: "delete",
                    source,
                    destination: None,
                    original: Some(original),
                    payload: None,
                    additions: 0,
                    removals,
                }
            } else {
                if destination
                    .as_ref()
                    .is_some_and(|d| d.exists() || fs::symlink_metadata(d).is_ok())
                {
                    return Err(crate::tool_error::user(
                        crate::tool_error::ToolErrorKind::InvalidInput,
                        format!(
                            "Patch destination already exists: {}",
                            destination.as_ref().unwrap().display()
                        ),
                    ));
                }
                let payload = if op.hunks.is_empty() {
                    original.clone()
                } else {
                    patch_payload(&original, op, &source, strict_context)?
                };
                Change {
                    kind: if destination.is_some() {
                        "move"
                    } else {
                        "update"
                    },
                    source,
                    destination,
                    original: Some(original),
                    payload: Some(payload),
                    additions: op.hunks.iter().map(|h| h.additions).sum(),
                    removals: op.hunks.iter().map(|h| h.removals).sum(),
                }
            }
        };
        total += change.original.as_ref().map(Vec::len).unwrap_or(0)
            + change.payload.as_ref().map(Vec::len).unwrap_or(0);
        if total > MAX_PATCH_TRANSACTION_BYTES {
            bail!("Patch transaction exceeds {MAX_PATCH_TRANSACTION_BYTES} bytes")
        }
        planned.push(change)
    }
    Ok(planned)
}

fn resolve_affected(paths: &Paths, ops: &[Operation]) -> Result<Vec<PathBuf>> {
    ops.iter()
        .flat_map(|operation| {
            std::iter::once(operation.path.as_str()).chain(operation.moveto.as_deref())
        })
        .map(|path| paths.resolve(Some(path)))
        .collect()
}

pub(crate) fn affected_paths(paths: &Paths, patch: &str) -> Result<Vec<PathBuf>> {
    resolve_affected(paths, &parse(patch)?)
}

pub type PatchHistory = Vec<(PathBuf, Option<Vec<u8>>, Option<Vec<u8>>)>;
pub type ExpectedFiles<'a> = (
    &'a Path,
    &'a std::collections::BTreeMap<PathBuf, Option<String>>,
);

/// Plan with the same path rules, instruction context and patch parser as
/// apply(), but never write files, journal entries, or undo records.
pub(crate) fn preview(
    paths: &Paths,
    patch: &str,
    digest: Option<&str>,
    strict_context: bool,
) -> Result<Value> {
    let ops = parse(patch)?;
    let affected = resolve_affected(paths, &ops)?;
    let references = ops
        .iter()
        .flat_map(|op| std::iter::once(op.path.as_str()).chain(op.moveto.as_deref()))
        .collect::<Vec<_>>();
    for path in &affected {
        paths.require_write(path)?;
    }
    paths.require_context(&references, &affected, digest)?;
    let changes: Vec<_> = plan(paths, &ops, strict_context)?
        .into_iter()
        .filter(|c| c.destination.is_some() || c.original != c.payload)
        .collect();
    if changes.is_empty() {
        return Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            "Patch would make no file changes",
        ));
    }
    let files: Vec<Value> = changes
        .iter()
        .map(|c| {
            json!({
                "path":c.destination.as_ref().unwrap_or(&c.source).display().to_string(),
                "previous_path":c.destination.as_ref().map(|_|c.source.display().to_string()),
                "operation":c.kind,"additions":c.additions,"removals":c.removals
            })
        })
        .collect();
    let images: Vec<Value> = changes
        .iter()
        .map(|c| {
            json!({
                "source_path":c.source.display().to_string(),
                "result_path":c.destination.as_ref().unwrap_or(&c.source).display().to_string(),
                "before_bytes":c.original.as_ref().map(Vec::len),
                "after_bytes":c.payload.as_ref().map(Vec::len),
                "before_sha256":c.original.as_ref().map(|b| crate::storage::sha256(b)),
                "after_sha256":c.payload.as_ref().map(|b| crate::storage::sha256(b))
            })
        })
        .collect();
    Ok(json!({
        "status":"preview","file_count":files.len(),
        "additions":changes.iter().map(|c|c.additions).sum::<usize>(),
        "removals":changes.iter().map(|c|c.removals).sum::<usize>(),
        "files":files,"preview_images":images,"undo_id":null,"undo_available":false
    }))
}

pub fn apply(
    paths: &Paths,
    owner: &str,
    patch: &str,
    digest: Option<&str>,
    expected: Option<ExpectedFiles<'_>>,
    strict_context: bool,
) -> Result<(Value, PatchHistory)> {
    let ops = parse(patch)?;
    let affected = resolve_affected(paths, &ops)?;
    let references = ops
        .iter()
        .flat_map(|operation| {
            std::iter::once(operation.path.as_str()).chain(operation.moveto.as_deref())
        })
        .collect::<Vec<_>>();
    paths.require_context(&references, &affected, digest)?;
    let mut changes = plan(paths, &ops, strict_context)?;
    if let Some((root, expected)) = expected {
        // Bind the actual patch plan, not a previous read, to inspected hashes.
        for c in &changes {
            let source =
                paths.scoped_path(root, c.source.to_str().context("invalid workflow path")?)?;
            let hash = c
                .original
                .as_ref()
                .map(|bytes| crate::storage::sha256(bytes));
            if expected.get(&source) != Some(&hash) {
                bail!("target changed after inspection: {}", c.source.display());
            }
            if let Some(destination) = &c.destination {
                let target = paths
                    .scoped_path(root, destination.to_str().context("invalid workflow path")?)?;
                if expected.get(&target) != Some(&None) {
                    bail!("patch destination changed after inspection");
                }
            }
        }
    }
    changes.retain(|c| c.destination.is_some() || c.original != c.payload);
    if changes.is_empty() {
        return Err(crate::tool_error::user(
            crate::tool_error::ToolErrorKind::InvalidInput,
            "Patch would make no file changes",
        ));
    }
    let mut images: Vec<crate::recovery::ImageChange<'_>> = Vec::new();
    for c in &changes {
        if let Some(destination) = &c.destination {
            images.push((destination, None, c.payload.as_deref()));
            images.push((&c.source, c.original.as_deref(), None));
        } else {
            images.push((&c.source, c.original.as_deref(), c.payload.as_deref()));
        }
    }
    let warning = paths.recovery.commit(paths, owner, "patch", &images)?;
    let files:Vec<Value>=changes.iter().map(|c|json!({"path":c.destination.as_ref().unwrap_or(&c.source).display().to_string(),"previous_path":c.destination.as_ref().map(|_|c.source.display().to_string()),"operation":c.kind,"additions":c.additions,"removals":c.removals})).collect();
    let additions = changes.iter().map(|c| c.additions).sum::<usize>();
    let removals = changes.iter().map(|c| c.removals).sum::<usize>();
    let mut history = Vec::with_capacity(images.len());
    // Transfer owned buffers from the plan into undo history, not clones of
    // the complete 64MiB transaction.
    for change in changes {
        if let Some(destination) = change.destination {
            history.push((destination, None, change.payload));
            history.push((change.source, change.original, None));
        } else {
            history.push((change.source, change.original, change.payload));
        }
    }
    let mut value = json!({"status":"applied","file_count":files.len(),"additions":additions,"removals":removals,"files":files});
    if let Some(warning) = warning {
        value["warning"] = json!(warning);
    }
    Ok((value, history))
}

pub(crate) fn restore_if_unchanged(
    path: &Path,
    before: Option<&[u8]>,
    written: Option<&[u8]>,
) -> Result<()> {
    if let Some(before) = before {
        atomic_write_checked(path, before, written)
    } else if let Some(written) = written {
        delete_checked(path, written)
    } else {
        check_file_state(path, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_preserves_bom_mixed_line_endings_and_eof() -> Result<()> {
        let p = Path::new("test.txt");
        let bytes = b"\xef\xbb\xbfalpha\r\nbeta\nkeep\rdelta\r\nlast";
        let ops = parse(
            "*** Begin Patch\n*** Update File: test.txt\n@@\n-alpha\n+ALPHA\n beta\n@@\n-keep\n+KEEP\n delta\n@@\n-last\n+LAST\n*** End Patch",
        )?;
        assert_eq!(
            patch_payload(bytes, &ops[0], p, true)?,
            b"\xef\xbb\xbfALPHA\r\nbeta\nKEEP\rdelta\r\nLAST"
        );
        let ops = parse(
            "*** Begin Patch\n*** Update File: test.txt\n@@\n alpha\n+inserted\n beta\n*** End Patch",
        )?;
        assert_eq!(
            patch_payload(bytes, &ops[0], p, true)?,
            b"\xef\xbb\xbfalpha\r\ninserted\nbeta\nkeep\rdelta\r\nlast"
        );
        let ops = parse(
            "*** Begin Patch\n*** Update File: test.txt\n@@\n-beta\n+changed\n*** End Patch",
        )?;
        assert_eq!(
            patch_payload(b"alpha\r\nbeta\n", &ops[0], p, true)?,
            b"alpha\r\nchanged\n"
        );
        assert_eq!(
            patch_payload(b"alpha\rbeta\r", &ops[0], p, true)?,
            b"alpha\rchanged\r"
        );
        assert_eq!(
            patch_payload(b"alpha\nbeta", &ops[0], p, true)?,
            b"alpha\nchanged"
        );
        Ok(())
    }
    #[test]
    fn rollback_preserves_external_changes_and_recreated_paths() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-patch-drift-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let path = root.join("file");
        fs::write(&path, b"external")?;
        assert!(restore_if_unchanged(&path, Some(b"before"), Some(b"our-edit")).is_err());
        assert!(restore_if_unchanged(&path, Some(b"before"), None).is_err());
        assert!(restore_if_unchanged(&path, None, Some(b"our-edit")).is_err());
        assert_eq!(fs::read(&path)?, b"external");
        fs::write(&path, b"our-edit")?;
        restore_if_unchanged(&path, Some(b"before"), Some(b"our-edit"))?;
        assert_eq!(fs::read(&path)?, b"before");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn context_assertions_do_not_prevent_valid_edits_or_weaken_matching() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("wjk-context-assertions-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let path = root.join("a.txt");
        fs::write(&path, b"alpha\nbeta\n")?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let good = "*** Begin Patch\n*** Update File: a.txt\n@@\n-alpha\n+changed\n@@\n beta\n*** End Patch";
        let bad = good.replace(" beta", " stale");
        assert!(apply(&paths, "", &bad, None, None, false).is_err());
        assert_eq!(fs::read(&path)?, b"alpha\nbeta\n");
        apply(&paths, "", good, None, None, false)?;
        assert_eq!(fs::read(&path)?, b"changed\nbeta\n");
        let noop = "*** Begin Patch\n*** Update File: a.txt\n@@\n changed\n*** End Patch";
        assert!(
            crate::tool_error::kind(&apply(&paths, "", noop, None, None, false).unwrap_err())
                .is_some()
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn parses_add() {
        let ops = parse("*** Begin Patch\n*** Add File: a.txt\n+x\n*** End Patch").unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].content, vec!["x"]);
    }

    #[test]
    fn strict_context_rejects_duplicate_hunks_without_mutating_any_file() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("webjk-strict-patch-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let file = root.join("duplicate.txt");
        fs::write(&file, b"same\nother\nsame\n")?;
        let patch = "*** Begin Patch\n*** Add File: untouched.txt\n+new\n*** Update File: duplicate.txt\n@@\n-same\n+changed\n*** End Patch";
        assert!(
            preview(&paths, patch, None, true)
                .unwrap_err()
                .to_string()
                .contains("Ambiguous")
        );
        assert!(
            apply(&paths, "", patch, None, None, true)
                .unwrap_err()
                .to_string()
                .contains("Ambiguous")
        );
        assert!(!root.join("untouched.txt").exists());
        assert_eq!(fs::read(&file)?, b"same\nother\nsame\n");
        let eof = patch.replace("*** End Patch", "*** End of File\n*** End Patch");
        assert_eq!(preview(&paths, &eof, None, true)?["status"], "preview");
        apply(&paths, "", &eof, None, None, true)?;
        assert_eq!(fs::read(&file)?, b"same\nother\nchanged\n");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_first_write_does_not_report_a_rollback_failure() {
        let root = std::env::temp_dir().join(format!(
            "webjk-patch-readonly-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&root).unwrap();
        let target = root.join("readonly.txt");
        fs::write(&target, "before\n").unwrap();
        let writable_permissions = fs::metadata(&target).unwrap().permissions();
        let mut readonly_permissions = writable_permissions.clone();
        readonly_permissions.set_readonly(true);
        fs::set_permissions(&target, readonly_permissions).unwrap();

        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let error = apply(
            &paths,
            "",
            "*** Begin Patch\n*** Update File: readonly.txt\n@@\n-before\n+after\n*** End Patch",
            None,
            None,
            false,
        )
        .unwrap_err()
        .to_string();

        fs::set_permissions(&target, writable_permissions).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "before\n");
        assert!(error.contains("before any files were changed"), "{error}");
        assert!(!error.contains("rollback errors"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }
}
