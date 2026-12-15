//! Deterministic, bounded project snapshot and static review. Source lines
//! and matched secret values are never returned or written to diagnostics.
use super::{Paths, documents::open_file, is_reparse, visual_output::Target};
use crate::{AppState, storage::sha256};
use anyhow::{Context, Result, bail};
use regex::RegexSet;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs,
    io::Read,
    path::Path,
    sync::OnceLock,
    time::{Duration, Instant},
};

const MAX_FILE: usize = 512 * 1024;
const MAX_TOTAL: usize = 32 * 1024 * 1024;
// One review can inspect 1,024 files. A smaller LRU than a single scan
// thrashes on every repeated traversal. Two full scans fit, with bounded
// position-only entries (at most 200 matches each) and no source text.
const REVIEW_CACHE_ENTRIES: usize = 2048;
fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}
fn generated(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        ".git"
            | ".svn"
            | ".hg"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | "bin"
            | "obj"
            | ".venv"
            | "venv"
            | ".codex"
            | ".cache"
            | "__pycache__"
            | "vendor"
    )
}
fn important(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "agents.md"
            | "readme.md"
            | "cargo.toml"
            | "cargo.lock"
            | "package.json"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "pyproject.toml"
            | "requirements.txt"
            | "makefile"
            | "cmakelists.txt"
            | "dockerfile"
            | "go.mod"
            | "go.sum"
            | "build.ps1"
            | "skill.md"
    ) || n.ends_with(".csproj")
        || n.ends_with(".sln")
}
fn candidate(path: &Path) -> bool {
    let name = path.file_name().and_then(|v| v.to_str()).unwrap_or("");
    important(name)
        || name == ".env"
        || name.starts_with(".env.")
        || path.extension().and_then(|v| v.to_str()).is_some_and(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                "rs" | "cs"
                    | "py"
                    | "js"
                    | "jsx"
                    | "ts"
                    | "tsx"
                    | "go"
                    | "java"
                    | "kt"
                    | "c"
                    | "cpp"
                    | "h"
                    | "hpp"
                    | "rb"
                    | "php"
                    | "sh"
                    | "ps1"
                    | "bat"
                    | "cmd"
                    | "json"
                    | "toml"
                    | "yaml"
                    | "yml"
                    | "xml"
                    | "ini"
                    | "cfg"
                    | "md"
                    | "txt"
                    | "env"
                    | "sql"
                    | "swift"
            )
        })
}
fn read(paths: &Paths, p: &Path, limit: usize) -> Result<Vec<u8>> {
    let f = open_file(paths, p)?;
    if f.metadata()?.len() > limit as u64 {
        bail!("file exceeds review limit");
    }
    let mut raw = Vec::new();
    f.take(limit as u64 + 1).read_to_end(&mut raw)?;
    if raw.len() > limit {
        bail!("file changed size");
    }
    Ok(raw)
}
const RULES: [&str; 4] = [
    "todo",
    "private_key_marker",
    "credential_assignment_candidate",
    "credential_prefix_candidate",
];
fn patterns() -> &'static RegexSet {
    static PATTERNS: OnceLock<RegexSet> = OnceLock::new();
    PATTERNS.get_or_init(||RegexSet::new([
        r"(?i)\b(TODO|FIXME|HACK|XXX)\b",
        r"-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----",
        r#"(?i)\b(?:api[_-]?key|access[_-]?token|client[_-]?secret|password|passwd|secret[_-]?key)\s*["']?\s*[:=]\s*["']?[A-Za-z0-9_./+!@#%=-]{12,}"#,
        r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[A-Z0-9]{16}|sk-[A-Za-z0-9_-]{20,})\b",
    ]).expect("fixed review patterns"))
}
#[derive(Clone)]
struct Findings {
    positions: Vec<(usize, usize)>,
    truncated: bool,
}
struct Cached {
    key: String,
    created: Instant,
    findings: Findings,
}
fn cached_findings(
    key: &str,
    text: &str,
    check: &dyn Fn() -> Result<()>,
) -> Result<(Findings, bool)> {
    static CACHE: OnceLock<parking_lot::Mutex<VecDeque<Cached>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    {
        let mut rows = cache.lock();
        rows.retain(|r| r.created.elapsed() < Duration::from_secs(300));
        if let Some(index) = rows.iter().position(|r| r.key == key) {
            let row = rows.remove(index).unwrap();
            let result = row.findings.clone();
            rows.push_back(row);
            return Ok((result, true));
        }
    }
    let mut found = Findings {
        positions: Vec::new(),
        truncated: false,
    };
    'lines: for (line, s) in text.lines().enumerate() {
        if line % 128 == 0 {
            check()?;
        }
        for rule in patterns().matches(s).iter() {
            if found.positions.len() >= 200 {
                found.truncated = true;
                break 'lines;
            }
            found.positions.push((line + 1, rule));
        }
    }
    let mut rows = cache.lock();
    if !rows.iter().any(|r| r.key == key) {
        while rows.len() >= REVIEW_CACHE_ENTRIES {
            rows.pop_front();
        }
        rows.push_back(Cached {
            key: key.into(),
            created: Instant::now(),
            findings: found.clone(),
        });
    }
    Ok((found, false))
}
fn scan(
    paths: &Paths,
    root: &Path,
    a: &Value,
    cap: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<Value> {
    paths.require_read(root)?;
    if !root.is_dir() {
        bail!("project directory required");
    }
    let root = root.canonicalize()?;
    paths.require_read(&root)?;
    let max_entries = a["max_entries"].as_u64().unwrap_or(12000).clamp(1, 20000) as usize;
    let max_files = a["max_files"].as_u64().unwrap_or(512).clamp(1, 1024) as usize;
    let max_findings = a["max_findings"].as_u64().unwrap_or(80).clamp(1, 200) as usize;
    let max_depth = a["max_depth"].as_u64().unwrap_or(12).clamp(1, 20) as usize;
    let mut pending = vec![(root.clone(), 0usize)];
    let (mut visited, mut files, mut bytes, mut denied, mut skipped, mut oversize) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut findings = Vec::new();
    let mut important_files = Vec::new();
    let mut hash = Sha256::new();
    let mut budget = cap.saturating_sub(1000);
    let mut truncated = false;
    let (mut cache_hits, mut files_reparsed) = (0usize, 0usize);
    'scan: while let Some((dir, depth)) = pending.pop() {
        check()?;
        if paths.require_read(&dir).is_err() {
            denied += 1;
            continue;
        }
        let mut entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        let mut sorted = Vec::new();
        for entry in entries.by_ref() {
            if visited + sorted.len() >= max_entries {
                truncated = true;
                break;
            }
            match entry {
                Ok(e) => sorted.push(e),
                Err(_) => skipped += 1,
            }
        }
        sorted.sort_by_key(|e| e.file_name());
        for entry in sorted {
            check()?;
            if visited >= max_entries || files >= max_files || bytes >= MAX_TOTAL {
                truncated = true;
                break 'scan;
            }
            visited += 1;
            let p = entry.path();
            if paths.require_read(&p).is_err() {
                denied += 1;
                continue;
            }
            let meta = match fs::symlink_metadata(&p) {
                Ok(m) => m,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            if is_reparse(&meta) {
                skipped += 1;
                continue;
            }
            if p.canonicalize()
                .ok()
                .is_none_or(|resolved| !super::path_within(&resolved, &root))
            {
                skipped += 1;
                continue;
            }
            if meta.is_dir() {
                if !generated(&entry.file_name().to_string_lossy()) {
                    if depth < max_depth {
                        pending.push((p, depth + 1));
                    } else {
                        truncated = true;
                    }
                }
                continue;
            }
            if !meta.is_file() || !candidate(&p) {
                continue;
            }
            if meta.len() > MAX_FILE as u64 || meta.len() > (MAX_TOTAL - bytes) as u64 {
                oversize += 1;
                truncated = true;
                continue;
            }
            let raw = match read(paths, &p, MAX_FILE.min(MAX_TOTAL - bytes)) {
                Ok(v) => v,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            let name = rel(&root, &p);
            let content_hash = sha256(&raw);
            hash.update((name.len() as u64).to_le_bytes());
            hash.update(name.as_bytes());
            hash.update(content_hash.as_bytes());
            files += 1;
            bytes += raw.len();
            if important(&entry.file_name().to_string_lossy()) && important_files.len() < 80 {
                let row = json!({"path":name,"bytes":raw.len()});
                let cost = row.to_string().len() + 1;
                if cost <= budget {
                    budget -= cost;
                    important_files.push(row);
                } else {
                    truncated = true;
                }
            }
            let Ok(text) = std::str::from_utf8(&raw) else {
                skipped += 1;
                continue;
            };
            if text.contains('\0') {
                skipped += 1;
                continue;
            }
            let cache_key = sha256(format!("{}\0{content_hash}", p.to_string_lossy()).as_bytes());
            let (found, hit) = cached_findings(&cache_key, text, check)?;
            if hit {
                cache_hits += 1;
            } else {
                files_reparsed += 1;
            }
            truncated |= found.truncated;
            for (line, rule) in found.positions {
                if findings.len() >= max_findings {
                    truncated = true;
                    continue;
                }
                let row = json!({"path":name,"line":line,"rule":RULES[rule],"value_omitted":true});
                let cost = row.to_string().len() + 1;
                if cost <= budget {
                    budget -= cost;
                    findings.push(row);
                } else {
                    truncated = true;
                }
            }
        }
    }
    Ok(
        json!({"path":root,"snapshot_sha256":hex::encode(hash.finalize()),"snapshot_scope":"captured_candidate_files_only",
        "visited_entries":visited,"scanned_files":files,"scanned_bytes":bytes,"denied_entries":denied,"skipped_entries":skipped,
        "oversized_files":oversize,"important_files":important_files,"findings":findings,"cache_hits":cache_hits,"files_reparsed":files_reparsed,
        "truncated":truncated,"read_only":true,"heuristic_only":true,"secret_values_omitted":true}),
    )
}
fn skill_header(text: &str) -> (bool, bool) {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next() != Some("---") {
        return (false, false);
    }
    let (mut name, mut description, mut closed) = (false, false, false);
    for line in lines.take(100) {
        if line == "---" {
            closed = true;
            break;
        }
        if let Some(v) = line.strip_prefix("name:") {
            let v = v.trim();
            name = !v.is_empty() && v.len() <= 80;
        }
        if let Some(v) = line.strip_prefix("description:") {
            description = !v.trim().is_empty();
        }
    }
    (name && closed, description && closed)
}
fn skills(paths: &Paths, root: &Path, cap: usize, check: &dyn Fn() -> Result<()>) -> Result<Value> {
    paths.require_read(root)?;
    let root = root.canonicalize()?;
    if !root.is_dir() {
        bail!("project directory required");
    }
    let mut rows = Vec::new();
    let mut budget = cap.saturating_sub(500);
    let mut truncated = false;
    for relative in [".agents/skills", ".codex/skills", "skills"] {
        let base = root.join(relative);
        if !base.is_dir() || paths.require_read(&base).is_err() {
            continue;
        }
        if base
            .canonicalize()
            .ok()
            .is_none_or(|p| !super::path_within(&p, &root))
        {
            continue;
        }
        let mut entries = Vec::new();
        for e in fs::read_dir(&base)?.take(129) {
            entries.push(e?);
        }
        if entries.len() > 128 {
            truncated = true;
            entries.truncate(128);
        }
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            check()?;
            let dir = entry.path();
            if paths.require_read(&dir).is_err() {
                continue;
            }
            let meta = fs::symlink_metadata(&dir)?;
            if !meta.is_dir() || is_reparse(&meta) {
                continue;
            }
            let file = dir.join("SKILL.md");
            let raw = match read(paths, &file, 64 * 1024) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let (name, description) = std::str::from_utf8(&raw)
                .map(skill_header)
                .unwrap_or((false, false));
            let row = json!({"path":rel(&root,&file),"bytes":raw.len(),"sha256":sha256(&raw),"frontmatter_name_present":name,
                "frontmatter_description_present":description,"basic_header_valid":name&&description});
            let cost = row.to_string().len() + 1;
            if rows.len() >= 128 || cost > budget {
                truncated = true;
                break;
            }
            budget -= cost;
            rows.push(row);
        }
    }
    Ok(
        json!({"path":root,"skills":rows,"truncated":truncated,"read_only":true,"validation":"basic_frontmatter_only","scripts_executed":false}),
    )
}
pub fn diagnostics(state: &AppState) -> Value {
    let status = state.status();
    // Explicit allowlist only: never serialize raw config, paths, host names,
    // bearer tokens, sessions, event messages, command lines or browser URLs.
    let mut metrics = serde_json::Map::new();
    for k in [
        "ok",
        "version",
        "tool_mode",
        "tool_count",
        "work_profile",
        "process_isolation",
        "conpty_available",
        "desktop_control_enabled",
        "browser_control_enabled",
        "system_control_enabled",
        "running_processes",
        "active_searches",
        "active_transfers",
        "active_mcp_sse_connections",
        "mcp_session_records",
        "oauth_enabled",
        "diagnostic_errors",
        "diagnostic_warnings",
        "browser_connected",
    ] {
        if let Some(v) = status.get(k) {
            metrics.insert(k.into(), v.clone());
        }
    }
    json!({"report_version":1,"timestamp":crate::state::now(),"metrics":metrics,
        "path_rules_count":state.config.path_rules.len(),"local_loopback":true,"port":state.config.server.port,
        "external_tunnel_verified":false,"network_requests_performed":false,
        "transfer_recovery_pending":status["interrupted_transfer"]["pending"],
        "edit_recovery_pending":status["interrupted_edit"]["pending"],
        "sensitive_fields_omitted":true,"read_only":true})
}
pub fn call(state: &AppState, a: &Value, check: &dyn Fn() -> Result<()>) -> Result<Value> {
    let action = a["action"].as_str().unwrap_or("scan");
    if action == "diagnostics" {
        return Ok(diagnostics(state));
    }
    let path = state
        .paths
        .resolve(Some(a["path"].as_str().context("project path required")?))?;
    let cap = a["max_chars"].as_u64().unwrap_or(12000).clamp(2000, 50000) as usize;
    match action {
        "scan" => scan(&state.paths, &path, a, cap, check),
        "skills" => skills(&state.paths, &path, cap, check),
        _ => bail!("unknown project review action"),
    }
}
pub fn export(state: &AppState, a: &Value, check: &dyn Fn() -> Result<()>) -> Result<Value> {
    let target = Target::prepare(&state.paths, a, "json")?;
    let bytes = serde_json::to_vec_pretty(&diagnostics(state))?;
    target.publish_bytes(&state.paths, &bytes, "json", 65536, check)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patterns_and_skill_header() {
        assert!(
            patterns()
                .matches("api_key = 'fixture-not-real-secret'")
                .matched(2)
        );
        assert_eq!(
            skill_header("---\nname: fixture\ndescription: Test\n---\n# Instructions"),
            (true, true)
        );
        assert_eq!(
            skill_header("---\nname: fixture\ndescription: Test"),
            (false, false)
        );
    }
}
