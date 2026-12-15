//! Bounded in-process concrete syntax trees. No language server, compiler,
//! project script, build step or semantic resolution is invoked.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    ops::ControlFlow,
    path::Path,
    sync::OnceLock,
    time::{Duration, Instant},
};
use tree_sitter::{Node, ParseOptions, Parser};

const FILE_TIME: Duration = Duration::from_millis(350);
const TOTAL_TIME: Duration = Duration::from_secs(5);
const FILE_NODES: usize = 150_000;
const TOTAL_NODES: usize = 600_000;
const CACHE_BYTES: usize = 4 * 1024 * 1024;
const CACHE_ENTRIES: usize = 128;
const CACHE_TTL: Duration = Duration::from_secs(300);
struct Cached {
    key: String,
    payload: Vec<u8>,
    nodes: usize,
    recovered: usize,
    created: Instant,
}
#[derive(Default)]
struct Cache {
    rows: VecDeque<Cached>,
    bytes: usize,
}
static CACHE: OnceLock<parking_lot::Mutex<Cache>> = OnceLock::new();
fn cache() -> &'static parking_lot::Mutex<Cache> {
    CACHE.get_or_init(Default::default)
}
impl Cache {
    fn prune(&mut self) {
        self.rows.retain(|r| r.created.elapsed() <= CACHE_TTL);
        self.bytes = self.rows.iter().map(|r| r.payload.len()).sum();
    }
    fn get(&mut self, key: &str, remaining: usize) -> Option<(Rows, usize, usize)> {
        self.prune();
        let index = self
            .rows
            .iter()
            .position(|r| r.key == key && r.nodes <= remaining)?;
        let row = self.rows.remove(index)?;
        let result = serde_json::from_slice(&row.payload)
            .ok()
            .map(|payload| (payload, row.nodes, row.recovered));
        self.rows.push_back(row);
        result
    }
    fn insert(&mut self, row: Cached) {
        self.prune();
        if let Some(index) = self.rows.iter().position(|r| r.key == row.key) {
            if let Some(old) = self.rows.remove(index) {
                self.bytes = self.bytes.saturating_sub(old.payload.len());
            }
        }
        while self.rows.len() >= CACHE_ENTRIES
            || self.bytes.saturating_add(row.payload.len()) > CACHE_BYTES
        {
            let Some(old) = self.rows.pop_front() else {
                return;
            };
            self.bytes = self.bytes.saturating_sub(old.payload.len());
        }
        self.bytes += row.payload.len();
        self.rows.push_back(row);
    }
}

pub(super) struct Engine {
    parser: Parser,
    started: Instant,
    pub nodes: usize,
    pub parsed: usize,
    pub recovered: usize,
    pub failed: usize,
    pub limited: bool,
    pub cache_hits: usize,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Rows {
    pub symbols: Vec<Value>,
    pub references: Vec<Value>,
    pub symbols_limited: bool,
    pub references_limited: bool,
}

fn grammar(language: &str, path: &Path) -> Option<tree_sitter::Language> {
    Some(match language {
        "Rust" => tree_sitter_rust::LANGUAGE.into(),
        "C#" => tree_sitter_c_sharp::LANGUAGE.into(),
        "Python" => tree_sitter_python::LANGUAGE.into(),
        "JavaScript" => tree_sitter_javascript::LANGUAGE.into(),
        "TypeScript"
            if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("tsx")) =>
        {
            tree_sitter_typescript::LANGUAGE_TSX.into()
        }
        "TypeScript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        _ => return None,
    })
}
pub(super) fn supported(language: &str) -> bool {
    matches!(
        language,
        "Rust" | "C#" | "Python" | "JavaScript" | "TypeScript"
    )
}
fn bounded_name(node: Node<'_>, text: &str) -> Option<String> {
    if node.is_error()
        || node.is_missing()
        || node.has_error()
        || node.end_byte().saturating_sub(node.start_byte()) > 256
    {
        return None;
    }
    let raw = text.get(node.byte_range())?.trim();
    // Names and path-like syntax only. Never expose a string expression,
    // interpolated argument, credential-bearing URL or arbitrary source body.
    let value = if node.kind() == "string" || node.kind() == "string_literal" {
        raw.strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))?
    } else {
        raw
    };
    if value.is_empty()
        || value.chars().count() > 128
        || value.contains("://")
        || value.contains('@') && value.contains(':')
        || !value.chars().all(|c| {
            c.is_alphanumeric()
                || matches!(
                    c,
                    '_' | '$'
                        | '.'
                        | '#'
                        | '@'
                        | ':'
                        | '/'
                        | '\\'
                        | '-'
                        | '!'
                        | '?'
                        | '<'
                        | '>'
                        | ','
                        | ' '
                        | '*'
                        | '{'
                        | '}'
                        | '&'
                        | '['
                        | ']'
                )
        })
    {
        return None;
    }
    Some(value.to_owned())
}
fn declaration<'a>(lang: &str, node: Node<'a>) -> Option<(&'static str, Node<'a>)> {
    let k = node.kind();
    let kind = match lang {
        "Rust" => match k {
            "function_item" | "function_signature_item" => "fn",
            "struct_item" => "struct",
            "enum_item" => "enum",
            "trait_item" => "trait",
            "type_item" => "type",
            "mod_item" => "mod",
            "const_item" => "const",
            "static_item" => "static",
            "union_item" => "union",
            "macro_definition" => "macro",
            _ => return None,
        },
        "Python" => match k {
            "function_definition" => "def",
            "class_definition" => "class",
            _ => return None,
        },
        "C#" => match k {
            "class_declaration" => "class",
            "struct_declaration" => "struct",
            "interface_declaration" => "interface",
            "enum_declaration" => "enum",
            "record_declaration" => "record",
            "method_declaration" | "local_function_statement" => "method",
            "constructor_declaration" => "constructor",
            "property_declaration" => "property",
            "event_declaration" => "event",
            "delegate_declaration" => "delegate",
            "namespace_declaration" | "file_scoped_namespace_declaration" => "namespace",
            "variable_declarator"
                if node.parent().and_then(|p| p.parent()).is_some_and(|p| {
                    matches!(p.kind(), "field_declaration" | "event_field_declaration")
                }) =>
            {
                "field"
            }
            _ => return None,
        },
        "JavaScript" | "TypeScript" => match k {
            "function_declaration" | "generator_function_declaration" | "function_signature" => {
                "function"
            }
            "class_declaration" | "abstract_class_declaration" => "class",
            "interface_declaration" => "interface",
            "type_alias_declaration" => "type",
            "enum_declaration" => "enum",
            "internal_module" => "namespace",
            "method_definition" | "method_signature" | "abstract_method_signature" => "method",
            "public_field_definition" | "field_definition" => "field",
            "variable_declarator"
                if node.child_by_field_name("value").is_some_and(|v| {
                    matches!(
                        v.kind(),
                        "arrow_function" | "function_expression" | "generator_function" | "class"
                    )
                }) =>
            {
                "function"
            }
            _ => return None,
        },
        _ => return None,
    };
    let name = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("property"))?;
    if !matches!(
        name.kind(),
        "identifier"
            | "type_identifier"
            | "property_identifier"
            | "private_property_identifier"
            | "qualified_name"
            | "generic_name"
            | "nested_identifier"
            | "namespace_name"
            | "dotted_name"
    ) {
        return None;
    }
    Some((kind, name))
}

fn scope(lang: &str, node: Node<'_>, text: &str, file_namespace: Option<&str>) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = node.parent();
    for _ in 0..64 {
        let Some(parent) = current else {
            break;
        };
        if let Some((_, name)) = declaration(lang, parent) {
            if let Some(name) = bounded_name(name, text) {
                parts.push(name);
            }
        } else if lang == "Rust" && parent.kind() == "impl_item" {
            if let Some(name) = parent
                .child_by_field_name("type")
                .and_then(|n| bounded_name(n, text))
            {
                parts.push(name);
            }
        }
        if parts.len() >= 8 {
            break;
        }
        current = parent.parent();
    }
    parts.reverse();
    if let Some(ns) = file_namespace {
        if parts.first().is_none_or(|p| p != ns) {
            parts.insert(0, ns.to_string());
        }
    }
    parts
}
fn span(node: Node<'_>) -> Value {
    let start = node.start_position();
    let end = node.end_position();
    json!({"line":start.row+1,"column_byte":start.column+1,"end_line":end.row+1,"end_column_byte":end.column+1,
        "start_byte":node.start_byte(),"end_byte":node.end_byte()})
}
fn reference_nodes<'a>(lang: &str, node: Node<'a>) -> Vec<(&'static str, Node<'a>)> {
    let k = node.kind();
    let one = |kind, field| {
        node.child_by_field_name(field)
            .map(|n| vec![(kind, n)])
            .unwrap_or_default()
    };
    match (lang, k) {
        ("Rust", "use_declaration") => one("import", "argument"),
        ("Rust", "mod_item") if node.child_by_field_name("body").is_none() => one("module", "name"),
        ("Rust", "macro_invocation") => one("macro", "macro"),
        ("Rust" | "JavaScript" | "TypeScript", "call_expression")
        | ("C#", "invocation_expression") => one("call", "function"),
        ("Python", "call") => one("call", "function"),
        ("Python", "import_from_statement") => one("import", "module_name"),
        ("Python", "import_statement") => {
            let mut cursor = node.walk();
            node.children_by_field_name("name", &mut cursor)
                .take(64)
                .filter_map(|n| {
                    if n.kind() == "aliased_import" {
                        n.child_by_field_name("name")
                    } else {
                        Some(n)
                    }
                })
                .map(|n| ("import", n))
                .collect()
        }
        ("C#", "using_directive") => {
            // A using alias is not the imported namespace; take the last
            // named child (the actual qualified name or type).
            let mut cursor = node.walk();
            node.named_children(&mut cursor)
                .filter(|n| n.kind() != "comment")
                .last()
                .map(|n| vec![("import", n)])
                .unwrap_or_default()
        }
        ("JavaScript" | "TypeScript", "import_statement" | "export_statement") => {
            one("import", "source")
        }
        ("JavaScript" | "TypeScript", "new_expression") => one("construct", "constructor"),
        _ => Vec::new(),
    }
}
impl Engine {
    pub(super) fn new() -> Self {
        Self {
            parser: Parser::new(),
            started: Instant::now(),
            nodes: 0,
            parsed: 0,
            recovered: 0,
            failed: 0,
            limited: false,
            cache_hits: 0,
        }
    }
    pub(super) fn exhausted(&self) -> bool {
        self.nodes >= TOTAL_NODES || self.started.elapsed() >= TOTAL_TIME
    }
    pub(super) fn scan(
        &mut self,
        lang: &str,
        path: &Path,
        relative: &str,
        text: &str,
        query: &str,
        max_symbols: usize,
        max_refs: usize,
        include_refs: bool,
    ) -> Rows {
        // Read and validate the actual source file before consulting this
        // cache. Never infer unchanged contents from mtime/size.
        let key = crate::storage::sha256(
            &serde_json::to_vec(&json!([
                lang,
                path.to_string_lossy(),
                relative,
                crate::storage::sha256(text.as_bytes()),
                query,
                max_symbols,
                max_refs,
                include_refs
            ]))
            .expect("serializable syntax cache key"),
        );
        if !self.exhausted()
            && let Some((rows, nodes, recovered)) = cache()
                .lock()
                .get(&key, TOTAL_NODES.saturating_sub(self.nodes))
        {
            self.nodes += nodes;
            self.parsed += 1;
            self.recovered += recovered;
            self.cache_hits += 1;
            return rows;
        }
        let (nodes, parsed, recovered) = (self.nodes, self.parsed, self.recovered);
        let rows = self.scan_uncached(
            lang,
            path,
            relative,
            text,
            query,
            max_symbols,
            max_refs,
            include_refs,
        );
        if !self.limited
            && self.parsed == parsed + 1
            && let Ok(Some(payload)) = crate::storage::bounded_json(&rows, 128 * 1024)
        {
            cache().lock().insert(Cached {
                key,
                payload,
                nodes: self.nodes - nodes,
                recovered: self.recovered - recovered,
                created: Instant::now(),
            });
        }
        rows
    }
    fn scan_uncached(
        &mut self,
        lang: &str,
        path: &Path,
        relative: &str,
        text: &str,
        query: &str,
        max_symbols: usize,
        max_refs: usize,
        include_refs: bool,
    ) -> Rows {
        let mut out = Rows {
            symbols: Vec::new(),
            references: Vec::new(),
            symbols_limited: false,
            references_limited: false,
        };
        if self.exhausted() {
            self.limited = true;
            return out;
        }
        let Some(grammar) = grammar(lang, path) else {
            return out;
        };
        if self.parser.set_language(&grammar).is_err() {
            self.failed += 1;
            return out;
        }
        self.parser.reset();
        let start = Instant::now();
        let mut check = |_: &tree_sitter::ParseState| {
            if start.elapsed() >= FILE_TIME || self.started.elapsed() >= TOTAL_TIME {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let tree = self.parser.parse_with_options(
            &mut |offset, _| text.as_bytes().get(offset..).unwrap_or_default(),
            None,
            Some(ParseOptions::new().progress_callback(&mut check)),
        );
        let Some(tree) = tree else {
            self.failed += 1;
            self.limited = true;
            self.parser.reset();
            return out;
        };
        self.parsed += 1;
        let root = tree.root_node();
        let recovered = root.has_error();
        if recovered {
            self.recovered += 1;
        }
        let file_namespace = if lang == "C#" {
            let mut c = root.walk();
            root.named_children(&mut c)
                .find(|n| n.kind() == "file_scoped_namespace_declaration")
                .and_then(|n| n.child_by_field_name("name"))
                .and_then(|n| bounded_name(n, text))
        } else {
            None
        };
        let mut cursor = root.walk();
        let mut file_nodes = 0usize;
        loop {
            if file_nodes >= FILE_NODES || self.exhausted() || start.elapsed() >= FILE_TIME {
                self.limited = true;
                break;
            }
            file_nodes += 1;
            self.nodes += 1;
            let node = cursor.node();
            let skip = matches!(
                node.kind(),
                "comment"
                    | "line_comment"
                    | "block_comment"
                    | "string"
                    | "string_literal"
                    | "raw_string_literal"
                    | "template_string"
                    | "interpolated_string_expression"
            );
            if node.is_named() && !node.is_error() && !node.is_missing() {
                if let Some((kind, name_node)) = declaration(lang, node) {
                    if let Some(name) = bounded_name(name_node, text)
                        && (query.is_empty() || name.to_lowercase().contains(query))
                    {
                        if out.symbols.len() < max_symbols {
                            let mut row = span(name_node);
                            row["path"] = json!(relative);
                            row["name"] = json!(name);
                            row["kind"] = json!(kind);
                            row["language"] = json!(lang);
                            row["declaration_span"] = span(node);
                            row["scope"] =
                                json!(scope(lang, node, text, file_namespace.as_deref()));
                            row["source"] = json!("syntax");
                            row["file_has_syntax_errors"] = json!(recovered);
                            out.symbols.push(row);
                        } else {
                            out.symbols_limited = true;
                        }
                    }
                }
                if include_refs {
                    for (kind, target) in reference_nodes(lang, node) {
                        if let Some(name) = bounded_name(target, text)
                            && (query.is_empty() || name.to_lowercase().contains(query))
                        {
                            if out.references.len() < max_refs {
                                let mut row = span(target);
                                row["path"] = json!(relative);
                                row["name"] = json!(name);
                                row["kind"] = json!(kind);
                                row["language"] = json!(lang);
                                row["scope"] =
                                    json!(scope(lang, node, text, file_namespace.as_deref()));
                                row["resolution"] = json!("unresolved_syntax_candidate");
                                row["file_has_syntax_errors"] = json!(recovered);
                                out.references.push(row);
                            } else {
                                out.references_limited = true;
                            }
                        }
                    }
                }
            }
            if !skip && cursor.goto_first_child() {
                continue;
            }
            loop {
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return out;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_requires_exact_source_and_options() {
        let path = Path::new("unique-cache-fixture.rs");
        let mut a = Engine::new();
        let first = a.scan(
            "Rust",
            path,
            "unique-cache-fixture.rs",
            "fn before() {}",
            "",
            10,
            0,
            false,
        );
        assert_eq!(first.symbols[0]["name"], "before");
        let mut b = Engine::new();
        let repeated = b.scan(
            "Rust",
            path,
            "unique-cache-fixture.rs",
            "fn before() {}",
            "",
            10,
            0,
            false,
        );
        assert_eq!(b.cache_hits, 1);
        assert_eq!(repeated.symbols, first.symbols);
        let mut c = Engine::new();
        let changed = c.scan(
            "Rust",
            path,
            "unique-cache-fixture.rs",
            "fn after_() {}",
            "",
            10,
            0,
            false,
        );
        assert_eq!(c.cache_hits, 0);
        assert_eq!(changed.symbols[0]["name"], "after_");
    }
    #[test]
    fn syntax_declarations_multiline_scopes_and_references() {
        let fixtures = [
            (
                "Rust",
                "lib.rs",
                "// fn fake() {}\nstruct Worker;\nimpl Worker {\n pub\n async fn run(&self) { helper(); }\n}\nuse std::io;\n",
                "run",
                "Worker",
                "helper",
            ),
            (
                "C#",
                "app.cs",
                "// class Fake {}\nnamespace Demo;\nclass Worker { public int Run() { return Helper(); } }",
                "Run",
                "Worker",
                "Helper",
            ),
            (
                "Python",
                "app.py",
                "# def fake(): pass\nclass Worker:\n    async def run(self):\n        helper()\n",
                "run",
                "Worker",
                "helper",
            ),
            (
                "JavaScript",
                "app.js",
                "// function fake(){}\nclass Worker { run(){ helper(); } }\nimport x from './mod.js';",
                "run",
                "Worker",
                "helper",
            ),
            (
                "TypeScript",
                "app.tsx",
                "// function fake(){}\nclass Worker { run(): JSX.Element { helper(); return <div/>; } }",
                "run",
                "Worker",
                "helper",
            ),
        ];
        for (lang, path, text, name, parent, call) in fixtures {
            let mut engine = Engine::new();
            let rows = engine.scan(lang, Path::new(path), path, text, "", 100, 100, true);
            let item = rows
                .symbols
                .iter()
                .find(|r| r["name"] == name)
                .unwrap_or_else(|| panic!("{lang}: {:?}", rows.symbols));
            assert!(
                item["scope"].as_array().unwrap().contains(&json!(parent)),
                "{item}"
            );
            assert!(
                rows.references.iter().any(|r| r["name"] == call),
                "{lang}: {:?}",
                rows.references
            );
            assert!(
                rows.symbols
                    .iter()
                    .all(|r| r["name"].as_str().unwrap().to_lowercase() != "fake")
            );
            assert_eq!(engine.failed, 0);
        }
    }
}
