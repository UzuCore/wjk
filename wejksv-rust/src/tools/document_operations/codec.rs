//! Byte-only parser child: it never receives filenames or publishes files.
use anyhow::{Context, Result, bail};
use lopdf::{
    Dictionary, Document, Object, ObjectId, Stream,
    content::{Content, Operation},
    dictionary,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{Cursor, Read, Write},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_PAGES: usize = 512;
const MAX_STREAM: usize = 8 * 1024 * 1024;

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
#[cfg(windows)]
fn bound_child(child: &Child) -> Result<std::os::windows::io::OwnedHandle> {
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::null,
    };
    use windows_sys::Win32::System::JobObjects::*;
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        bail!("codec memory isolation unavailable");
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw as _) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    limits.ProcessMemoryLimit = 512 * 1024 * 1024;
    if unsafe {
        SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    } == 0
        || unsafe { AssignProcessToJobObject(raw, child.as_raw_handle() as _) } == 0
    {
        bail!("codec memory isolation unavailable");
    }
    Ok(job)
}
pub(in crate::tools) fn run(
    request: &Value,
    inputs: Vec<Vec<u8>>,
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<u8>> {
    check()?;
    if inputs.len() > 8 || inputs.iter().map(Vec::len).sum::<usize>() > MAX_BYTES {
        bail!("codec input exceeds limit");
    }
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--document-codec")
        .arg(request.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = ChildGuard(command.spawn()?);
    #[cfg(windows)]
    let _job = bound_child(&child.0)?;
    let mut stdin = child.0.stdin.take().context("codec input unavailable")?;
    let stdout = child.0.stdout.take().context("codec output unavailable")?;
    let writer = std::thread::spawn(move || -> Result<()> {
        stdin.write_all(&(inputs.len() as u32).to_le_bytes())?;
        for input in inputs {
            stdin.write_all(&(input.len() as u64).to_le_bytes())?;
            stdin.write_all(&input)?;
        }
        Ok(())
    });
    let reader = std::thread::spawn(move || -> Result<Vec<u8>> {
        let mut out = Vec::new();
        stdout.take((MAX_BYTES + 1) as u64).read_to_end(&mut out)?;
        if out.len() > MAX_BYTES {
            bail!("codec output exceeds limit");
        }
        Ok(out)
    });
    let start = Instant::now();
    let status = loop {
        if let Err(e) = check() {
            drop(child);
            let _ = writer.join();
            let _ = reader.join();
            return Err(e);
        }
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if start.elapsed() > Duration::from_secs(20) {
            drop(child);
            let _ = writer.join();
            let _ = reader.join();
            bail!("document parser timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let write = writer
        .join()
        .map_err(|_| anyhow::anyhow!("codec writer failed"))?;
    let output = reader
        .join()
        .map_err(|_| anyhow::anyhow!("codec reader failed"))??;
    check()?;
    if !status.success() {
        bail!("document parser rejected input or exceeded resource limits");
    }
    write?;
    Ok(output)
}
pub fn maybe_run_helper() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--document-codec")) {
        return false;
    }
    let result = (|| -> Result<()> {
        let raw = args.next().context("missing codec request")?;
        if raw.len() > 20000 || args.next().is_some() {
            bail!("invalid codec request");
        }
        let req: Value = serde_json::from_str(raw.to_str().context("invalid codec request")?)?;
        let mut input = std::io::stdin().lock();
        let mut count = [0; 4];
        input.read_exact(&mut count)?;
        let count = u32::from_le_bytes(count);
        if count == 0 || count > 8 {
            bail!("invalid codec input count");
        }
        let mut inputs = Vec::new();
        let mut remaining = MAX_BYTES;
        for _ in 0..count {
            let mut len = [0; 8];
            input.read_exact(&mut len)?;
            let len = u64::from_le_bytes(len);
            if len > remaining as u64 {
                bail!("input exceeds codec budget");
            }
            let mut buf = vec![0; len as usize];
            input.read_exact(&mut buf)?;
            remaining -= buf.len();
            inputs.push(buf);
        }
        let output = execute(&req, inputs)?;
        if output.len() > MAX_BYTES {
            bail!("codec output exceeds budget");
        }
        std::io::stdout().lock().write_all(&output)?;
        Ok(())
    })();
    if result.is_err() {
        std::process::exit(2);
    }
    true
}
fn load_pdf(bytes: &[u8]) -> Result<Document> {
    let doc = Document::load_mem_with_options(
        bytes,
        lopdf::LoadOptions {
            strict: true,
            max_decompressed_size: Some(MAX_STREAM),
            ..Default::default()
        },
    )?;
    if doc.is_encrypted()
        || doc.encryption_state.is_some()
        || doc.trailer.has(b"Encrypt")
        || doc.objects.len() > 100_000
    {
        bail!("encrypted or oversized PDF");
    }
    let pages = doc.get_pages();
    if pages.is_empty() || pages.len() > MAX_PAGES {
        bail!("PDF page budget exceeded");
    }
    Ok(doc)
}
fn pdf_inspect(bytes: &[u8], a: &Value) -> Result<Vec<u8>> {
    let doc = load_pdf(bytes)?;
    let pages = doc.get_pages();
    let total = pages.len();
    let cursor = a["cursor"].as_u64().unwrap_or(0) as usize;
    if cursor > total {
        bail!("invalid PDF page cursor");
    }
    let limit = a["max_units"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
    let mut remaining = a["max_chars"].as_u64().unwrap_or(16000).clamp(100, 50000) as usize;
    let mut units = Vec::new();
    let mut unit_truncated = false;
    for i in cursor..total.min(cursor + limit) {
        if remaining < 120 {
            break;
        }
        let page = (i + 1) as u32;
        let extracted = doc.extract_text_with_limit(&[page], MAX_STREAM);
        let (text, error) = match extracted {
            Ok(t) => (t, None),
            Err(_) => (String::new(), Some("text extraction unavailable")),
        };
        let cap = remaining.saturating_sub(180).min(16000);
        let mut chars = text.chars();
        let mut text: String = chars.by_ref().take(cap).collect();
        let mut truncated = chars.next().is_some();
        let mut row = json!({"index":i,"kind":"pdf_page","label":format!("page {page}"),"text":text,"truncated":truncated,"extraction_error":error});
        while row.to_string().len() > remaining && !text.is_empty() {
            let len = text.len() / 2;
            let mut end = len;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            truncated = true;
            row["text"] = json!(text);
            row["truncated"] = json!(true);
        }
        let used = row.to_string().len() + 1;
        if used > remaining {
            break;
        }
        remaining -= used;
        unit_truncated |= truncated || error.is_some();
        units.push(row);
    }
    if cursor < total && units.is_empty() {
        bail!("output budget too small for PDF page metadata");
    }
    let next = cursor + units.len();
    Ok(serde_json::to_vec(
        &json!({"format":"pdf","units":units,"total_captured_units":total,
        "next_cursor":if next<total {Some(next)}else{None},"truncated":unit_truncated||next<total,"returned_chars":units.iter().map(|u|u["text"].as_str().unwrap_or("").chars().count()).sum::<usize>(),
        "ocr":false,"page_count":total}),
    )?)
}
fn pdf_create(text: &str) -> Result<Vec<u8>> {
    if text.is_empty()
        || !text
            .bytes()
            .all(|v| matches!(v, b'\n' | b'\r' | b' '..=b'~'))
    {
        bail!("PDF creation supports printable ASCII and line breaks only");
    }
    let lines = text.lines().collect::<Vec<_>>();
    if lines.is_empty() || lines.len() > 5000 || lines.iter().any(|l| l.len() > 95) {
        bail!("PDF line budget exceeded");
    }
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let font =
        doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Courier"});
    let res = doc.add_object(dictionary! {"Font"=>dictionary!{"F1"=>font}});
    let mut kids = Vec::new();
    for chunk in lines.chunks(52) {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 10.into()]),
            Operation::new("TL", vec![14.into()]),
            Operation::new("Td", vec![40.into(), 780.into()]),
        ];
        for (i, line) in chunk.iter().enumerate() {
            if i > 0 {
                ops.push(Operation::new("T*", vec![]));
            }
            ops.push(Operation::new("Tj", vec![Object::string_literal(*line)]));
        }
        ops.push(Operation::new("ET", vec![]));
        let stream = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode()?,
        ));
        let page = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>pages,"Contents"=>stream});
        kids.push(Object::Reference(page));
    }
    let count = kids.len() as i64;
    doc.objects.insert(pages,Object::Dictionary(dictionary!{"Type"=>"Pages","Kids"=>kids,"Count"=>count,"Resources"=>res,"MediaBox"=>vec![0.into(),0.into(),612.into(),792.into()]}));
    let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}
fn passive(object: &Object, depth: usize, budget: &mut usize) -> Result<()> {
    if depth > 64 || *budget == 0 {
        bail!("PDF object complexity exceeded");
    }
    *budget -= 1;
    let dict = match object {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    };
    if let Some(dict) = dict {
        for (k, v) in dict.iter() {
            if matches!(
                k.as_slice(),
                b"AA"
                    | b"OpenAction"
                    | b"JavaScript"
                    | b"JS"
                    | b"Launch"
                    | b"EmbeddedFiles"
                    | b"EF"
                    | b"AcroForm"
                    | b"XFA"
                    | b"Annots"
                    | b"RichMedia"
                    | b"ByteRange"
                    | b"Perms"
                    | b"Collection"
            ) || (matches!(k.as_slice(), b"Type" | b"S" | b"Subtype")
                && matches!(
                    v.as_name().ok(),
                    Some(
                        b"Sig"
                            | b"Filespec"
                            | b"EmbeddedFile"
                            | b"JavaScript"
                            | b"Launch"
                            | b"GoToR"
                            | b"SubmitForm"
                            | b"RichMedia"
                    )
                ))
            {
                bail!("interactive, attached or signed PDF pages not supported for transformation");
            }
            passive(v, depth + 1, budget)?;
        }
    }
    if let Object::Array(rows) = object {
        for v in rows {
            passive(v, depth + 1, budget)?;
        }
    }
    Ok(())
}
fn inherited(doc: &Document, page: ObjectId, key: &[u8]) -> Result<Option<Object>> {
    let mut id = page;
    let mut visited = BTreeSet::new();
    for _ in 0..64 {
        if !visited.insert(id) {
            bail!("cyclic PDF page ancestry");
        }
        let dict = doc.get_dictionary(id)?;
        if let Ok(v) = dict.get(key) {
            return Ok(Some(v.clone()));
        }
        match dict.get(b"Parent") {
            Ok(v) => id = v.as_reference()?,
            Err(_) => return Ok(None),
        }
    }
    bail!("PDF page ancestry exceeds limit")
}
fn pdf_pages(inputs: Vec<Vec<u8>>, selections: &Value) -> Result<Vec<u8>> {
    let selections = selections
        .as_array()
        .filter(|v| v.len() == inputs.len())
        .context("page selections required")?;
    let mut result = Document::with_version("1.7");
    let parent = result.new_object_id();
    let mut kids = Vec::new();
    for (input, selection) in inputs.into_iter().zip(selections) {
        let mut doc = load_pdf(&input)?;
        let mut budget = 1_000_000;
        for object in doc.objects.values() {
            passive(object, 0, &mut budget)?;
        }
        let pages = doc.get_pages();
        let indices: Vec<u32> = if selection.is_null() {
            pages.keys().copied().collect()
        } else {
            selection
                .as_array()
                .filter(|v| !v.is_empty() && v.len() <= MAX_PAGES)
                .context("invalid page selection")?
                .iter()
                .map(|n| {
                    n.as_u64()
                        .filter(|v| *v > 0 && *v <= u32::MAX as u64)
                        .map(|v| v as u32)
                        .context("invalid page number")
                })
                .collect::<Result<_>>()?
        };
        let unique: BTreeSet<_> = indices.iter().copied().collect();
        if unique.len() != indices.len()
            || indices.iter().any(|n| !pages.contains_key(n))
            || kids.len() + indices.len() > MAX_PAGES
        {
            bail!("invalid duplicate/out-of-range page selection");
        }
        // Materialize inherited page attributes before renumbering. New
        // document contains only selected page tree and reachable resources.
        for id in pages.values() {
            let mut page = doc.get_dictionary(*id)?.clone();
            let media = inherited(&doc, *id, b"MediaBox")?.context("page MediaBox required")?;
            let crop = inherited(&doc, *id, b"CropBox")?.unwrap_or(media.clone());
            let resources = inherited(&doc, *id, b"Resources")?
                .unwrap_or(Object::Dictionary(Dictionary::new()));
            let rotate = inherited(&doc, *id, b"Rotate")?.unwrap_or(Object::Integer(0));
            page.set("MediaBox", media);
            page.set("CropBox", crop);
            page.set("Resources", resources);
            page.set("Rotate", rotate);
            doc.objects.insert(*id, Object::Dictionary(page));
        }
        doc.renumber_objects_with(
            result
                .max_id
                .checked_add(1)
                .context("PDF object index overflow")?,
        );
        let pages = doc.get_pages();
        for number in indices {
            let id = *pages.get(&number).context("page renumbering failed")?;
            let page = doc.get_dictionary_mut(id)?;
            page.set("Parent", parent);
            for k in [
                b"StructParents".as_slice(),
                b"Tabs",
                b"PieceInfo",
                b"Metadata",
                b"PresSteps",
                b"B",
            ] {
                page.remove(k);
            }
            kids.push(Object::Reference(id));
        }
        result.max_id = doc.max_id.max(result.max_id);
        result.objects.extend(doc.objects);
        if result.objects.len() > 100_000 {
            bail!("merged PDF object budget exceeded");
        }
    }
    let count = kids.len();
    result.objects.insert(
        parent,
        Object::Dictionary(dictionary! {"Type"=>"Pages","Kids"=>kids,"Count"=>count as i64}),
    );
    let root = result.add_object(dictionary! {"Type"=>"Catalog","Pages"=>parent});
    result.trailer.set("Root", root);
    result.prune_objects();
    result.renumber_objects();
    if result.get_pages().len() != count {
        bail!("merged PDF page count mismatch");
    }
    let mut bytes = Vec::new();
    result.save_to(&mut bytes)?;
    Ok(bytes)
}
fn image_read(bytes: &[u8], preview: bool, max_side: u32) -> Result<Vec<u8>> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let format = reader.format().context("unknown image format")?;
    if !matches!(
        format,
        image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::Bmp
            | image::ImageFormat::Gif
            | image::ImageFormat::WebP
    ) {
        bail!("unsupported image format");
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    if !preview {
        let (w, h) = reader.into_dimensions()?;
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32_000_000 {
            bail!("image dimension budget exceeded");
        }
        let info = json!({"width":w,"height":h,"detected_format":format!("{format:?}").to_ascii_lowercase(),"first_frame_only":true});
        let text = format!(
            "{} image, {} x {} pixels",
            info["detected_format"].as_str().unwrap_or(""),
            w,
            h
        );
        return Ok(serde_json::to_vec(
            &json!({"format":"image","image":info,"units":[{"index":0,"kind":"image_metadata","label":"image","text":text,"truncated":false}],"total_captured_units":1,"next_cursor":null,"truncated":false,"returned_chars":text.len()}),
        )?);
    }
    let img = reader.decode()?;
    if u64::from(img.width()) * u64::from(img.height()) > 32_000_000 {
        bail!("image dimension budget exceeded");
    }
    let thumb = img.thumbnail(max_side, max_side);
    let mut buf = Cursor::new(Vec::new());
    thumb.write_to(&mut buf, image::ImageFormat::Png)?;
    Ok(buf.into_inner())
}
fn execute(a: &Value, inputs: Vec<Vec<u8>>) -> Result<Vec<u8>> {
    let first = inputs.first().context("input required")?;
    match a["action"].as_str() {
        Some("pdf_inspect") => pdf_inspect(first, a),
        Some("pdf_create") => pdf_create(std::str::from_utf8(first)?),
        Some("pdf_pages") => pdf_pages(inputs, &a["selections"]),
        Some("image_info") if a["cursor"] == 0 => image_read(first, false, 1),
        Some("image_preview") => image_read(
            first,
            true,
            a["max_side"].as_u64().unwrap_or(512).clamp(32, 1024) as u32,
        ),
        Some("clipboard") => super::super::system_control::clipboard_probe(first),
        _ => bail!("unknown codec operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn actual_pdf_create_read_select_merge_and_active_refusal() -> Result<()> {
        let text = (0..53)
            .map(|i| format!("fixture line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let bytes = pdf_create(&text)?;
        let doc = load_pdf(&bytes)?;
        assert_eq!(doc.get_pages().len(), 2);
        assert!(
            doc.extract_text_with_limit(&[1], MAX_STREAM)?
                .contains("fixture line 0")
        );
        assert!(
            doc.extract_text_with_limit(&[2], MAX_STREAM)?
                .contains("fixture line 52")
        );
        let merged = pdf_pages(vec![bytes.clone(), bytes.clone()], &json!([[2], [1]]))?;
        let doc = load_pdf(&merged)?;
        assert_eq!(doc.get_pages().len(), 2);
        assert!(
            doc.extract_text_with_limit(&[1], MAX_STREAM)?
                .contains("fixture line 52")
        );
        assert!(
            doc.extract_text_with_limit(&[2], MAX_STREAM)?
                .contains("fixture line 0")
        );
        assert!(pdf_pages(vec![bytes], &json!([[1, 1]])).is_err());
        assert!(pdf_create("한글").is_err());
        let mut budget = 100;
        assert!(
            passive(
                &Object::Dictionary(dictionary! {"OpenAction"=>dictionary!{"S"=>"JavaScript"}}),
                0,
                &mut budget
            )
            .is_err()
        );
        Ok(())
    }
    #[test]
    fn image_thumbnail_preserves_aspect_and_png() -> Result<()> {
        let image = image::DynamicImage::new_rgb8(320, 200);
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png)?;
        let thumb = image_read(bytes.get_ref(), true, 64)?;
        let decoded = image::load_from_memory(&thumb)?;
        assert_eq!((decoded.width(), decoded.height()), (64, 40));
        Ok(())
    }
}
