//! Bounded, read-only text extraction from OOXML and plain-text documents.
//! ZIP parts are read in memory, never extracted; relationships are not
//! followed outside the package, formulas/macros/scripts are never executed.
use super::{Paths, is_reparse};
use crate::tool_error::{ToolErrorKind, user};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
};
use zip::ZipArchive;

const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;
const MAX_PLAIN: u64 = 8 * 1024 * 1024;
const MAX_PART: usize = 2 * 1024 * 1024;
const MAX_EXPANDED: usize = 16 * 1024 * 1024;
const MAX_PARTS: usize = 4096;
const MAX_UNITS: usize = 10000;
const MAX_UNIT_CHARS: usize = 16000;
fn invalid(message: &str) -> anyhow::Error {
    user(ToolErrorKind::InvalidInput, message)
}
struct Unit {
    kind: &'static str,
    label: String,
    text: String,
    truncated: bool,
}
#[derive(Default)]
struct Units {
    rows: Vec<Unit>,
    truncated: bool,
    chars: usize,
}
impl Units {
    fn full(&self) -> bool {
        self.rows.len() >= MAX_UNITS || self.chars >= 2 * 1024 * 1024
    }
    fn add(&mut self, kind: &'static str, label: String, text: String) {
        if self.full() {
            self.truncated = true;
            return;
        }
        let cap = MAX_UNIT_CHARS.min(2 * 1024 * 1024 - self.chars);
        let mut chars = text.chars();
        let text = chars.by_ref().take(cap).collect::<String>();
        let truncated = chars.next().is_some();
        self.chars += text.chars().count();
        self.rows.push(Unit {
            kind,
            label: label.chars().take(256).collect(),
            text,
            truncated,
        });
        self.truncated |= truncated;
    }
}
pub(super) fn open_file(paths: &Paths, path: &Path) -> Result<fs::File> {
    paths.require_read(path)?;
    let meta = fs::symlink_metadata(path)?;
    if is_reparse(&meta) || !meta.is_file() {
        return Err(invalid("document must be an ordinary file"));
    }
    let expected = path.canonicalize()?;
    paths.require_read(&expected)?;
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        let f = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if is_reparse(&f.metadata()?) || crate::storage::opened_path(&f)? != expected {
            bail!("document identity changed");
        }
        f
    };
    #[cfg(not(windows))]
    let file = fs::File::open(path)?;
    Ok(file)
}
fn hash_file(file: &mut fs::File, limit: u64, check: &dyn Fn() -> Result<()>) -> Result<String> {
    let mut digest = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        check()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        if bytes > limit {
            bail!("document exceeded size limit");
        }
        digest.update(&buffer[..n]);
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(hex::encode(digest.finalize()))
}
struct Package<'a> {
    zip: ZipArchive<fs::File>,
    names: BTreeSet<String>,
    expanded: usize,
    check: &'a dyn Fn() -> Result<()>,
}
impl<'a> Package<'a> {
    fn new(file: fs::File, check: &'a dyn Fn() -> Result<()>) -> Result<Self> {
        let mut zip = ZipArchive::new(file).context("invalid or unsupported OOXML ZIP")?;
        if zip.len() > MAX_PARTS {
            return Err(invalid("document ZIP entry limit exceeded"));
        }
        let mut names = BTreeSet::new();
        for i in 0..zip.len() {
            if i % 128 == 0 {
                check()?;
            }
            let entry = zip.by_index_raw(i)?;
            // No filesystem extraction, even for valid entries. Reject
            // ambiguous names so by_name cannot silently select a duplicate.
            let name = entry.name().to_owned();
            if name.len() > 1024
                || name.contains('\\')
                || name.starts_with('/')
                || name.split('/').any(|s| s == ".." || s == ".")
                || entry.enclosed_name().is_none()
                || !names.insert(name)
            {
                return Err(invalid("unsafe or duplicate package part name"));
            }
        }
        if !names.contains("[Content_Types].xml") {
            return Err(invalid("not an OOXML package"));
        }
        Ok(Self {
            zip,
            names,
            expanded: 0,
            check,
        })
    }
    fn part(&mut self, name: &str) -> Result<Option<String>> {
        (self.check)()?;
        if !self.names.contains(name) {
            return Ok(None);
        }
        let limit = MAX_PART.min(MAX_EXPANDED.saturating_sub(self.expanded));
        if limit == 0 {
            return Err(invalid("document expanded-byte budget exceeded"));
        }
        let entry = self.zip.by_name(name)?;
        if entry.encrypted() || entry.is_dir() || entry.size() > limit as u64 {
            return Err(invalid("encrypted, oversized or non-file document part"));
        }
        let size = entry.size() as usize;
        let mut raw = Vec::with_capacity(size);
        entry.take(limit as u64 + 1).read_to_end(&mut raw)?;
        if raw.len() > limit || raw.len() != size {
            bail!("document part decompression budget or size mismatch");
        }
        self.expanded += raw.len();
        Ok(Some(decode(raw)?))
    }
    fn required(&mut self, name: &str) -> Result<String> {
        self.part(name)?
            .with_context(|| format!("missing OOXML part {name}"))
    }
}
fn decode(raw: Vec<u8>) -> Result<String> {
    if raw.starts_with(&[0xff, 0xfe]) || raw.starts_with(&[0xfe, 0xff]) {
        let encoding = if raw.starts_with(&[0xff, 0xfe]) {
            encoding_rs::UTF_16LE
        } else {
            encoding_rs::UTF_16BE
        };
        let (text, errors) = encoding.decode_without_bom_handling(&raw[2..]);
        if errors || text.contains('\0') {
            return Err(invalid("invalid UTF-16 document text"));
        }
        return Ok(text.into_owned());
    }
    let text = String::from_utf8(raw)
        .map_err(|_| invalid("document text must be UTF-8 or BOM-marked UTF-16"))?;
    if text.contains('\0') {
        return Err(invalid("NUL in document text"));
    }
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}
fn xml(text: &str) -> Result<roxmltree::Document<'_>> {
    roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 150_000,
            ..Default::default()
        },
    )
    .map_err(|_| invalid("invalid or oversized document XML; DTD not allowed"))
}
fn tag(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}
fn bounded_push(out: &mut String, value: &str, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let mut end = (limit - out.len()).min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    out.push_str(&value[..end]);
}
fn text_nodes(node: roxmltree::Node<'_, '_>, limit: usize) -> String {
    let mut out = String::new();
    for child in node.descendants().filter(|n| n.is_element()) {
        if tag(child, "t") {
            bounded_push(&mut out, child.text().unwrap_or(""), limit);
        } else if tag(child, "tab") {
            bounded_push(&mut out, "\t", limit);
        } else if tag(child, "br") {
            bounded_push(&mut out, "\n", limit);
        }
        if out.len() >= limit {
            break;
        }
    }
    out
}
// Limit repeated subtree walks even on malformed deeply nested paragraphs.
fn paragraph_text(node: roxmltree::Node<'_, '_>, budget: &mut usize) -> Result<String> {
    let mut out = String::new();
    for child in node.descendants() {
        if *budget == 0 {
            return Err(invalid("document XML traversal budget exceeded"));
        }
        *budget -= 1;
        if tag(child, "t") {
            bounded_push(&mut out, child.text().unwrap_or(""), MAX_PART);
        } else if tag(child, "tab") {
            bounded_push(&mut out, "\t", MAX_PART);
        } else if tag(child, "br") {
            bounded_push(&mut out, "\n", MAX_PART);
        }
        if out.len() >= MAX_PART {
            break;
        }
    }
    Ok(out)
}
fn word(package: &mut Package, units: &mut Units) -> Result<()> {
    let text = package.required("word/document.xml")?;
    let doc = xml(&text)?;
    let body = doc
        .descendants()
        .find(|n| tag(*n, "body"))
        .context("missing Word body")?;
    let mut budget = 500_000;
    for (i, p) in body.descendants().filter(|n| tag(*n, "p")).enumerate() {
        if i % 128 == 0 {
            (package.check)()?;
        }
        let text = paragraph_text(p, &mut budget)?;
        if !text.is_empty() {
            units.add("paragraph", format!("paragraph {}", i + 1), text);
        }
        if units.full() {
            units.truncated = true;
            break;
        }
    }
    Ok(())
}
fn numbered_parts(names: &BTreeSet<String>, prefix: &str) -> Vec<(u32, String)> {
    let mut rows = names
        .iter()
        .filter_map(|s| {
            let n = s
                .strip_prefix(prefix)?
                .strip_suffix(".xml")?
                .parse::<u32>()
                .ok()?;
            (n > 0).then_some((n, s.clone()))
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|(n, s)| (*n, s.clone()));
    rows
}
fn slides(package: &mut Package, units: &mut Units) -> Result<()> {
    if !package.names.contains("ppt/presentation.xml") {
        return Err(invalid("not a PowerPoint package"));
    }
    let parts = numbered_parts(&package.names, "ppt/slides/slide");
    if parts.len() > 512 {
        return Err(invalid("slide part limit exceeded"));
    }
    for (number, name) in parts {
        let text = package.required(&name)?;
        let doc = xml(&text)?;
        let mut result = String::new();
        let mut budget = 500_000;
        for p in doc.descendants().filter(|n| tag(*n, "p")) {
            let value = paragraph_text(p, &mut budget)?;
            if !value.is_empty() {
                if !result.is_empty() {
                    bounded_push(&mut result, "\n", MAX_PART);
                }
                bounded_push(&mut result, &value, MAX_PART);
            }
            if result.len() >= MAX_PART {
                break;
            }
        }
        units.add("slide", format!("slide part {number}"), result);
        if units.full() {
            units.truncated = true;
            break;
        }
    }
    Ok(())
}
fn shared_strings(package: &mut Package) -> Result<Vec<String>> {
    let Some(text) = package.part("xl/sharedStrings.xml")? else {
        return Ok(Vec::new());
    };
    let doc = xml(&text)?;
    let mut strings = Vec::new();
    let mut chars = 0usize;
    for item in doc.descendants().filter(|n| tag(*n, "si")) {
        if strings.len() % 128 == 0 {
            (package.check)()?;
        }
        if strings.len() >= 50000 {
            return Err(invalid("shared string count exceeded"));
        }
        let s = text_nodes(item, MAX_PART);
        chars += s.len();
        if chars > MAX_EXPANDED {
            return Err(invalid("shared string expansion exceeded"));
        }
        strings.push(s);
    }
    Ok(strings)
}
fn sheet_labels(package: &mut Package) -> Result<BTreeMap<String, String>> {
    let book = package.required("xl/workbook.xml")?;
    let Some(rels) = package.part("xl/_rels/workbook.xml.rels")? else {
        return Ok(BTreeMap::new());
    };
    let doc = xml(&rels)?;
    let mut relations = BTreeMap::new();
    for node in doc.descendants().filter(|n| tag(*n, "Relationship")) {
        if node.attribute("TargetMode") == Some("External") {
            continue;
        }
        let (Some(id), Some(raw)) = (node.attribute("Id"), node.attribute("Target")) else {
            continue;
        };
        let part = if let Some(s) = raw.strip_prefix("/xl/") {
            format!("xl/{s}")
        } else {
            format!("xl/{raw}")
        };
        if part.starts_with("xl/worksheets/")
            && part.ends_with(".xml")
            && package.names.contains(&part)
        {
            relations.insert(id.to_owned(), part);
        }
    }
    let doc = xml(&book)?;
    let mut labels = BTreeMap::new();
    for node in doc.descendants().filter(|n| tag(*n, "sheet")) {
        let Some(id) = node
            .attributes()
            .find(|a| a.name() == "id" && a.namespace().is_some())
            .map(|a| a.value())
        else {
            continue;
        };
        if let Some(part) = relations.get(id) {
            labels.insert(
                part.clone(),
                node.attribute("name")
                    .unwrap_or("sheet")
                    .chars()
                    .take(128)
                    .collect(),
            );
        }
    }
    Ok(labels)
}
fn spreadsheet(package: &mut Package, units: &mut Units) -> Result<()> {
    let labels = sheet_labels(package)?;
    let strings = shared_strings(package)?;
    let parts = numbered_parts(&package.names, "xl/worksheets/sheet");
    if parts.len() > 512 {
        return Err(invalid("worksheet part limit exceeded"));
    }
    for (number, name) in parts {
        let text = package.required(&name)?;
        let doc = xml(&text)?;
        let label = labels
            .get(&name)
            .cloned()
            .unwrap_or_else(|| format!("sheet part {number}"));
        for (i, row) in doc.descendants().filter(|n| tag(*n, "row")).enumerate() {
            if i % 128 == 0 {
                (package.check)()?;
            }
            let mut result = String::new();
            for (index, cell) in row.children().filter(|n| tag(*n, "c")).enumerate() {
                let coord = cell
                    .attribute("r")
                    .filter(|s| s.len() <= 20 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("cell{}", index + 1));
                let raw = cell
                    .children()
                    .find(|n| tag(*n, "v"))
                    .and_then(|n| n.text())
                    .unwrap_or("");
                let value = match cell.attribute("t") {
                    Some("s") => raw
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| strings.get(i))
                        .cloned()
                        .unwrap_or_else(|| "[missing shared string]".into()),
                    Some("inlineStr") => text_nodes(cell, MAX_PART),
                    Some("b") => {
                        if raw == "1" {
                            "TRUE".into()
                        } else if raw == "0" {
                            "FALSE".into()
                        } else {
                            raw.into()
                        }
                    }
                    _ => raw.to_owned(),
                };
                let formula = cell.children().any(|n| tag(n, "f"));
                if !value.is_empty() || formula {
                    if !result.is_empty() {
                        bounded_push(&mut result, "\t", MAX_PART);
                    }
                    bounded_push(&mut result, &coord, MAX_PART);
                    bounded_push(&mut result, "=", MAX_PART);
                    bounded_push(&mut result, &value, MAX_PART);
                    if formula {
                        bounded_push(&mut result, " [formula; cached value only]", MAX_PART);
                    }
                }
                if result.len() >= MAX_PART {
                    break;
                }
            }
            if !result.is_empty() {
                units.add(
                    "worksheet_row",
                    format!(
                        "{label} / row {}",
                        row.attribute("r")
                            .filter(|s| s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit()))
                            .unwrap_or(&format!("{}", i + 1))
                    ),
                    result,
                );
            }
            if units.full() {
                units.truncated = true;
                return Ok(());
            }
        }
    }
    Ok(())
}
#[cfg(test)]
pub fn inspect(paths: &Paths, a: &Value) -> Result<Value> {
    inspect_checked(paths, a, &|| Ok(()))
}
pub fn inspect_checked(paths: &Paths, a: &Value, check: &dyn Fn() -> Result<()>) -> Result<Value> {
    check()?;
    let raw = a["path"].as_str().context("document path required")?;
    let path = paths.resolve(Some(raw))?;
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        extension.as_str(),
        "pdf" | "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp"
    ) {
        return super::document_operations::inspect_media(paths, a, &path, &extension, check);
    }
    let package = matches!(extension.as_str(), "docx" | "pptx" | "xlsx");
    if !package
        && !matches!(
            extension.as_str(),
            "txt" | "md" | "markdown" | "csv" | "tsv" | "log" | "json" | "xml"
        )
    {
        return Err(invalid(
            "supported document formats: DOCX, PPTX, XLSX, PDF, PNG/JPEG/BMP/GIF/WebP, UTF-8/UTF-16 text, Markdown, CSV/TSV, JSON and XML; legacy Office not supported",
        ));
    }
    let mut file = open_file(paths, &path)?;
    let limit = if package { MAX_ARCHIVE } else { MAX_PLAIN };
    if file.metadata()?.len() > limit {
        return Err(invalid("document file exceeds input limit"));
    }
    let hash = hash_file(&mut file, limit, check)?;
    let cursor = a.get("cursor").and_then(Value::as_u64).unwrap_or(0) as usize;
    let expected = a.get("expected_sha256").and_then(Value::as_str);
    if cursor > MAX_UNITS
        || (cursor > 0 && expected.is_none())
        || expected.is_some_and(|s| !s.eq_ignore_ascii_case(&hash))
    {
        return Err(invalid(
            "document changed or continuation lacks matching expected_sha256",
        ));
    }
    let cap = a
        .get("max_chars")
        .and_then(Value::as_u64)
        .unwrap_or(16000)
        .clamp(1000, 50000) as usize;
    let max_units = a
        .get("max_units")
        .and_then(Value::as_u64)
        .unwrap_or(100)
        .clamp(1, 500) as usize;
    let mut units = Units::default();
    let expanded = if package {
        let mut package = Package::new(file, check)?;
        match extension.as_str() {
            "docx" => word(&mut package, &mut units)?,
            "pptx" => slides(&mut package, &mut units)?,
            "xlsx" => spreadsheet(&mut package, &mut units)?,
            _ => unreachable!(),
        }
        package.expanded
    } else {
        let mut raw = Vec::new();
        file.take(limit + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > limit {
            bail!("document changed size");
        }
        let bytes = raw.len();
        let text = decode(raw)?;
        for (i, line) in text.lines().enumerate() {
            if i % 128 == 0 {
                check()?;
            }
            units.add("line", format!("line {}", i + 1), line.into());
            if units.full() {
                units.truncated = true;
                break;
            }
        }
        bytes
    };
    check()?;
    if cursor > units.rows.len() {
        return Err(invalid("document cursor exceeds captured units"));
    }
    let total = units.rows.len();
    let mut rows = Vec::new();
    // Account for JSON framing and metadata as well as text. Keep an
    // oversized later unit on the next page instead of silently skipping it.
    let mut remaining = cap.saturating_sub(700 + path.to_string_lossy().chars().count() * 2);
    let mut returned_chars = 0usize;
    let mut unit_truncated = false;
    for (index, unit) in units
        .rows
        .into_iter()
        .enumerate()
        .skip(cursor)
        .take(max_units)
    {
        if remaining < 1 {
            break;
        }
        let mut row = json!({"index":index,"kind":unit.kind,"label":unit.label,"text":unit.text,"truncated":unit.truncated});
        let mut used = row.to_string().chars().count() + 1;
        if used > remaining {
            if !rows.is_empty() {
                break;
            }
            let mut text = row["text"].as_str().unwrap_or("").to_owned();
            row["text"] = json!("");
            let overhead = row.to_string().chars().count() + 1;
            if overhead >= remaining {
                return Err(invalid(
                    "document output budget too small for unit metadata",
                ));
            }
            let max = remaining - overhead;
            text = text.chars().take(max).collect();
            row["truncated"] = json!(true);
            row["text"] = json!(text);
            used = row.to_string().chars().count() + 1;
            while used > remaining {
                let current = row["text"].as_str().unwrap_or("");
                let remove = (used - remaining).max(1);
                let count = current.chars().count().saturating_sub(remove);
                let shortened = current.chars().take(count).collect::<String>();
                row["text"] = json!(shortened);
                used = row.to_string().chars().count() + 1;
            }
        }
        let truncated = row["truncated"] == true;
        returned_chars += row["text"].as_str().unwrap_or("").chars().count();
        remaining = remaining.saturating_sub(used);
        unit_truncated |= truncated;
        rows.push(row);
    }
    let next = cursor + rows.len();
    if next == cursor && cursor < total {
        return Err(invalid(
            "document output budget too small to advance cursor",
        ));
    }
    let result = json!({"path":path,"format":extension,"file_sha256":hash,"cursor":cursor,"next_cursor":if next<total{Some(next)}else{None},
        "units":rows,"total_captured_units":total,"returned_units":rows.len(),"returned_chars":returned_chars,
        "expanded_bytes":expanded,"capture_truncated":units.truncated,"truncated":next<total||units.truncated||unit_truncated,
        "read_only":true,"macros_or_formulas_executed":false,"external_relationships_followed":false,
        "ordering":if extension=="pptx"||extension=="xlsx"{"numeric_part_order"}else{"document_order"}});
    if result.to_string().chars().count() > cap {
        return Err(invalid(
            "document response exceeds output budget; use a larger max_chars or fewer units",
        ));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn docx_read_only_pagination_and_dtd_refusal() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-doc-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let path = root.join("fixture.docx");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path)?);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("[Content_Types].xml", options)?;
        zip.write_all(b"<Types/>")?;
        zip.start_file("word/document.xml", options)?;
        zip.write_all("<document><body><p><r><t>First</t></r></p><p><r><t>Second</t></r></p></body></document>".as_bytes())?;
        zip.finish()?;
        let paths = Paths::new(root.clone(), &root, root.join("state"));
        let row = inspect(&paths, &json!({"path":path,"max_units":1}))?;
        assert_eq!(row["units"][0]["text"], "First");
        assert_eq!(row["next_cursor"], 1);
        assert!(inspect(&paths, &json!({"path":path,"cursor":1})).is_err());
        let page = inspect(
            &paths,
            &json!({"path":path,"cursor":1,"expected_sha256":row["file_sha256"]}),
        )?;
        assert_eq!(page["units"][0]["text"], "Second");
        assert!(xml("<!DOCTYPE x [<!ENTITY y SYSTEM 'file:///x'>]><x>&y;</x>").is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
