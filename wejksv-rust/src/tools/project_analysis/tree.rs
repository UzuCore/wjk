//! Metadata listing pages. Digest protects the observed bounded listing,
//! not file content or an atomic filesystem snapshot.
use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::UNIX_EPOCH};

const MAX_TREE_PATH_BYTES: usize = 16 * 1024 * 1024;
const MAX_ONE_PATH_BYTES: usize = 8192;
#[derive(Clone)]
pub(super) struct Options {
    pub cursor: usize,
    pub max_rows: usize,
    pub expected: Option<String>,
}
#[derive(Serialize)]
struct Row {
    path: String,
    kind: &'static str,
    bytes: Option<u64>,
    modified_ns: Option<String>,
}
pub(super) struct Collector {
    rows: Vec<Row>,
    path_bytes: usize,
    pub limited: bool,
}
impl Collector {
    pub(super) fn new() -> Self {
        Self {
            rows: Vec::new(),
            path_bytes: 0,
            limited: false,
        }
    }
    pub(super) fn add(&mut self, root: &Path, path: &Path, metadata: &fs::Metadata) {
        let Some(path) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
            self.limited = true;
            return;
        };
        if path.len() > MAX_ONE_PATH_BYTES
            || self.path_bytes.saturating_add(path.len()) > MAX_TREE_PATH_BYTES
        {
            self.limited = true;
            return;
        }
        self.path_bytes += path.len();
        let is_dir = metadata.is_dir();
        self.rows.push(Row {
            path: path.replace('\\', "/"),
            kind: if is_dir { "directory" } else { "file" },
            bytes: if is_dir { None } else { Some(metadata.len()) },
            modified_ns: metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos().to_string()),
        });
    }
    pub(super) fn page(
        mut self,
        root: &Path,
        options: &Options,
        max_entries: usize,
        max_depth: usize,
        include_generated: bool,
        scan_incomplete: bool,
    ) -> Result<Value> {
        self.rows.sort_by(|a, b| a.path.cmp(&b.path));
        let incomplete = scan_incomplete || self.limited;
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(
            &json!({"root":root,"max_entries":max_entries,"max_depth":max_depth,
            "include_generated":include_generated,"incomplete":incomplete}),
        )?);
        for row in &self.rows {
            digest.update([0]);
            digest.update(serde_json::to_vec(row)?);
        }
        let digest = hex::encode(digest.finalize());
        if (options.cursor > 0 && options.expected.is_none())
            || options.expected.as_ref().is_some_and(|s| s != &digest)
        {
            return Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "project tree listing changed or cursor lacks expected_tree_sha256; restart from cursor zero",
            ));
        }
        let total = self.rows.len();
        if options.cursor > total {
            bail!("project tree cursor exceeds captured listing");
        }
        let page = self
            .rows
            .into_iter()
            .skip(options.cursor)
            .take(options.max_rows.clamp(1, 1000))
            .collect::<Vec<_>>();
        let next = options.cursor + page.len();
        Ok(
            json!({"entries":page,"cursor":options.cursor,"total":total,"returned":page.len(),
            "next_cursor":if next<total{Some(next)}else{None},"listing_sha256":digest,
            "scope_incomplete":incomplete,"digest_covers_content":false,"order":"relative_path_ascending",
            "live_metadata_not_atomic_snapshot":true}),
        )
    }
}
pub(super) fn trim_last(value: &mut Value) -> Option<usize> {
    let Some(tree) = value.get_mut("tree") else {
        return None;
    };
    let old_fields = tree["returned"].to_string().len() + tree["next_cursor"].to_string().len();
    let Some(entries) = tree["entries"].as_array_mut() else {
        return None;
    };
    // A page may not silently make no progress. Let the caller reject too
    // small an output budget instead of returning the same cursor forever.
    if entries.len() <= 1 {
        return None;
    }
    let removed = entries.pop()?.to_string().chars().count() + 1;
    let returned = entries.len();
    let cursor = tree["cursor"].as_u64().unwrap_or(0);
    let total = tree["total"].as_u64().unwrap_or(0);
    let next = cursor + returned as u64;
    tree["returned"] = json!(returned);
    tree["next_cursor"] = json!(if next < total { Some(next) } else { None });
    let new_fields = tree["returned"].to_string().len() + tree["next_cursor"].to_string().len();
    Some((removed + old_fields).saturating_sub(new_fields))
}
