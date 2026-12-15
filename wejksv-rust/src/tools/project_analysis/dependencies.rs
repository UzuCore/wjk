//! Static manifest declarations, not a dependency resolver or build evaluator.
//! No lockfile resolution, fetching, project script execution, or external
//! reference reads. Only link to manifest paths already found inside the scan.
use super::{Paths, path_within, read_source, relative};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const FILE_BYTES: usize = 256 * 1024;
const TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_EDGES: usize = 1000;

struct Edge {
    from: String,
    name: String,
    kind: String,
    requirement: Option<String>,
    source_type: &'static str,
    local: Option<PathBuf>,
    workspace_name: Option<String>,
    conditional: bool,
}
struct Graph {
    projects: Vec<Value>,
    edges: Vec<Edge>,
    errors: usize,
    bytes: usize,
    truncated: bool,
}
fn name(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.chars().count() > 160
        || value.contains("://")
        || !value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@' | '/' | '+'))
    {
        None
    } else {
        Some(value.to_string())
    }
}
fn requirement(value: &str) -> Option<String> {
    // Only version-like expressions, never remote URLs, local paths,
    // arbitrary environment substitutions, or registry credentials.
    let value = value.trim();
    if value.is_empty()
        || value.chars().count() > 128
        || !value.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '.' | '-'
                        | '_'
                        | '+'
                        | '*'
                        | '^'
                        | '~'
                        | '<'
                        | '>'
                        | '='
                        | '!'
                        | '|'
                        | ','
                        | ' '
                        | '['
                        | ']'
                        | '('
                        | ')'
                )
        })
        || !(value.bytes().any(|b| b.is_ascii_digit()) || matches!(value, "*" | "latest" | "next"))
    {
        None
    } else {
        Some(value.to_owned())
    }
}
fn relative_target(base: &Path, value: &str, suffix: Option<&str>) -> Option<PathBuf> {
    if value.len() > 4096
        || value.contains("://")
        || value.contains('$')
        || value.contains('%')
        || value.contains('\0')
    {
        return None;
    }
    let path = Path::new(value);
    if path.is_absolute()
        || path.components().any(|c| {
            matches!(
                c,
                std::path::Component::Prefix(_) | std::path::Component::RootDir
            )
        })
    {
        return None;
    }
    let path = base.join(path);
    Some(match suffix {
        Some(s) => path.join(s),
        None => path,
    })
}
impl Graph {
    fn project(&mut self, source: &str, ecosystem: &str, project_name: Option<&str>) {
        self.projects
            .push(json!({"manifest":source,"ecosystem":ecosystem,
            "name":project_name.and_then(name)}));
    }
    fn edge(
        &mut self,
        source: &str,
        dep: &str,
        kind: &str,
        req: Option<&str>,
        source_type: &'static str,
        local: Option<PathBuf>,
        workspace_name: Option<String>,
        conditional: bool,
    ) {
        let Some(dep) = name(dep) else {
            return;
        };
        if self.edges.len() >= MAX_EDGES {
            self.truncated = true;
            return;
        }
        self.edges.push(Edge {
            from: source.to_string(),
            name: dep,
            kind: kind.to_string(),
            requirement: req.and_then(requirement),
            source_type,
            local,
            workspace_name,
            conditional,
        });
    }
}
fn cargo_table(
    g: &mut Graph,
    source: &str,
    base: &Path,
    table: Option<&toml::Value>,
    kind: &str,
    conditional: bool,
) {
    if let Some(table) = table.and_then(toml::Value::as_table) {
        for (dep, entry) in table {
            let path = entry.get("path").and_then(toml::Value::as_str);
            let workspace = entry.get("workspace").and_then(toml::Value::as_bool) == Some(true);
            let source_type = if path.is_some() {
                "path"
            } else if entry.get("git").is_some() {
                "git"
            } else if workspace {
                "workspace"
            } else {
                "registry"
            };
            let req = entry
                .as_str()
                .or_else(|| entry.get("version").and_then(toml::Value::as_str));
            g.edge(
                source,
                dep,
                kind,
                req,
                source_type,
                path.and_then(|p| relative_target(base, p, Some("Cargo.toml"))),
                None,
                conditional,
            );
        }
    }
}
fn cargo(g: &mut Graph, source: &str, base: &Path, text: &str) -> bool {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return false;
    };
    g.project(
        source,
        "cargo",
        value
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str),
    );
    for (key, kind) in [
        ("dependencies", "runtime"),
        ("dev-dependencies", "development"),
        ("build-dependencies", "build"),
    ] {
        cargo_table(g, source, base, value.get(key), kind, false);
    }
    if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            for (key, kind) in [
                ("dependencies", "runtime"),
                ("dev-dependencies", "development"),
                ("build-dependencies", "build"),
            ] {
                cargo_table(g, source, base, target.get(key), kind, true);
            }
        }
    }
    cargo_table(
        g,
        source,
        base,
        value.get("workspace").and_then(|p| p.get("dependencies")),
        "workspace_declared",
        false,
    );
    true
}
fn npm(g: &mut Graph, source: &str, base: &Path, text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    if !value.is_object() {
        return false;
    }
    g.project(source, "npm", value["name"].as_str());
    for (key, kind) in [
        ("dependencies", "runtime"),
        ("devDependencies", "development"),
        ("peerDependencies", "peer"),
        ("optionalDependencies", "optional"),
    ] {
        let Some(deps) = value[key].as_object() else {
            continue;
        };
        for (dep, entry) in deps {
            let Some(spec) = entry.as_str() else {
                continue;
            };
            let local = spec
                .strip_prefix("file:")
                .or_else(|| spec.strip_prefix("link:"));
            let workspace = spec.strip_prefix("workspace:");
            let source_type = if local.is_some() {
                "path"
            } else if workspace.is_some() {
                "workspace"
            } else if spec.contains("://") || spec.starts_with("git+") || spec.starts_with("git@") {
                "remote"
            } else if requirement(spec).is_some() {
                "registry"
            } else {
                "other"
            };
            g.edge(
                source,
                dep,
                kind,
                workspace.or(Some(spec)),
                source_type,
                local.and_then(|p| relative_target(base, p, Some("package.json"))),
                workspace.map(|_| dep.to_owned()),
                false,
            );
        }
    }
    true
}
fn dotnet(g: &mut Graph, source: &str, base: &Path, text: &str) -> bool {
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 40_000,
        ..Default::default()
    };
    let Ok(doc) = roxmltree::Document::parse_with_options(text, options) else {
        return false;
    };
    if doc.root_element().tag_name().name() != "Project" {
        return false;
    }
    let file = Path::new(source).file_stem().and_then(|n| n.to_str());
    g.project(source, "dotnet", file);
    for node in doc.descendants().filter(|n| {
        n.is_element()
            && matches!(
                n.tag_name().name(),
                "PackageReference" | "PackageVersion" | "ProjectReference"
            )
    }) {
        let mut ancestors = node.ancestors();
        let conditional = ancestors
            .by_ref()
            .take(64)
            .any(|n| n.attribute("Condition").is_some())
            || ancestors.next().is_some();
        match node.tag_name().name() {
            "PackageReference" | "PackageVersion" => {
                let Some(dep) = node
                    .attribute("Include")
                    .or_else(|| node.attribute("Update"))
                else {
                    continue;
                };
                let req = node.attribute("Version").or_else(|| {
                    node.children()
                        .find(|n| n.has_tag_name("Version"))
                        .and_then(|n| n.text())
                });
                let kind = if node.tag_name().name() == "PackageVersion" {
                    "central_version"
                } else {
                    "runtime"
                };
                g.edge(source, dep, kind, req, "registry", None, None, conditional);
            }
            "ProjectReference" => {
                let Some(raw) = node.attribute("Include") else {
                    continue;
                };
                let portable = raw.replace('\\', "/");
                let dep = Path::new(&portable)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("project");
                g.edge(
                    source,
                    dep,
                    "project",
                    None,
                    "path",
                    relative_target(base, &portable, None),
                    None,
                    conditional,
                );
            }
            _ => {}
        }
    }
    true
}
fn pep(g: &mut Graph, source: &str, array: Option<&toml::Value>, kind: &str) {
    let Some(entries) = array.and_then(toml::Value::as_array) else {
        return;
    };
    for entry in entries.iter().filter_map(toml::Value::as_str) {
        let entry = entry.trim();
        let end = entry
            .char_indices()
            .find(|(_, c)| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'))
            .map(|(i, _)| i)
            .unwrap_or(entry.len());
        let dep = &entry[..end];
        let mut rest = entry[end..].trim_start();
        if let Some(extra) = rest.strip_prefix('[') {
            rest = extra
                .split_once(']')
                .map(|(_, r)| r.trim_start())
                .unwrap_or("");
        }
        let (spec, conditional) = rest
            .split_once(';')
            .map(|(s, _)| (s.trim(), true))
            .unwrap_or((rest, false));
        let remote = spec.starts_with('@');
        g.edge(
            source,
            dep,
            kind,
            if remote { None } else { Some(spec) },
            if remote { "remote" } else { "registry" },
            None,
            None,
            conditional,
        );
    }
}
fn python(g: &mut Graph, source: &str, text: &str) -> bool {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return false;
    };
    let project = value.get("project");
    g.project(
        source,
        "python",
        project
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str),
    );
    pep(
        g,
        source,
        project.and_then(|p| p.get("dependencies")),
        "runtime",
    );
    if let Some(groups) = project
        .and_then(|p| p.get("optional-dependencies"))
        .and_then(toml::Value::as_table)
    {
        for group in groups.values() {
            pep(g, source, Some(group), "optional");
        }
    }
    pep(
        g,
        source,
        value.get("build-system").and_then(|p| p.get("requires")),
        "build",
    );
    true
}
pub(super) fn inspect(
    paths: &Paths,
    root: &Path,
    manifests: &[String],
    manifest_limited: bool,
) -> Value {
    let mut g = Graph {
        projects: Vec::new(),
        edges: Vec::new(),
        errors: 0,
        bytes: 0,
        truncated: manifest_limited,
    };
    let mut indexed = BTreeMap::<PathBuf, String>::new();
    for source in manifests {
        let path = root.join(source);
        let file = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let ecosystem = match file.as_str() {
            "cargo.toml" => "cargo",
            "package.json" => "npm",
            "pyproject.toml" => "python",
            "directory.packages.props" => "dotnet",
            _ if file.ends_with(".csproj")
                || file.ends_with(".fsproj")
                || file.ends_with(".vbproj") =>
            {
                "dotnet"
            }
            _ => continue,
        };
        let limit = FILE_BYTES.min(TOTAL_BYTES.saturating_sub(g.bytes));
        if limit == 0 {
            g.truncated = true;
            break;
        }
        let Ok(raw) = read_source(paths, root, &path, limit) else {
            g.errors += 1;
            g.truncated = true;
            continue;
        };
        g.bytes += raw.len();
        let Ok(text) = std::str::from_utf8(raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw))
        else {
            g.errors += 1;
            continue;
        };
        if text.contains('\0') {
            g.errors += 1;
            continue;
        }
        let base = path.parent().unwrap_or(root);
        let valid = match ecosystem {
            "cargo" => cargo(&mut g, source, base, text),
            "npm" => npm(&mut g, source, base, text),
            "python" => python(&mut g, source, text),
            _ => dotnet(&mut g, source, base, text),
        };
        if valid {
            if let Ok(canonical) = path.canonicalize() {
                if path_within(&canonical, root) && paths.require_read(&canonical).is_ok() {
                    indexed.insert(canonical, source.clone());
                }
            }
        } else {
            g.errors += 1;
        }
    }
    let mut npm_names = BTreeMap::<String, Vec<String>>::new();
    for p in &g.projects {
        if p["ecosystem"] == "npm" {
            if let (Some(name), Some(manifest)) = (p["name"].as_str(), p["manifest"].as_str()) {
                npm_names
                    .entry(name.to_owned())
                    .or_default()
                    .push(manifest.to_owned());
            }
        }
    }
    let valid_manifests = g
        .projects
        .iter()
        .filter_map(|p| p["manifest"].as_str().map(str::to_string))
        .collect::<BTreeSet<_>>();
    let mut edges = Vec::with_capacity(g.edges.len());
    for edge in g.edges {
        // Normalize syntactically before probing filesystem, and only resolve
        // candidates equal to the already indexed manifests. Do not inspect an
        // arbitrary external or policy-denied path supplied by a manifest.
        let target = edge
            .local
            .as_ref()
            .and_then(|path| {
                use path_clean::PathClean;
                let clean = path.clean();
                if !path_within(&clean, root) || paths.require_read(&clean).is_err() {
                    return None;
                }
                indexed.get(&clean).cloned().or_else(|| {
                    let rel = relative(root, &clean);
                    if cfg!(windows) {
                        valid_manifests
                            .iter()
                            .find(|s| s.eq_ignore_ascii_case(&rel))
                            .cloned()
                    } else {
                        valid_manifests.get(&rel).cloned()
                    }
                })
            })
            .or_else(|| {
                edge.workspace_name
                    .as_ref()
                    .and_then(|name| npm_names.get(name))
                    .filter(|matches| matches.len() == 1)
                    .and_then(|matches| matches.first())
                    .cloned()
            });
        let link = if target.is_some() {
            "local_manifest_candidate"
        } else if matches!(edge.source_type, "path" | "workspace") {
            "unresolved_local"
        } else {
            "external_declaration"
        };
        edges.push(json!({"from":edge.from,"name":edge.name,"kind":edge.kind,"requirement":edge.requirement,
            "source_type":edge.source_type,"conditional":edge.conditional,"target_manifest":target,"resolution":link}));
    }
    edges.sort_by(|a, b| {
        a["from"]
            .as_str()
            .cmp(&b["from"].as_str())
            .then_with(|| a["kind"].as_str().cmp(&b["kind"].as_str()))
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    let local_edges = edges
        .iter()
        .filter(|e| e["target_manifest"].is_string())
        .count();
    json!({"kind":"static_manifest_declarations","projects":g.projects,"edges":edges,
        "project_count":g.projects.len(),"edge_count":edges.len(),"local_candidates":local_edges,
        "manifest_bytes_read":g.bytes,"read_or_parse_errors":g.errors,"truncated":g.truncated,
        "supported_ecosystems":["cargo","npm","dotnet","python"],
        "resolved_dependency_graph":false,"commands_executed":false,"network_used":false})
}
