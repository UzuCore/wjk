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
            if adds == 0 && removes == 0 {
                bail!("Update hunk has no changes: {path}")
            }
            hunks.push(Hunk {
                old,
                new,
                additions: adds,
                removals: removes,
                eof,
            })
        }
        if hunks.is_empty() && moveto.is_none() {
            bail!("Update File needs a hunk or Move to: {path}")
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
    if out.len() > MAX_PATCH_FILES {
        bail!("Patch contains more than {MAX_PATCH_FILES} file operations")
    }
    Ok(out)
}

fn patch_payload(payload: &[u8], op: &Operation, path: &Path) -> Result<Vec<u8>> {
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
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trailing = normalized.ends_with('\n');
    let mut lines: Vec<String> = normalized.split('\n').map(str::to_string).collect();
    if trailing {
        lines.pop();
    }
    let mut cursor = 0;
    for (number, h) in op.hunks.iter().enumerate() {
        let position = (cursor..=lines.len().saturating_sub(h.old.len()))
            .find(|&idx| lines.get(idx..idx + h.old.len()) == Some(h.old.as_slice()))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Patch context was not found in {} (hunk {})",
                    path.display(),
                    number + 1
                )
            })?;
        if h.eof && position + h.old.len() != lines.len() {
            bail!(
                "Patch hunk {} did not match the end of {}",
                number + 1,
                path.display()
            )
        }
        lines.splice(position..position + h.old.len(), h.new.clone());
        cursor = position + h.new.len();
    }
    let mut result = lines.join(newline);
    if trailing {
        result.push_str(newline)
    }
    if result.len() > MAX_TEXT_BYTES {
        bail!(
            "Patched file is larger than {MAX_TEXT_BYTES} bytes: {}",
            path.display()
        )
    }
    Ok(result.into_bytes())
}

fn plan(paths: &Paths, ops: &[Operation]) -> Result<Vec<Change>> {
    let mut reserved = HashSet::new();
    let mut planned = Vec::new();
    let mut total = 0;
    for op in ops {
        let source = paths.resolve(Some(&op.path));
        let destination = op.moveto.as_deref().map(|p| paths.resolve(Some(p)));
        for identity in std::iter::once(&source).chain(destination.iter()) {
            if !reserved.insert(identity.display().to_string().to_lowercase()) {
                bail!("A patch path is used more than once: {}", op.path)
            }
        }
        let change = if op.kind == "add" {
            if file_state(&source, MAX_TEXT_BYTES)?.is_some() {
                bail!("{}", source.display())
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
                bail!("{}", source.display())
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
                    bail!("{}", destination.as_ref().unwrap().display())
                }
                let payload = if op.hunks.is_empty() {
                    original.clone()
                } else {
                    patch_payload(&original, op, &source)?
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

pub(crate) fn affected_paths(paths: &Paths, patch: &str) -> Result<Vec<PathBuf>> {
    let ops = parse(patch)?;
    Ok(ops
        .iter()
        .flat_map(|operation| {
            std::iter::once(paths.resolve(Some(&operation.path))).chain(
                operation
                    .moveto
                    .as_deref()
                    .map(|path| paths.resolve(Some(path))),
            )
        })
        .collect())
}

pub type PatchHistory = Vec<(PathBuf, Option<Vec<u8>>, Option<Vec<u8>>)>;
type AppliedChange<'a> = (&'a Path, Option<&'a [u8]>, Option<&'a [u8]>);
pub type ExpectedFiles<'a> = (
    &'a Path,
    &'a std::collections::BTreeMap<PathBuf, Option<String>>,
);
pub fn apply(
    paths: &Paths,
    patch: &str,
    digest: Option<&str>,
    expected: Option<ExpectedFiles<'_>>,
) -> Result<(Value, PatchHistory)> {
    let ops = parse(patch)?;
    let affected: Vec<PathBuf> = ops
        .iter()
        .flat_map(|o| {
            std::iter::once(paths.resolve(Some(&o.path)))
                .chain(o.moveto.as_deref().map(|p| paths.resolve(Some(p))))
        })
        .collect();
    let references = ops
        .iter()
        .flat_map(|operation| {
            std::iter::once(operation.path.as_str()).chain(operation.moveto.as_deref())
        })
        .collect::<Vec<_>>();
    paths.require_context(&references, &affected, digest)?;
    let changes = plan(paths, &ops)?;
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
    for c in &changes {
        check_file_state(&c.source, c.original.as_deref())?;
        if let Some(d) = &c.destination {
            check_file_state(d, None)?;
        }
    }
    let mut changed: Vec<AppliedChange<'_>> = Vec::new();
    let result = (|| -> Result<()> {
        for c in &changes {
            paths.require_write(&c.source)?;
            match c.kind {
                "delete" => {
                    delete_checked(&c.source, c.original.as_deref().unwrap())?;
                    changed.push((&c.source, c.original.as_deref(), None));
                }
                "move" => {
                    let d = c.destination.as_ref().unwrap();
                    paths.require_write(d)?;
                    atomic_write_checked(d, c.payload.as_deref().unwrap(), None)?;
                    changed.push((d, None, c.payload.as_deref()));
                    delete_checked(&c.source, c.original.as_deref().unwrap())?;
                    changed.push((&c.source, c.original.as_deref(), None));
                }
                _ => {
                    atomic_write_checked(
                        &c.source,
                        c.payload.as_deref().unwrap(),
                        c.original.as_deref(),
                    )?;
                    changed.push((&c.source, c.original.as_deref(), c.payload.as_deref()));
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        if changed.is_empty() {
            bail!("Patch failed before any files were changed: {error}")
        }
        let mut rollback_errors = Vec::new();
        for (path, original, written) in changed.into_iter().rev() {
            let restored = (|| {
                paths.require_write(path)?;
                restore_if_unchanged(path, original, written)
            })();
            if let Err(e) = restored {
                rollback_errors.push(format!("{}: {e}", path.display()))
            }
        }
        if rollback_errors.is_empty() {
            bail!("Patch failed and original files were restored: {error}")
        }
        bail!(
            "Patch failed: {error}; rollback errors: {}",
            rollback_errors.join("; ")
        )
    }
    let history = changed
        .into_iter()
        .map(|(path, before, after)| {
            (
                path.to_path_buf(),
                before.map(<[u8]>::to_vec),
                after.map(<[u8]>::to_vec),
            )
        })
        .collect();
    let files:Vec<Value>=changes.iter().map(|c|json!({"path":c.destination.as_ref().unwrap_or(&c.source).display().to_string(),"previous_path":c.destination.as_ref().map(|_|c.source.display().to_string()),"operation":c.kind,"additions":c.additions,"removals":c.removals})).collect();
    Ok((
        json!({"status":"applied","file_count":files.len(),"additions":changes.iter().map(|c|c.additions).sum::<usize>(),"removals":changes.iter().map(|c|c.removals).sum::<usize>(),"files":files}),
        history,
    ))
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
    fn parses_add() {
        let ops = parse("*** Begin Patch\n*** Add File: a.txt\n+x\n*** End Patch").unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].content, vec!["x"]);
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
            "*** Begin Patch\n*** Update File: readonly.txt\n@@\n-before\n+after\n*** End Patch",
            None,
            None,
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
