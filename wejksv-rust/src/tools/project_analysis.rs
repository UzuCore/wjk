//! Bounded read-only project reconnaissance. Optional in-process concrete
//! syntax trees and static manifest declarations are not semantic resolution.
mod dependencies;
mod syntax;
mod tree;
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
    pub symbol_query: Option<String>,
    pub symbol_language: Option<String>,
    pub include_commands: bool,
    pub command_kind: Option<String>,
    pub syntax_symbols: bool,
    pub include_references: bool,
    pub max_references: usize,
    pub include_dependencies: bool,
    pub tree_cursor: Option<usize>,
    pub tree_max_rows: usize,
    pub expected_tree_sha256: Option<String>,
    pub view: View,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Overview,
    Map,
    Symbols,
    Profile,
    Commands,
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
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "pytest.ini"
            | "setup.cfg"
    ) || name.ends_with(".csproj")
        || name.ends_with(".fsproj")
        || name.ends_with(".vbproj")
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
pub(crate) fn read_source(
    paths: &Paths,
    root: &Path,
    path: &Path,
    limit: usize,
) -> Result<Vec<u8>> {
    paths.require_read(path)?;
    if is_reparse(&fs::symlink_metadata(path)?) || !path_within(&path.canonicalize()?, root) {
        bail!("project source escaped root or is a reparse point");
    }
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

// Report fixed, reviewable command candidates. Never execute repository scripts
// or interpolate script bodies, package names, or paths into a shell command.
pub(crate) fn detect_commands(
    paths: &Paths,
    root: &Path,
    manifests: &[String],
) -> (Vec<Value>, usize) {
    detect_commands_with(manifests, |path, limit| {
        read_source(paths, root, &root.join(path), limit)
    })
}

pub(crate) fn detect_commands_with(
    manifests: &[String],
    mut read_package: impl FnMut(&Path, usize) -> Result<Vec<u8>>,
) -> (Vec<Value>, usize) {
    let mut commands = BTreeMap::<(String, String, String), Value>::new();
    let mut errors = 0;
    let mut manifest_bytes = 0usize;
    for source in manifests {
        let path = Path::new(source);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let lower = name.to_ascii_lowercase();
        let parent = path.parent().unwrap_or(Path::new(""));
        let cwd = if parent.as_os_str().is_empty() {
            ".".to_string()
        } else {
            parent.to_string_lossy().replace('\\', "/")
        };
        let mut add = |kind: &str, command: &str, confidence: &str| {
            let key = (cwd.clone(), kind.to_string(), command.to_string());
            commands.entry(key).or_insert_with(|| {
                json!({
                    "cwd":cwd,"kind":kind,"command":command,"source":source,
                    "confidence":confidence,"requires_review":true
                })
            });
        };
        match lower.as_str() {
            "cargo.toml" => {
                add("test", "cargo test", "manifest");
                add("build", "cargo build", "manifest");
                add("check", "cargo check", "manifest");
                add("lint", "cargo clippy", "candidate");
            }
            "package.json" => {
                let limit =
                    (256 * 1024usize).min((2 * 1024 * 1024usize).saturating_sub(manifest_bytes));
                if limit == 0 {
                    errors += 1;
                    continue;
                }
                let raw = match read_package(path, limit) {
                    Ok(raw) => raw,
                    Err(_) => {
                        errors += 1;
                        continue;
                    }
                };
                manifest_bytes += raw.len();
                let value: Value = match serde_json::from_slice(
                    raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw),
                ) {
                    Ok(value) => value,
                    Err(_) => {
                        errors += 1;
                        continue;
                    }
                };
                let marker = |name: &str| {
                    let relative = parent.join(name).to_string_lossy().replace('\\', "/");
                    manifests.iter().any(|m| m.eq_ignore_ascii_case(&relative))
                };
                let manager = match value["packageManager"]
                    .as_str()
                    .and_then(|s| s.split_once('@').map(|(m, _)| m))
                {
                    Some(m @ ("npm" | "pnpm" | "yarn" | "bun")) => m,
                    _ if marker("pnpm-lock.yaml") => "pnpm",
                    _ if marker("yarn.lock") => "yarn",
                    _ if marker("bun.lock") || marker("bun.lockb") => "bun",
                    _ => "npm",
                };
                for (script, kind) in [
                    ("test", "test"),
                    ("build", "build"),
                    ("lint", "lint"),
                    ("typecheck", "check"),
                    ("check", "check"),
                ] {
                    if value["scripts"][script].is_string() {
                        add(kind, &format!("{manager} run {script}"), "declared_script");
                    }
                }
            }
            "go.mod" => {
                add("test", "go test ./...", "manifest");
                add("build", "go build ./...", "manifest");
                add("lint", "go vet ./...", "manifest");
            }
            "pyproject.toml" | "pytest.ini" | "setup.cfg" => {
                add("test", "python -m pytest -q", "candidate")
            }
            "pom.xml" => {
                add("test", "mvn test", "manifest");
                add("build", "mvn package -DskipTests", "manifest");
            }
            "build.gradle" | "build.gradle.kts" => {
                add("test", "gradle test", "manifest");
                add("build", "gradle build", "manifest");
            }
            _ if lower.ends_with(".sln")
                || lower.ends_with(".slnx")
                || lower.ends_with(".csproj")
                || lower.ends_with(".fsproj") =>
            {
                add("test", "dotnet test --nologo", "candidate");
                add("build", "dotnet build --nologo", "candidate");
            }
            _ => {}
        }
    }
    (commands.into_values().collect(), errors)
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
    let max_symbols = if matches!(options.view, View::Overview | View::Symbols) {
        options.max_symbols.min(500)
    } else {
        0
    };
    let use_syntax =
        options.syntax_symbols && matches!(options.view, View::Overview | View::Symbols);
    let include_refs = use_syntax && options.include_references;
    let max_refs = options.max_references.min(500);
    let mut syntax_engine = use_syntax.then(syntax::Engine::new);
    let mut references = Vec::new();
    let mut references_limited = false;
    let mut unsupported_syntax_files = 0usize;
    let mut tree = options.tree_cursor.map(|_| tree::Collector::new());
    let max_chars = options.max_chars.clamp(1000, 50000);
    let query = options.symbol_query.as_deref().unwrap_or("").to_lowercase();
    let language_filter = options.symbol_language.as_deref().unwrap_or("");
    let mut pending = vec![(root.clone(), 0usize)];
    let mut visited = 0usize;
    let mut files = 0usize;
    let mut directories = 0usize;
    let mut bytes = 0u64;
    let mut languages = BTreeMap::<&str, u64>::new();
    let mut manifests = Vec::new();
    let mut manifests_truncated = false;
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
                if let Some(tree) = tree.as_mut() {
                    tree.add(&root, &path, &metadata);
                }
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
            if let Some(tree) = tree.as_mut() {
                tree.add(&root, &path, &metadata);
            }
            bytes = bytes.saturating_add(metadata.len());
            let lang = language(&path);
            if let Some(lang) = lang {
                *languages.entry(lang).or_default() += 1;
            }
            if manifest(&path) {
                if manifests.len() < MAX_SAMPLE {
                    manifests.push(relative(&root, &path));
                } else {
                    manifests_truncated = true;
                }
            }
            if samples.len() < MAX_SAMPLE && lang.is_some() {
                samples.push(
                    json!({"path":relative(&root, &path),"language":lang,"bytes":metadata.len()}),
                );
            }
            if (max_symbols == 0 && !include_refs)
                || (!language_filter.is_empty()
                    && !lang.is_some_and(|l| l.eq_ignore_ascii_case(language_filter)))
            {
                continue;
            }
            let Some(lang) = lang else {
                continue;
            };
            let regex = if use_syntax {
                if !syntax::supported(lang) {
                    unsupported_syntax_files += 1;
                    continue;
                }
                None
            } else {
                let Some(regex) = pattern(lang) else {
                    continue;
                };
                Some(regex)
            };
            if (symbols.len() >= max_symbols && (!include_refs || references.len() >= max_refs))
                || syntax_engine
                    .as_ref()
                    .is_some_and(syntax::Engine::exhausted)
                || metadata.len() > MAX_SYMBOL_FILE_BYTES
                || metadata.len() as usize > MAX_SYMBOL_BYTES.saturating_sub(symbol_bytes)
            {
                symbol_limited = true;
                if include_refs {
                    references_limited = true;
                }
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
                Ok(text) if !text.contains('\0') => {
                    if use_syntax {
                        text
                    } else {
                        text.trim_start_matches('\u{feff}')
                    }
                }
                _ => {
                    symbol_errors += 1;
                    continue;
                }
            };
            symbol_files += 1;
            if let Some(engine) = syntax_engine.as_mut() {
                let rows = engine.scan(
                    lang,
                    &path,
                    &relative(&root, &path),
                    text,
                    &query,
                    max_symbols.saturating_sub(symbols.len()),
                    max_refs.saturating_sub(references.len()),
                    include_refs,
                );
                symbols.extend(rows.symbols);
                references.extend(rows.references);
                symbol_limited |= rows.symbols_limited || engine.limited;
                references_limited |= rows.references_limited || (include_refs && engine.limited);
                continue;
            }
            let regex = regex.expect("lexical scanner selected");
            for (index, line) in text.lines().enumerate() {
                if symbols.len() >= max_symbols {
                    symbol_limited = true;
                    break;
                }
                if let Some(caps) = regex.captures(line) {
                    let name = caps.get(2).context("declaration name")?.as_str();
                    if !query.is_empty() && !name.to_lowercase().contains(&query) {
                        continue;
                    }
                    symbols.push(json!({"path":relative(&root,&path),"line":index+1,
                        "kind":caps.get(1).context("declaration kind")?.as_str(),
                        "name":name,"language":lang}));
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
    let include_commands =
        options.include_commands || matches!(options.view, View::Profile | View::Commands);
    let (mut commands, command_read_errors) = if include_commands {
        detect_commands(paths, &root, &manifests)
    } else {
        (Vec::new(), 0)
    };
    if let Some(kind) = options.command_kind.as_deref() {
        commands.retain(|row| row["kind"].as_str() == Some(kind));
    }
    let mut value = json!({"root":root,"analysis_kind":if use_syntax{"bounded_filesystem_and_concrete_syntax"}else{"bounded_filesystem_and_lexical_declarations"},
        "visited_entries":visited,"files":files,"directories":directories,"bytes":bytes,"languages":languages,
        "manifests":manifests,"file_samples":samples,"symbols":symbols,
        "symbol_files_read":symbol_files,"symbol_bytes_read":symbol_bytes,"symbol_read_errors":symbol_errors,
        "scan_truncated":scan_limited,"symbols_truncated":symbol_limited,"output_truncated":false,
        "skipped_generated":skipped_generated,"skipped_reparse":skipped_reparse,
        "skipped_denied":skipped_denied,"scan_errors":errors,"manifests_truncated":manifests_truncated});
    if let Some(engine) = syntax_engine {
        value["syntax"] = json!({"supported_languages":["Rust","C#","Python","JavaScript","TypeScript"],
            "files_parsed":engine.parsed,"files_with_syntax_errors":engine.recovered,"parse_failures":engine.failed,
            "nodes_visited":engine.nodes,"unsupported_language_files":unsupported_syntax_files,
            "cache_hits":engine.cache_hits,"files_reparsed":engine.parsed.saturating_sub(engine.cache_hits),
            "truncated":engine.limited,"semantic_resolution":false,"language_server_started":false,
            "coordinates":"1-based lines and UTF-8 byte columns; 0-based end-exclusive file byte offsets"});
        if include_refs {
            value["references"] = json!(references);
            value["references_truncated"] = json!(references_limited);
        }
    }
    if options.include_dependencies {
        value["dependency_analysis"] = dependencies::inspect(
            paths,
            &root,
            &manifests,
            manifests_truncated || scan_limited,
        );
    }
    if let Some(tree) = tree {
        let page = tree.page(
            &root,
            &tree::Options {
                cursor: options.tree_cursor.unwrap_or(0),
                max_rows: options.tree_max_rows,
                expected: options.expected_tree_sha256.clone(),
            },
            max_entries,
            max_depth,
            options.include_generated,
            scan_limited || errors > 0,
        )?;
        value["tree"] = page;
    }
    if include_commands {
        value["commands"] = json!(commands);
        value["command_read_errors"] = json!(command_read_errors);
        value["commands_executed"] = json!(false);
        value["commands_are_candidates"] = json!(true);
    }
    if options.view != View::Overview {
        value["view"] = json!(match options.view {
            View::Map => "map",
            View::Symbols => "symbols",
            View::Profile => "profile",
            View::Commands => "commands",
            View::Overview => unreachable!(),
        });
        let object = value.as_object_mut().unwrap();
        if options.view != View::Map {
            object.remove("file_samples");
        }
        if options.view != View::Symbols {
            object.remove("symbols");
        }
        if options.view == View::Symbols {
            object.remove("manifests");
        }
        if options.view == View::Commands {
            for key in [
                "manifests",
                "languages",
                "files",
                "directories",
                "bytes",
                "symbol_files_read",
                "symbol_bytes_read",
                "symbol_read_errors",
                "symbols_truncated",
            ] {
                object.remove(key);
            }
        }
    }
    value["truncated"] = json!(
        scan_limited
            || symbol_limited
            || manifests_truncated
            || references_limited
            || value["dependency_analysis"]["truncated"] == true
            || value["tree"]["scope_incomplete"] == true
    );
    let mut output_chars = value.to_string().chars().count();
    if output_chars > max_chars {
        value["output_truncated"] = json!(true);
        value["truncated"] = json!(true);
        output_chars = value.to_string().chars().count();
    }
    loop {
        if output_chars <= max_chars {
            // Verify the exact serialized budget at the boundary. This
            // accounts for changes to boolean fields and numeric counters.
            output_chars = value.to_string().chars().count();
            if output_chars <= max_chars {
                break;
            }
        }
        let mut removed = false;
        for key in [
            "file_samples",
            "references",
            "symbols",
            "manifests",
            "commands",
        ] {
            if let Some(array) = value.get_mut(key).and_then(Value::as_array_mut)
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
            for key in ["edges", "projects"] {
                if let Some(array) = value
                    .get_mut("dependency_analysis")
                    .and_then(|graph| graph.get_mut(key))
                    .and_then(Value::as_array_mut)
                    && let Some(item) = array.pop()
                {
                    output_chars = output_chars.saturating_sub(
                        item.to_string().chars().count() + usize::from(!array.is_empty()),
                    );
                    value["dependency_analysis"]["truncated"] = json!(true);
                    removed = true;
                    break;
                }
            }
        }
        if !removed && let Some(delta) = tree::trim_last(&mut value) {
            output_chars = output_chars.saturating_sub(delta);
            removed = true;
        }
        if !removed {
            anyhow::bail!("project analysis summary exceeds max_chars");
        }
        value["output_truncated"] = json!(true);
        value["truncated"] = json!(true);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PathRule;
    #[test]
    fn syntax_dependencies_tree_policy_and_page_drift() -> Result<()> {
        let temp = std::env::temp_dir().join(format!("webjk-structure-{}", uuid::Uuid::new_v4()));
        let root = temp.join("project");
        for directory in [
            "src",
            "rustlib/src",
            "web",
            "shared",
            "dotnet",
            "private",
            "target",
            "python",
        ] {
            fs::create_dir_all(root.join(directory))?;
        }
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='fixture'\nversion='1.0.0'\n[dependencies]\nlocal={path='rustlib'}\nremote={git='https://SECRET_FIXTURE@example.invalid/repo'}\n[target.'cfg(windows)'.dependencies]\nwin='1'\n",
        )?;
        fs::write(
            root.join("rustlib/Cargo.toml"),
            "[package]\nname='local'\nversion='0.1.0'\n",
        )?;
        fs::write(
            root.join("src/lib.rs"),
            "struct Worker;\nimpl Worker {\n pub\n async fn run(&self) { helper(); }\n}\n/*\nfn fake() {}\n*/\n",
        )?;
        fs::write(
            root.join("web/package.json"),
            r#"{"name":"web","dependencies":{"shared":"workspace:*","local":"file:../shared","outside":"file:../../outside","remote":"https://SECRET_FIXTURE@example.invalid/x"},"scripts":{"test":"DO_NOT_EXECUTE"}}"#,
        )?;
        fs::write(
            root.join("shared/package.json"),
            r#"{"name":"shared","version":"1.0.0"}"#,
        )?;
        fs::write(
            root.join("web/main.tsx"),
            "export class Worker { run(){ helper(); return <div/>; } }",
        )?;
        fs::write(
            root.join("dotnet/App.csproj"),
            r#"<Project><ItemGroup><ProjectReference Include="Core.csproj"/><PackageReference Include="Example" Version="1.2.3"/></ItemGroup></Project>"#,
        )?;
        fs::write(root.join("dotnet/Core.csproj"), "<Project/>")?;
        fs::write(
            root.join("dotnet/App.cs"),
            "namespace Demo; class Worker { public void Run() { Helper(); } }",
        )?;
        fs::write(
            root.join("python/pyproject.toml"),
            "[project]\nname='python-fixture'\ndependencies=['requests>=2.0','pkg @ https://SECRET_FIXTURE@example.invalid/pkg']\n",
        )?;
        fs::write(
            root.join("python/main.py"),
            "class Worker:\n    def run(self):\n        helper()\n",
        )?;
        fs::write(root.join("private/hidden.rs"), "fn SECRET_FIXTURE() {}")?;
        fs::write(
            root.join("private/package.json"),
            r#"{"name":"SECRET_FIXTURE"}"#,
        )?;
        fs::write(
            root.join("target/generated.rs"),
            "fn generated_fixture() {}",
        )?;
        let paths = Paths::new_with_rules(
            root.clone(),
            &root,
            temp.join("state"),
            vec![PathRule {
                path: root.join("private"),
                read: false,
                write: false,
            }],
        );
        let options = || Options {
            max_entries: 1000,
            max_depth: 8,
            max_symbols: 100,
            max_chars: 50000,
            include_generated: false,
            symbol_query: None,
            symbol_language: None,
            include_commands: true,
            command_kind: None,
            syntax_symbols: true,
            include_references: true,
            max_references: 100,
            include_dependencies: true,
            tree_cursor: Some(0),
            tree_max_rows: 3,
            expected_tree_sha256: None,
            view: View::Overview,
        };
        let result = inspect(&paths, root.to_str().unwrap(), options())?;
        assert_eq!(result["syntax"]["semantic_resolution"], false);
        assert_eq!(result["syntax"]["files_parsed"], 4);
        assert!(
            result["symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == "run"
                    && s["language"] == "Rust"
                    && s["scope"] == json!(["Worker"]))
        );
        assert!(
            result["symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == "Run" && s["language"] == "C#")
        );
        assert!(
            result["references"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == "helper")
        );
        assert!(!result.to_string().contains("SECRET_FIXTURE"), "{result}");
        assert!(!result.to_string().contains("DO_NOT_EXECUTE"));
        assert!(!result.to_string().contains("generated_fixture"));
        assert!(
            !result["symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == "fake")
        );
        let graph = &result["dependency_analysis"];
        assert_eq!(graph["project_count"], 7);
        let edges = graph["edges"].as_array().unwrap();
        for (name, target) in [
            ("local", "rustlib/Cargo.toml"),
            ("shared", "shared/package.json"),
            ("local", "shared/package.json"),
            ("Core", "dotnet/Core.csproj"),
        ] {
            assert!(
                edges
                    .iter()
                    .any(|e| e["name"] == name && e["target_manifest"] == target),
                "{name} -> {target}: {graph}"
            );
        }
        assert!(
            edges
                .iter()
                .any(|e| e["name"] == "outside" && e["target_manifest"].is_null())
        );
        assert!(
            edges
                .iter()
                .any(|e| e["name"] == "win" && e["conditional"] == true)
        );
        let digest = result["tree"]["listing_sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        let next = result["tree"]["next_cursor"].as_u64().unwrap() as usize;
        let next_page = inspect(
            &paths,
            root.to_str().unwrap(),
            Options {
                view: View::Map,
                tree_cursor: Some(next),
                expected_tree_sha256: Some(digest.clone()),
                include_dependencies: false,
                ..options()
            },
        )?;
        assert_eq!(next_page["tree"]["listing_sha256"], digest);
        assert_eq!(next_page["tree"]["cursor"], next);
        assert_ne!(
            next_page["tree"]["entries"][0]["path"],
            result["tree"]["entries"][0]["path"]
        );
        fs::write(root.join("added.txt"), "new")?;
        assert!(
            inspect(
                &paths,
                root.to_str().unwrap(),
                Options {
                    view: View::Map,
                    tree_cursor: Some(next),
                    expected_tree_sha256: Some(digest),
                    ..options()
                }
            )
            .is_err()
        );
        let tiny = inspect(
            &paths,
            root.to_str().unwrap(),
            Options {
                view: View::Map,
                max_chars: 1600,
                tree_max_rows: 1000,
                include_dependencies: false,
                ..options()
            },
        )?;
        assert!(tiny.to_string().chars().count() <= 1600);
        assert!(tiny["tree"]["returned"].as_u64().unwrap() > 0);
        assert_eq!(tiny["tree"]["next_cursor"], tiny["tree"]["returned"]);
        fs::remove_dir_all(temp)?;
        Ok(())
    }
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
        fs::create_dir_all(root.join("web"))?;
        fs::write(
            root.join("web/package.json"),
            r#"{"scripts":{"test":"DO_NOT_EXECUTE","build":"build","custom":"secret"}}"#,
        )?;
        fs::write(root.join("web/pnpm-lock.yaml"), "lockfileVersion: '9.0'")?;
        fs::write(
            root.join("private/package.json"),
            r#"{"scripts":{"lint":"forbidden"}}"#,
        )?;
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
            symbol_query: None,
            symbol_language: None,
            include_commands: false,
            command_kind: None,
            syntax_symbols: false,
            include_references: false,
            max_references: 100,
            include_dependencies: false,
            tree_cursor: None,
            tree_max_rows: 100,
            expected_tree_sha256: None,
            view: View::Overview,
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
        let filtered = inspect(
            &paths,
            root.to_str().unwrap(),
            Options {
                symbol_query: Some("RUN".into()),
                symbol_language: Some("Rust".into()),
                view: View::Symbols,
                ..opts()
            },
        )?;
        assert_eq!(filtered["symbols"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["symbols"][0]["name"], "run");
        let commands = inspect(
            &paths,
            root.to_str().unwrap(),
            Options {
                view: View::Commands,
                command_kind: Some("test".into()),
                ..opts()
            },
        )?;
        assert_eq!(commands["commands_executed"], false);
        assert_eq!(commands["commands"].as_array().unwrap().len(), 2);
        assert!(
            commands["commands"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["command"] == "pnpm run test" && v["cwd"] == "web")
        );
        assert!(!commands.to_string().contains("DO_NOT_EXECUTE"));
        let map = inspect(
            &paths,
            root.to_str().unwrap(),
            Options {
                view: View::Map,
                max_chars: 1000,
                ..opts()
            },
        )?;
        assert!(map.to_string().chars().count() <= 1000);
        assert!(map.get("symbols").is_none());
        assert_eq!(map["symbol_files_read"], 0);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
