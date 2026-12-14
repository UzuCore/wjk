//! Bounded read-only project reconnaissance. Declaration results are lexical
//! hints, not an AST, language server, call graph, or semantic index.
use super::{Paths, is_reparse, path_within};
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io::Read, path::Path, sync::OnceLock};

const MAX_SYMBOL_FILE_BYTES: u64 = 512 * 1024;
const MAX_SYMBOL_BYTES: usize = 8 * 1024 * 1024;
const MAX_SAMPLE: usize = 100;
pub(crate) struct Options {
    pub max_entries: usize,
    pub max_depth: usize,
    pub max_symbols: usize,
    pub max_chars: usize,
    pub include_generated: bool,
}

fn language(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => "Rust",
        "py" | "pyw" | "pyi" => "Python",
        "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
        "ts" | "tsx" | "mts" | "cts" => "TypeScript",
        "cs" => "C#",
        "fs" | "fsx" | "fsi" => "F#",
        "go" => "Go",
        "java" => "Java",
        "kt" | "kts" => "Kotlin",
        "c" | "h" => "C",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => "C++",
        "rb" => "Ruby",
        "php" => "PHP",
        "swift" => "Swift",
        "lua" => "Lua",
        "ps1" | "psm1" => "PowerShell",
        "sh" | "bash" => "Shell",
        "sql" => "SQL",
        "html" | "htm" => "HTML",
        "css" | "scss" | "sass" => "CSS",
        "vue" => "Vue",
        "svelte" => "Svelte",
        "json" | "jsonc" => "JSON",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "xml" | "xaml" => "XML/XAML",
        "md" | "markdown" => "Markdown",
        _ => return None,
    })
}
fn manifest(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "requirements.txt"
            | "go.mod"
            | "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "cmakelists.txt"
            | "makefile"
            | "dockerfile"
            | "tsconfig.json"
            | "agents.md"
            | "readme.md"
            | "gemfile"
            | "composer.json"
            | "global.json"
            | "directory.build.props"
            | "directory.packages.props"
            | "pubspec.yaml"
    ) || name.ends_with(".csproj")
        || name.ends_with(".fsproj")
        || name.ends_with(".sln")
        || name.ends_with(".slnx")
}
fn generated(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        ".git"
            | ".hg"
            | ".svn"
            | ".codex"
            | "node_modules"
            | "target"
            | ".venv"
            | "__pycache__"
            | ".next"
            | ".nuxt"
            | "dist"
            | "obj"
    )
}

fn pattern(language: &str) -> Option<&'static Regex> {
    static RUST: OnceLock<Regex> = OnceLock::new();
    static PY: OnceLock<Regex> = OnceLock::new();
    static JS: OnceLock<Regex> = OnceLock::new();
    static CS: OnceLock<Regex> = OnceLock::new();
    static GO: OnceLock<Regex> = OnceLock::new();
    static RUBY: OnceLock<Regex> = OnceLock::new();
    static SWIFT: OnceLock<Regex> = OnceLock::new();
    let (slot, expression) = match language {
        "Rust" => (
            &RUST,
            r#"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|unsafe|const|default)\s+|extern\s+"[^"]*"\s+)*(fn|struct|enum|trait|type|mod)\s+([A-Za-z_][A-Za-z0-9_]*)"#,
        ),
        "Python" => (
            &PY,
            r"^\s*(?:async\s+)?(def|class)\s+([A-Za-z_][A-Za-z0-9_]*)",
        ),
        "JavaScript" | "TypeScript" => (
            &JS,
            r"^\s*(?:(?:export|default|declare|async|abstract)\s+)*(function|class|interface|type|enum)\s+([A-Za-z_$][A-Za-z0-9_$]*)",
        ),
        "C#" | "Java" => (
            &CS,
            r"^\s*(?:(?:public|private|protected|internal|static|abstract|sealed|partial|final|file|new)\s+)*(class|struct|interface|enum|record)\s+([A-Za-z_][A-Za-z0-9_]*)",
        ),
        "Go" => (
            &GO,
            r"^\s*(func|type)\s+(?:\([^)]*\)\s+)?([A-Za-z_][A-Za-z0-9_]*)",
        ),
        "Ruby" => (
            &RUBY,
            r"^\s*(def|class|module)\s+([A-Za-z_][A-Za-z0-9_]*[!?=]?)",
        ),
        "Swift" => (
            &SWIFT,
            r"^\s*(?:(?:public|private|internal|open|final|static|mutating|nonmutating)\s+)*(func|class|struct|enum|protocol|actor)\s+([A-Za-z_][A-Za-z0-9_]*)",
        ),
        _ => return None,
    };
    Some(slot.get_or_init(|| Regex::new(expression).expect("constant declaration regex")))
}
fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}
fn read_source(paths: &Paths, root: &Path, path: &Path, limit: usize) -> Result<Vec<u8>> {
    #[cfg(windows)]
    let file = crate::storage::open_validated_file(path, |opened| {
        paths.require_read(opened)?;
        if !path_within(opened, root) {
            bail!("project source escaped root");
        }
        Ok(())
    })?;
    #[cfg(not(windows))]
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        bail!("project source exceeded read budget");
    }
    Ok(bytes)
}
pub(super) fn inspect(paths: &Paths, value: &str, options: Options) -> Result<Value> {
    let requested = paths.resolve(Some(value))?;
    paths.require_read(&requested)?;
    if !requested.is_dir() {
        bail!("project analysis path is not a directory");
    }
    let root = requested.canonicalize()?;
    paths.require_read(&root)?;
    let max_entries = options.max_entries.clamp(1, 50000);
    let max_depth = options.max_depth.clamp(1, 16);
    let max_symbols = options.max_symbols.min(500);
    let max_chars = options.max_chars.clamp(1000, 50000);
    let mut pending = vec![(root.clone(), 0usize)];
    let mut visited = 0usize;
    let mut files = 0usize;
    let mut directories = 0usize;
    let mut bytes = 0u64;
    let mut languages = BTreeMap::<&str, u64>::new();
    let mut manifests = Vec::new();
    let mut samples = Vec::new();
    let mut symbols = Vec::new();
    let mut symbol_bytes = 0usize;
    let mut symbol_files = 0usize;
    let mut symbol_errors = 0usize;
    let mut symbol_limited = false;
    let mut skipped_generated = 0usize;
    let mut skipped_denied = 0usize;
    let mut skipped_reparse = 0usize;
    let mut errors = 0usize;
    let mut scan_limited = false;
    while let Some((dir, depth)) = pending.pop() {
        if paths.require_read(&dir).is_err() {
            skipped_denied += 1;
            continue;
        }
        let canonical = match dir.canonicalize() {
            Ok(p) => p,
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        if !path_within(&canonical, &root) || canonical != dir {
            skipped_reparse += 1;
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        let mut children = Vec::new();
        for entry in entries {
            if visited >= max_entries {
                scan_limited = true;
                break;
            }
            visited += 1;
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    errors += 1;
                    continue;
                }
            };
            let path = entry.path();
            if paths.require_read(&path).is_err() {
                skipped_denied += 1;
                continue;
            }
            let metadata = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => {
                    errors += 1;
                    continue;
                }
            };
            if is_reparse(&metadata) {
                skipped_reparse += 1;
                continue;
            }
            if metadata.is_dir() {
                if !options.include_generated && generated(&entry.file_name().to_string_lossy()) {
                    skipped_generated += 1;
                    continue;
                }
                directories += 1;
                if depth + 1 < max_depth {
                    children.push((path, depth + 1));
                } else {
                    scan_limited = true;
                }
                continue;
            }
            if !metadata.is_file() {
                errors += 1;
                continue;
            }
            files += 1;
            bytes = bytes.saturating_add(metadata.len());
            let lang = language(&path);
            if let Some(lang) = lang {
                *languages.entry(lang).or_default() += 1;
            }
            if manifests.len() < MAX_SAMPLE && manifest(&path) {
                manifests.push(relative(&root, &path));
            }
            if samples.len() < MAX_SAMPLE && lang.is_some() {
                samples.push(
                    json!({"path":relative(&root, &path),"language":lang,"bytes":metadata.len()}),
                );
            }
            let Some(regex) = lang.and_then(pattern) else {
                continue;
            };
            if max_symbols == 0 {
                continue;
            }
            if symbols.len() >= max_symbols
                || metadata.len() > MAX_SYMBOL_FILE_BYTES
                || metadata.len() as usize > MAX_SYMBOL_BYTES.saturating_sub(symbol_bytes)
            {
                symbol_limited = true;
                continue;
            }
            let limit = (MAX_SYMBOL_FILE_BYTES as usize).min(MAX_SYMBOL_BYTES - symbol_bytes);
            let raw = match read_source(paths, &root, &path, limit) {
                Ok(data) => data,
                Err(_) => {
                    symbol_errors += 1;
                    continue;
                }
            };
            symbol_bytes += raw.len();
            let text = match std::str::from_utf8(&raw) {
                Ok(text) if !text.contains('\0') => text.trim_start_matches('\u{feff}'),
                _ => {
                    symbol_errors += 1;
                    continue;
                }
            };
            symbol_files += 1;
            for (index, line) in text.lines().enumerate() {
                if symbols.len() >= max_symbols {
                    symbol_limited = true;
                    break;
                }
                if let Some(caps) = regex.captures(line) {
                    symbols.push(json!({"path":relative(&root,&path),"line":index+1,
                        "kind":caps.get(1).context("declaration kind")?.as_str(),
                        "name":caps.get(2).context("declaration name")?.as_str(),"language":lang}));
                }
            }
        }
        if scan_limited && visited >= max_entries {
            break;
        }
        children.sort_by(|a, b| b.0.cmp(&a.0));
        pending.extend(children);
    }
    manifests.sort();
    let mut value = json!({"root":root,"analysis_kind":"bounded_filesystem_and_lexical_declarations",
        "visited_entries":visited,"files":files,"directories":directories,"bytes":bytes,"languages":languages,
        "manifests":manifests,"file_samples":samples,"symbols":symbols,
        "symbol_files_read":symbol_files,"symbol_bytes_read":symbol_bytes,"symbol_read_errors":symbol_errors,
        "scan_truncated":scan_limited,"symbols_truncated":symbol_limited,"output_truncated":false,
        "skipped_generated":skipped_generated,"skipped_reparse":skipped_reparse,
        "skipped_denied":skipped_denied,"scan_errors":errors});
    let mut output_chars = value.to_string().chars().count();
    while output_chars > max_chars {
        let mut removed = false;
        for key in ["symbols", "file_samples", "manifests"] {
            if let Some(array) = value[key].as_array_mut()
                && !array.is_empty()
            {
                if let Some(item) = array.pop() {
                    output_chars = output_chars.saturating_sub(
                        item.to_string().chars().count() + usize::from(!array.is_empty()),
                    );
                }
                removed = true;
                break;
            }
        }
        if !removed {
            anyhow::bail!("project analysis summary exceeds max_chars");
        }
        value["output_truncated"] = json!(true);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PathRule;
    #[test]
    fn project_overview_bounds_and_policy() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-project-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("src"))?;
        fs::create_dir_all(root.join("target"))?;
        fs::create_dir_all(root.join("private"))?;
        fs::write(root.join("Cargo.toml"), "[package]\nname = 'fixture'")?;
        fs::write(
            root.join("src/lib.rs"),
            "pub struct Example;\npub async fn run() {}\n",
        )?;
        fs::write(
            root.join("src/main.py"),
            "class Example:\n    async def work(self): pass\n",
        )?;
        fs::write(root.join("target/generated.rs"), "fn generated() {}")?;
        fs::write(root.join("private/secret.py"), "def forbidden(): pass")?;
        let paths = Paths::new_with_rules(
            root.clone(),
            &root,
            root.join("state"),
            vec![PathRule {
                path: root.join("private"),
                read: false,
                write: false,
            }],
        );
        let opts = || Options {
            max_entries: 100,
            max_depth: 8,
            max_symbols: 100,
            max_chars: 10000,
            include_generated: false,
        };
        let result = inspect(&paths, root.to_str().unwrap(), opts())?;
        assert_eq!(result["languages"]["Rust"], 1);
        assert_eq!(result["languages"]["Python"], 1);
        assert_eq!(result["symbols"].as_array().unwrap().len(), 4);
        assert!(
            result["manifests"]
                .as_array()
                .unwrap()
                .contains(&json!("Cargo.toml"))
        );
        assert!(!result.to_string().contains("forbidden"));
        assert_eq!(result["skipped_denied"], 1);
        assert_eq!(result["skipped_generated"], 1);
        let small = inspect(
            &paths,
            root.to_str().unwrap(),
            Options {
                max_entries: 1,
                ..opts()
            },
        )?;
        assert_eq!(small["scan_truncated"], true);
        let limited = inspect(
            &paths,
            root.to_str().unwrap(),
            Options {
                max_symbols: 1,
                ..opts()
            },
        )?;
        assert_eq!(limited["symbols"].as_array().unwrap().len(), 1);
        assert_eq!(limited["symbols_truncated"], true);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
