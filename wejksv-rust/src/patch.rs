use crate::{
    config::atomic_write,
    tools::{MAX_TEXT_BYTES, Paths},
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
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
            if source.exists() {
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
            if fs::metadata(&source)?.len() > MAX_TEXT_BYTES as u64 {
                bail!(
                    "Patch source is larger than {MAX_TEXT_BYTES} bytes: {}",
                    source.display()
                )
            }
            let original = fs::read(&source)?;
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

pub fn apply(paths: &Paths, patch: &str, digest: Option<&str>) -> Result<Value> {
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
    let mut snapshots: HashMap<PathBuf, Option<Vec<u8>>> = HashMap::new();
    for c in &changes {
        let current = if c.source.is_file() {
            if fs::metadata(&c.source)?.len() > MAX_TEXT_BYTES as u64 {
                bail!(
                    "File grew beyond {MAX_TEXT_BYTES} bytes during patch validation: {}",
                    c.source.display()
                )
            }
            Some(fs::read(&c.source)?)
        } else {
            None
        };
        if current != c.original {
            bail!(
                "File changed after patch validation: {}",
                c.source.display()
            )
        }
        snapshots
            .entry(c.source.clone())
            .or_insert(c.original.clone());
        if let Some(d) = &c.destination {
            if d.exists() || fs::symlink_metadata(d).is_ok() {
                bail!(
                    "Move destination appeared after patch validation: {}",
                    d.display()
                )
            }
            snapshots.entry(d.clone()).or_insert(None);
        }
    }
    let mut changed = Vec::new();
    let result = (|| -> Result<()> {
        for c in &changes {
            match c.kind {
                "delete" => {
                    fs::remove_file(&c.source)?;
                    changed.push(c.source.clone());
                }
                "move" => {
                    let d = c.destination.as_ref().unwrap();
                    atomic_write(d, c.payload.as_ref().unwrap())?;
                    changed.push(d.clone());
                    fs::remove_file(&c.source)?;
                    changed.push(c.source.clone());
                }
                _ => {
                    atomic_write(&c.source, c.payload.as_ref().unwrap())?;
                    changed.push(c.source.clone());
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
        for path in changed.into_iter().rev() {
            let original = snapshots.get(&path).cloned().unwrap_or(None);
            let restored = match original {
                Some(data) => atomic_write(&path, &data),
                None => {
                    if path.exists() {
                        fs::remove_file(&path).map_err(Into::into)
                    } else {
                        Ok(())
                    }
                }
            };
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
    let files:Vec<Value>=changes.iter().map(|c|json!({"path":c.destination.as_ref().unwrap_or(&c.source).display().to_string(),"previous_path":c.destination.as_ref().map(|_|c.source.display().to_string()),"operation":c.kind,"additions":c.additions,"removals":c.removals})).collect();
    Ok(
        json!({"status":"applied","file_count":files.len(),"additions":changes.iter().map(|c|c.additions).sum::<usize>(),"removals":changes.iter().map(|c|c.removals).sum::<usize>(),"files":files}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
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
