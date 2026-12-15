//! New-file document transformations. All inputs are immutable snapshots;
//! parser-heavy PDF/image work is isolated in a bounded child.
use super::{Paths, documents::open_file, visual_output::Target};
use crate::storage::sha256;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Read, Write},
    path::Path,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub(super) mod codec;
pub use codec::maybe_run_helper;
const MAX_INPUT: usize = 64 * 1024 * 1024;
const MAX_OUTPUT: usize = 64 * 1024 * 1024;

fn snapshot(
    paths: &Paths,
    raw: &str,
    expected: Option<&str>,
    limit: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<(Vec<u8>, String)> {
    let path = paths.resolve(Some(raw))?;
    let file = open_file(paths, &path)?;
    if file.metadata()?.len() > limit as u64 {
        bail!("document input exceeds byte limit");
    }
    let mut data = Vec::new();
    let mut reader = file.take(limit as u64 + 1);
    let mut buffer = vec![0; 128 * 1024];
    loop {
        check()?;
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buffer[..n]);
    }
    if data.len() > limit {
        bail!("document input exceeds byte limit");
    }
    let hash = sha256(&data);
    if expected.is_some_and(|v| !v.eq_ignore_ascii_case(&hash)) {
        bail!("document SHA256 changed; inspect again");
    }
    Ok((data, hash))
}
fn required<'a>(a: &'a Value, k: &str, max: usize) -> Result<&'a str> {
    a[k].as_str()
        .filter(|v| !v.is_empty() && v.len() <= max && !v.contains('\0'))
        .with_context(|| format!("invalid {k}"))
}
fn source(
    paths: &Paths,
    a: &Value,
    limit: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<(Vec<u8>, String)> {
    let hash = required(a, "expected_sha256", 64)?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("exact expected_sha256 is required");
    }
    snapshot(paths, required(a, "path", 4096)?, Some(hash), limit, check)
}
pub fn inspect_media(
    paths: &Paths,
    a: &Value,
    path: &Path,
    extension: &str,
    check: &dyn Fn() -> Result<()>,
) -> Result<Value> {
    let cursor = a["cursor"].as_u64().unwrap_or(0);
    let expected = a["expected_sha256"].as_str();
    if cursor > 10000 || (cursor > 0 && expected.is_none()) {
        bail!("continuation requires matching SHA256");
    }
    let (data, hash) = snapshot(paths, &path.to_string_lossy(), expected, MAX_INPUT, check)?;
    let max_chars = a["max_chars"].as_u64().unwrap_or(16000).clamp(1000, 50000);
    let request = json!({"action":if extension=="pdf" {"pdf_inspect"} else {"image_info"},
        "cursor":cursor,"max_chars":max_chars.saturating_sub(600+path.to_string_lossy().chars().count() as u64*2).max(100),
        "max_units":a["max_units"].as_u64().unwrap_or(100).clamp(1,100)});
    let bytes = codec::run(&request, vec![data], check)?;
    let mut row: Value = serde_json::from_slice(&bytes)?;
    row["path"] = json!(path);
    row["file_sha256"] = json!(hash);
    row["read_only"] = json!(true);
    row["cursor"] = json!(cursor);
    Ok(row)
}
fn clean_xml_text(s: &str) -> bool {
    !s.is_empty() && s.len() <= 8192 && !s.chars().any(char::is_control)
}
fn xml(text: &str) -> Result<roxmltree::Document<'_>> {
    Ok(roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 150_000,
            ..Default::default()
        },
    )?)
}
fn leaf_range(
    node: roxmltree::Node<'_, '_>,
    old: &str,
    new: &str,
) -> Result<std::ops::Range<usize>> {
    let mut children = node.children();
    let leaf = children.next().context("text element is empty")?;
    if !leaf.is_text() || children.next().is_some() || leaf.text() != Some(old) {
        bail!("exact single text leaf required");
    }
    if new.trim() != new
        && !node.ancestors().any(|n| {
            n.attribute(("http://www.w3.org/XML/1998/namespace", "space")) == Some("preserve")
        })
    {
        bail!("edge whitespace requires existing xml:space=preserve");
    }
    Ok(leaf.range())
}
fn office_replace(
    data: &[u8],
    ext: &str,
    a: &Value,
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<u8>> {
    let old = required(a, "old_text", 8192)?;
    let new = a["new_text"]
        .as_str()
        .filter(|s| clean_xml_text(s))
        .context("new_text must be 1..8192 bytes without control characters")?;
    if !clean_xml_text(old) || old == new {
        bail!("invalid or unchanged replacement");
    }
    let part = required(a, "part", 160)?;
    let valid_numbered = |prefix: &str| {
        part.strip_prefix(prefix)
            .and_then(|s| s.strip_suffix(".xml"))
            .and_then(|s| s.parse::<u32>().ok())
            .is_some_and(|n| n > 0 && n <= 10000)
    };
    if !(match ext {
        "docx" => part == "word/document.xml",
        "pptx" => valid_numbered("ppt/slides/slide"),
        "xlsx" => valid_numbered("xl/worksheets/sheet"),
        _ => false,
    }) {
        bail!("unsupported Office edit part");
    }
    let mut zip = ZipArchive::new(Cursor::new(data))?;
    if zip.len() > 4096 {
        bail!("package entry limit exceeded");
    }
    let mut names = std::collections::BTreeSet::new();
    let mut declared = 0u64;
    for i in 0..zip.len() {
        if i % 128 == 0 {
            check()?;
        }
        let entry = zip.by_index_raw(i)?;
        let n = entry.name();
        let lower = n.to_ascii_lowercase();
        declared = declared.saturating_add(entry.size());
        if declared > 128 * 1024 * 1024
            || entry.encrypted()
            || entry.enclosed_name().is_none()
            || n.contains('\\')
            || n.starts_with('/')
            || n.split('/').any(|p| p == ".." || p == ".")
            || !names.insert(n.to_owned())
            || lower.contains("_xmlsignatures")
            || lower.contains("vbaproject")
            || lower.contains("vbadata")
            || lower.contains("activex")
        {
            bail!("unsafe, signed, macro-enabled, duplicate or oversized Office package");
        }
    }
    if !names.contains("[Content_Types].xml") || !names.contains(part) {
        bail!("Office package part missing");
    }
    let read_part = |zip: &mut ZipArchive<Cursor<&[u8]>>, name: &str| -> Result<String> {
        let entry = zip.by_name(name)?;
        if entry.size() > 2 * 1024 * 1024 {
            bail!("editable XML part exceeds limit");
        }
        let mut bytes = Vec::new();
        entry.take(2 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 2 * 1024 * 1024 {
            bail!("editable XML exceeds limit");
        }
        Ok(String::from_utf8(bytes)?)
    };
    let types = read_part(&mut zip, "[Content_Types].xml")?;
    let types_doc = xml(&types)?;
    if types_doc.descendants().filter(|n| n.is_element()).any(|n| {
        n.attribute("ContentType").is_some_and(|v| {
            let v = v.to_ascii_lowercase();
            v.contains("macroenabled") || v.contains("signature") || v.contains("vbaproject")
        })
    }) {
        bail!("signed or macro-enabled Office package");
    }
    let text = read_part(&mut zip, part)?;
    let doc = xml(&text)?;
    let mut ranges = Vec::new();
    if ext == "xlsx" {
        let coord = required(a, "cell", 20)?;
        let cells = doc
            .descendants()
            .filter(|n| {
                n.has_tag_name((
                    "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
                    "c",
                )) && n.attribute("r") == Some(coord)
            })
            .collect::<Vec<_>>();
        if cells.len() != 1 {
            bail!("exact worksheet cell required");
        }
        let cell = cells[0];
        if cell.children().any(|n| {
            n.has_tag_name((
                "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
                "f",
            ))
        }) {
            bail!("formula cell edits are not supported");
        }
        let ns = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
        let tag = match cell.attribute("t") {
            Some("inlineStr") => "t",
            None | Some("n") => {
                if !new.parse::<f64>().is_ok_and(f64::is_finite) {
                    bail!("numeric cell requires a finite number");
                }
                "v"
            }
            _ => bail!(
                "only inline-string and numeric cells can be edited; shared strings are unchanged"
            ),
        };
        let candidates = cell
            .descendants()
            .filter(|n| n.has_tag_name((ns, tag)))
            .collect::<Vec<_>>();
        if candidates.len() != 1 {
            bail!("multi-run or ambiguous cell edit refused");
        }
        ranges.push(leaf_range(candidates[0], old, new)?);
    } else {
        let ns = if ext == "docx" {
            "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        } else {
            "http://schemas.openxmlformats.org/drawingml/2006/main"
        };
        for node in doc
            .descendants()
            .filter(|n| n.has_tag_name((ns, "t")) && n.text() == Some(old))
        {
            ranges.push(leaf_range(node, old, new)?);
        }
    }
    if ranges.len() != 1 {
        bail!("replacement must identify exactly one matching text leaf");
    }
    let mut updated = text.clone();
    updated.replace_range(ranges.remove(0), &html_escape::encode_text(new));
    xml(&updated)?;
    let mut out = ZipWriter::new(Cursor::new(Vec::new()));
    out.set_raw_comment(zip.comment().to_vec().into_boxed_slice())?;
    for i in 0..zip.len() {
        check()?;
        let entry = zip.by_index(i)?;
        if entry.name() == part {
            let opts = SimpleFileOptions::default().compression_method(entry.compression());
            out.start_file(part, opts)?;
            out.write_all(updated.as_bytes())?;
        } else {
            out.raw_copy_file(entry)?;
        }
    }
    let bytes = out.finish()?.into_inner();
    if bytes.len() > MAX_OUTPUT {
        bail!("Office result exceeds byte limit");
    }
    Ok(bytes)
}

pub fn call(paths: &Paths, a: &Value, check: &dyn Fn() -> Result<()>) -> Result<Value> {
    check()?;
    let action = required(a, "action", 32)?;
    let mut source_hashes = Vec::new();
    let (extension, bytes, extra, target) = match action {
        "office_replace" => {
            let raw = required(a, "path", 4096)?;
            let path = paths.resolve(Some(raw))?;
            let ext = path
                .extension()
                .and_then(|v| v.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let target = Target::prepare(paths, a, &ext)?;
            let (data, hash) = source(paths, a, MAX_INPUT, check)?;
            source_hashes.push(hash);
            let bytes = office_replace(&data, &ext, a, check)?;
            (
                ext,
                bytes,
                json!({"changed_part":a["part"],"replacements":1}),
                target,
            )
        }
        "image_preview" => {
            let target = Target::prepare(paths, a, "png")?;
            let (data, hash) = source(paths, a, MAX_INPUT, check)?;
            source_hashes.push(hash);
            let bytes = codec::run(
                &json!({"action":"image_preview","max_side":a["max_side"]}),
                vec![data],
                check,
            )?;
            let (w, h) = super::visual_output::png_dimensions(&bytes)?;
            (
                "png".into(),
                bytes,
                json!({"width":w,"height":h,"first_frame_only":true}),
                target,
            )
        }
        "pdf_create" => {
            let target = Target::prepare(paths, a, "pdf")?;
            let text = required(a, "text", 65536)?;
            let bytes = codec::run(
                &json!({"action":"pdf_create"}),
                vec![text.as_bytes().to_vec()],
                check,
            )?;
            (
                "pdf".into(),
                bytes,
                json!({"ascii_standard_font":true}),
                target,
            )
        }
        "pdf_pages" => {
            let target = Target::prepare(paths, a, "pdf")?;
            let rows = a["sources"]
                .as_array()
                .filter(|v| !v.is_empty() && v.len() <= 8)
                .context("sources must contain 1..8 PDFs")?;
            let mut inputs = Vec::new();
            let mut selections = Vec::new();
            let mut remaining = MAX_INPUT;
            for row in rows {
                check()?;
                let (data, hash) = source(paths, row, remaining, check)?;
                remaining = remaining.saturating_sub(data.len());
                inputs.push(data);
                source_hashes.push(hash);
                selections.push(row["pages"].clone());
            }
            let bytes = codec::run(
                &json!({"action":"pdf_pages","selections":selections}),
                inputs,
                check,
            )?;
            (
                "pdf".into(),
                bytes,
                json!({"page_content_only":true,"not_redaction":true}),
                target,
            )
        }
        _ => bail!("unknown document operation"),
    };
    let mut row = target.publish_bytes(paths, &bytes, &extension, MAX_OUTPUT, check)?;
    row["source_sha256"] = json!(source_hashes);
    row["originals_untouched"] = json!(true);
    row["operation"] = json!(action);
    row["details"] = extra;
    Ok(row)
}
