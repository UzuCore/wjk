use anyhow::{Result, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::SystemTime,
};

const MAX_AGENTS_BYTES: usize = 128 * 1024;
const MAX_AGENTS_CACHE_FILES: usize = 128;

#[derive(Clone)]
struct CachedInstruction {
    modified: Option<SystemTime>,
    size: u64,
    payload: Vec<u8>,
}

fn instruction_cache() -> &'static Mutex<HashMap<String, CachedInstruction>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedInstruction>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_instruction(path: &Path) -> Result<(Vec<u8>, usize)> {
    let key = path.to_string_lossy().to_lowercase();
    for _ in 0..3 {
        let before = fs::metadata(path)?;
        let fingerprint = (before.modified().ok(), before.len());
        if let Some(cached) = instruction_cache().lock().get(&key)
            && (cached.modified, cached.size) == fingerprint
        {
            return Ok((cached.payload.clone(), cached.size as usize));
        }

        let mut payload = Vec::with_capacity((before.len() as usize).min(MAX_AGENTS_BYTES));
        fs::File::open(path)?
            .take(MAX_AGENTS_BYTES as u64)
            .read_to_end(&mut payload)?;
        let after = fs::metadata(path)?;
        if fingerprint != (after.modified().ok(), after.len()) {
            continue;
        }

        let entry = CachedInstruction {
            modified: fingerprint.0,
            size: fingerprint.1,
            payload: payload.clone(),
        };
        let mut cache = instruction_cache().lock();
        if !cache.contains_key(&key)
            && cache.len() >= MAX_AGENTS_CACHE_FILES
            && let Some(oldest) = cache.keys().next().cloned()
        {
            cache.remove(&oldest);
        }
        cache.insert(key, entry);
        return Ok((payload, before.len() as usize));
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
    ordered.sort_by_key(|p| p.components().count());
    let mut remaining = MAX_AGENTS_BYTES;
    let mut hasher = Sha256::new();
    let mut files = Vec::new();
    let mut truncated = false;
    for path in ordered {
        if remaining == 0 {
            truncated = true;
            break;
        }
        let (payload, size) = read_instruction(&path)?;
        let selected = &payload[..payload.len().min(remaining)];
        if selected.len() < size {
            truncated = true
        }
        let normalized = path
            .canonicalize()
            .unwrap_or(path.clone())
            .display()
            .to_string();
        hasher.update(normalized.as_bytes());
        hasher.update([0]);
        hasher.update(selected);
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

pub fn attach(mut result: Value, paths: &[PathBuf]) -> Result<Value> {
    let ctx = context(paths)?;
    if ctx["found"].as_bool() == Some(true) {
        result
            .as_object_mut()
            .unwrap()
            .insert("agents_md".into(), summary(&ctx));
    }
    Ok(result)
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
    fn instruction_cache_invalidates_when_file_changes() {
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
        let _ = fs::remove_dir_all(root);
    }
}
