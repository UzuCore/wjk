use anyhow::{Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_AGENTS_BYTES: usize = 128 * 1024;
const MAX_AGENTS_FILES: usize = 128;
const MAX_AGENTS_HASH_BYTES: usize = 8 * 1024 * 1024;
const MAX_AGENTS_FILE_BYTES: usize = 2 * 1024 * 1024;

fn read_instruction(
    path: &Path,
    limit: usize,
    validate: &mut impl FnMut(&Path) -> Result<()>,
) -> Result<(Vec<u8>, usize, PathBuf)> {
    // A length/mtime cache is insufficient for authorization: an editor can
    // preserve both while changing bytes. Read actual bounded bytes each time.
    for _ in 0..3 {
        let canonical = path.canonicalize()?;
        validate(path)?;
        validate(&canonical)?;
        #[cfg(windows)]
        let mut file = crate::storage::open_validated_file(path, |opened| {
            validate(opened)?;
            if opened != canonical {
                bail!("AGENTS.md path changed while opening");
            }
            Ok(())
        })?;
        #[cfg(not(windows))]
        let mut file = fs::File::open(&canonical)?;
        let before = file.metadata()?;
        let fingerprint = (before.modified().ok(), before.len());
        if !before.is_file() || before.len() > limit as u64 {
            bail!(
                "AGENTS.md exceeds complete instruction hash limit: {}",
                path.display()
            );
        }
        let mut payload = Vec::with_capacity(before.len() as usize);
        (&mut file)
            .take(limit as u64 + 1)
            .read_to_end(&mut payload)?;
        let after = file.metadata()?;
        let current = fs::metadata(path)?;
        if payload.len() > limit
            || payload.len() as u64 != before.len()
            || fingerprint != (after.modified().ok(), after.len())
            || fingerprint != (current.modified().ok(), current.len())
            || path.canonicalize()? != canonical
        {
            continue;
        }
        return Ok((payload, before.len() as usize, canonical));
    }
    bail!(
        "AGENTS.md changed repeatedly while being read: {}",
        path.display()
    )
}

pub fn authority(mode: &str) -> Result<String> {
    match mode {
        "compact" => Ok(include_str!("../../assets/authority-compact.txt")
            .trim_end()
            .to_string()),
        "full" => Ok(include_str!("../../assets/authority-full.txt")
            .trim_end()
            .to_string()),
        _ => bail!("tool mode must be compact or full"),
    }
}

fn instruction_start(target: &Path) -> PathBuf {
    if target.is_file() || (!target.exists() && target.extension().is_some()) {
        target.parent().unwrap_or(target).to_path_buf()
    } else {
        target.to_path_buf()
    }
}

pub fn context(paths: &[PathBuf]) -> Result<Value> {
    context_checked(paths, |_| Ok(()))
}

pub(crate) fn context_checked(
    paths: &[PathBuf],
    mut validate: impl FnMut(&Path) -> Result<()>,
) -> Result<Value> {
    let requested = if paths.is_empty() {
        vec![std::env::current_dir()?]
    } else {
        paths.to_vec()
    };
    let mut candidates: HashMap<String, PathBuf> = HashMap::new();
    let mut applies = Vec::new();
    for target in requested {
        let start = instruction_start(&target);
        applies.push(start.display().to_string());
        let mut directories: Vec<PathBuf> = start.ancestors().map(Path::to_path_buf).collect();
        directories.reverse();
        for dir in directories {
            let file = dir.join("AGENTS.md");
            if file.is_file() {
                candidates
                    .entry(file.to_string_lossy().to_lowercase())
                    .or_insert(file);
            }
        }
    }
    let mut ordered: Vec<PathBuf> = candidates.into_values().collect();
    if ordered.len() > MAX_AGENTS_FILES {
        bail!("too many applicable AGENTS.md files; narrow the request");
    }
    // Equal-depth sibling instruction files must have a stable order too:
    // the HashMap's iteration order otherwise changes the approval digest.
    ordered.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then_with(|| {
                a.to_string_lossy()
                    .to_lowercase()
                    .cmp(&b.to_string_lossy().to_lowercase())
            })
            .then_with(|| a.cmp(b))
    });
    let mut remaining = MAX_AGENTS_BYTES;
    let mut hasher = Sha256::new();
    let mut files = Vec::new();
    let mut truncated = false;
    let mut hash_remaining = MAX_AGENTS_HASH_BYTES;
    for path in ordered {
        let (payload, size, canonical) = read_instruction(
            &path,
            MAX_AGENTS_FILE_BYTES.min(hash_remaining),
            &mut validate,
        )?;
        hash_remaining = hash_remaining.saturating_sub(size);
        let selected = &payload[..payload.len().min(remaining)];
        if selected.len() < size {
            truncated = true
        }
        let normalized = canonical.display().to_string();
        hasher.update(normalized.as_bytes());
        hasher.update([0]);
        // The authorization digest covers all bounded bytes, even when the
        // returned instruction text is truncated for the output budget.
        hasher.update(&payload);
        hasher.update([0]);
        let content = String::from_utf8_lossy(
            selected
                .strip_prefix(&[0xef, 0xbb, 0xbf])
                .unwrap_or(selected),
        )
        .into_owned();
        files.push(json!({"path":normalized,"content":content,"size":size,"truncated":selected.len()<size}));
        remaining -= selected.len();
    }
    let found = !files.is_empty();
    let digest = if found {
        hex::encode(hasher.finalize())
    } else {
        String::new()
    };
    applies.sort();
    applies.dedup();
    Ok(
        json!({"found":found,"applies_to":applies,"files":files,"digest":digest,"truncated":truncated,"content_included":true,"precedence":"Files are ordered broadest to most specific; later instructions take precedence."}),
    )
}

pub fn summary(ctx: &Value) -> Value {
    json!({"found":ctx["found"],"digest":ctx["digest"],"files":ctx["files"].as_array().map(|a|a.iter().map(|x|x["path"].clone()).collect::<Vec<_>>()).unwrap_or_default(),"truncated":ctx["truncated"],"content_included":false})
}

pub fn require_digest(paths: &[PathBuf], provided: Option<&str>) -> Result<Value> {
    let ctx = context(paths)?;
    if ctx["found"].as_bool() == Some(true) && ctx["digest"].as_str() != provided {
        let names = ctx["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x["path"].as_str())
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "AGENTS.md instructions have not been read or changed after they were read. Call project_instructions for the target path(s), follow {names}, then retry with the returned instructions_digest."
        )
    }
    Ok(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "webjk-instructions-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn instruction_digest_changes_when_file_changes() {
        let root = temp_dir();
        let file = root.join("AGENTS.md");
        fs::write(&file, "first").unwrap();
        let first = context(std::slice::from_ref(&root)).unwrap();
        fs::write(&file, "second-longer").unwrap();
        let second = context(std::slice::from_ref(&root)).unwrap();
        assert_ne!(first["digest"], second["digest"]);
        assert_eq!(second["files"][0]["content"], "second-longer");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn instruction_content_is_bounded() {
        let root = temp_dir();
        fs::write(root.join("AGENTS.md"), vec![b'x'; MAX_AGENTS_BYTES + 4096]).unwrap();
        let value = context(std::slice::from_ref(&root)).unwrap();
        assert_eq!(
            value["files"][0]["content"].as_str().unwrap().len(),
            MAX_AGENTS_BYTES
        );
        assert_eq!(value["files"][0]["truncated"], true);
        assert_eq!(value["truncated"], true);
        let mut changed = vec![b'x'; MAX_AGENTS_BYTES + 4096];
        *changed.last_mut().unwrap() = b'y';
        fs::write(root.join("AGENTS.md"), changed).unwrap();
        let after = context(std::slice::from_ref(&root)).unwrap();
        assert_eq!(value["files"][0]["content"], after["files"][0]["content"]);
        assert_ne!(value["digest"], after["digest"]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn instruction_digest_detects_same_size_and_restored_mtime() {
        let root = temp_dir();
        let file = root.join("AGENTS.md");
        fs::write(&file, "first").unwrap();
        let stamp = fs::metadata(&file).unwrap().modified().unwrap();
        let first = context(std::slice::from_ref(&root)).unwrap();
        fs::write(&file, "other").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        let after = context(std::slice::from_ref(&root)).unwrap();
        assert_ne!(first["digest"], after["digest"]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sibling_instruction_order_is_stable() {
        let root = temp_dir();
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("AGENTS.md"), "alpha").unwrap();
        fs::write(b.join("AGENTS.md"), "beta").unwrap();
        let first = context(&[b.clone(), a.clone()]).unwrap();
        for _ in 0..20 {
            let next = context(&[a.clone(), b.clone()]).unwrap();
            assert_eq!(first["digest"], next["digest"]);
            assert_eq!(first["files"], next["files"]);
        }
        let _ = fs::remove_dir_all(root);
    }
}
