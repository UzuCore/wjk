//! Bounded streaming text windows with the legacy line/character contract.
//! Count all lines for the existing response, but decode only requested lines.
use anyhow::{Result, bail};
use memchr::{memchr, memchr_iter};
use std::io::Read;

#[derive(Default)]
pub(crate) struct ReadOptions<'a> {
    pub encoding: Option<&'a str>,
    pub tail_lines: Option<usize>,
    pub file_hash: bool,
    pub expected_file_sha256: Option<&'a str>,
}

impl ReadOptions<'_> {
    pub(super) fn needs_payload(&self) -> bool {
        self.encoding.is_some()
            || self.tail_lines.is_some()
            || self.file_hash
            || self.expected_file_sha256.is_some()
    }
}

#[derive(Debug)]
pub(super) struct ExtendedWindow {
    pub window: TextWindow,
    pub start_line: usize,
    pub encoding: &'static str,
    pub file_sha256: Option<String>,
}

fn input_error(message: impl Into<String>) -> anyhow::Error {
    crate::tool_error::user(crate::tool_error::ToolErrorKind::InvalidInput, message)
}

pub(super) fn read_extended(
    reader: impl Read,
    byte_limit: usize,
    start_line: usize,
    max_lines: usize,
    max_chars: usize,
    start_char: usize,
    options: ReadOptions<'_>,
) -> Result<ExtendedWindow> {
    use encoding_rs::{EUC_KR, UTF_8, UTF_16BE, UTF_16LE};
    let mut raw = Vec::new();
    reader
        .take((byte_limit as u64).saturating_add(1))
        .read_to_end(&mut raw)?;
    if raw.len() > byte_limit {
        bail!("File is larger than {byte_limit} bytes");
    }
    let file_sha256 = (options.file_hash || options.expected_file_sha256.is_some())
        .then(|| crate::storage::sha256(&raw));
    if let Some(expected) = options.expected_file_sha256 {
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(input_error(
                "expected_file_sha256 must be a SHA-256 hex string",
            ));
        }
        if !file_sha256
            .as_deref()
            .is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
        {
            return Err(input_error(
                "File content changed since the previous read; restart pagination",
            ));
        }
    }
    let mode = options.encoding.unwrap_or("legacy");
    let (text, label) = if mode == "legacy" {
        if raw.iter().take(8192).any(|b| *b == 0) {
            bail!("Binary files are not returned as text");
        }
        (
            String::from_utf8_lossy(raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw)),
            "utf8-lossy",
        )
    } else {
        let (encoding, data, label) = match mode {
            "auto"
                if raw.starts_with(&[0xff, 0xfe, 0x00, 0x00])
                    || raw.starts_with(&[0x00, 0x00, 0xfe, 0xff]) =>
            {
                return Err(input_error("UTF-32 is not supported"));
            }
            "auto" if raw.starts_with(&[0xff, 0xfe]) => (UTF_16LE, &raw[2..], "utf16le"),
            "auto" if raw.starts_with(&[0xfe, 0xff]) => (UTF_16BE, &raw[2..], "utf16be"),
            "auto" | "utf8" => (
                UTF_8,
                raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw),
                "utf8",
            ),
            "utf16le" => (
                UTF_16LE,
                raw.strip_prefix(&[0xff, 0xfe]).unwrap_or(&raw),
                "utf16le",
            ),
            "utf16be" => (
                UTF_16BE,
                raw.strip_prefix(&[0xfe, 0xff]).unwrap_or(&raw),
                "utf16be",
            ),
            "cp949" => (EUC_KR, raw.as_slice(), "cp949"),
            _ => {
                return Err(input_error(
                    "encoding must be legacy, auto, utf8, utf16le, utf16be or cp949",
                ));
            }
        };
        if (encoding == UTF_16LE && data.starts_with(&[0xfe, 0xff]))
            || (encoding == UTF_16BE && data.starts_with(&[0xff, 0xfe]))
        {
            return Err(input_error(
                "UTF-16 BOM conflicts with the requested byte order",
            ));
        }
        let decoded = encoding
            .decode_without_bom_handling_and_without_replacement(data)
            .ok_or_else(|| {
                input_error(format!(
                    "Invalid {label} text; specify the actual encoding explicitly"
                ))
            })?;
        if decoded.contains('\0') {
            return Err(input_error(
                "Binary or NUL-containing text is not supported in strict encoding mode",
            ));
        }
        (decoded, label)
    };
    let total_lines = memchr_iter(b'\n', text.as_bytes()).count()
        + usize::from(text.as_bytes().last().is_some_and(|b| *b != b'\n'));
    let start = if let Some(tail) = options.tail_lines {
        if !(1..=10_000).contains(&tail) || start_line > 1 || start_char != 0 {
            return Err(input_error(
                "tail_lines must be 1..10000 and cannot be combined with a non-default start_line or start_char",
            ));
        }
        total_lines.saturating_sub(tail) + 1
    } else {
        start_line.max(1)
    };
    let mut scan = Scan {
        content: String::new(),
        lines: 0,
        chars: 0,
        line: start - 1,
        offset: start_char,
        line_limit: max_lines,
        char_limit: max_chars,
        newlines: 0,
        last: None,
        pending: Vec::new(),
    };
    for line in text.split_inclusive('\n').skip(start - 1) {
        if scan.done() {
            break;
        }
        scan.emit_line(line.as_bytes());
    }
    Ok(ExtendedWindow {
        window: TextWindow {
            content: scan.content,
            returned_lines: scan.lines,
            returned_chars: scan.chars,
            total_lines,
            next_line: scan.line,
            next_char: scan.offset,
            size: raw.len(),
        },
        start_line: start,
        encoding: label,
        file_sha256,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TextWindow {
    pub content: String,
    pub returned_lines: usize,
    pub returned_chars: usize,
    pub total_lines: usize,
    pub next_line: usize,
    pub next_char: usize,
    pub size: usize,
}

struct Scan {
    content: String,
    lines: usize,
    chars: usize,
    line: usize,
    offset: usize,
    line_limit: usize,
    char_limit: usize,
    newlines: usize,
    last: Option<u8>,
    pending: Vec<u8>,
}

impl Scan {
    fn done(&self) -> bool {
        self.lines >= self.line_limit || self.chars >= self.char_limit
    }

    fn emit_line(&mut self, bytes: &[u8]) {
        let decoded = String::from_utf8_lossy(bytes);
        let mut chars = decoded.chars();
        // Skip only the requested character offset, including lossy UTF-8
        // replacements. An offset beyond the end consumes the whole line.
        let skipped = chars.by_ref().take(self.offset).count();
        let available = self.char_limit - self.chars;
        let mut taken = 0;
        for ch in chars.by_ref().take(available) {
            self.content.push(ch);
            taken += 1;
        }
        self.chars += taken;
        self.lines += 1;
        if chars.next().is_some() {
            self.offset = skipped + taken;
        } else {
            self.line += 1;
            self.offset = 0;
        }
    }

    fn feed(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.last = chunk.last().copied();
        let previous = self.newlines;
        self.newlines += memchr_iter(b'\n', chunk).count();
        if self.done() || self.newlines < self.line {
            return;
        }
        let mut rest = chunk;
        // Jump over preceding lines without allocating or decoding them.
        if previous < self.line {
            let skip = self.line - previous;
            let Some(pos) = memchr_iter(b'\n', rest).nth(skip - 1) else {
                return;
            };
            rest = &rest[pos + 1..];
        }
        while !rest.is_empty() && !self.done() {
            let Some(end) = memchr(b'\n', rest).map(|i| i + 1) else {
                self.pending.extend_from_slice(rest);
                break;
            };
            if self.pending.is_empty() {
                self.emit_line(&rest[..end]);
            } else {
                let mut pending = std::mem::take(&mut self.pending);
                pending.extend_from_slice(&rest[..end]);
                self.emit_line(&pending);
                pending.clear();
                self.pending = pending;
            }
            rest = &rest[end..];
        }
    }
}

pub(super) fn read_window(
    reader: impl Read,
    byte_limit: usize,
    start_line: usize,
    max_lines: usize,
    max_chars: usize,
    start_char: usize,
) -> Result<TextWindow> {
    let mut reader = reader.take((byte_limit as u64).saturating_add(1));
    let mut head = Vec::with_capacity(8192);
    reader.by_ref().take(8192).read_to_end(&mut head)?;
    if head.len() > byte_limit {
        bail!("File is larger than {byte_limit} bytes");
    }
    if head.contains(&0) {
        bail!("Binary files are not returned as text");
    }
    let mut size = head.len();
    let mut scan = Scan {
        content: String::new(),
        lines: 0,
        chars: 0,
        line: start_line.saturating_sub(1),
        offset: start_char,
        line_limit: max_lines,
        char_limit: max_chars,
        newlines: 0,
        last: None,
        pending: Vec::new(),
    };
    scan.feed(head.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&head));
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        size += n;
        if size > byte_limit {
            bail!("File is larger than {byte_limit} bytes");
        }
        scan.feed(&buffer[..n]);
    }
    if !scan.done() && !scan.pending.is_empty() {
        let pending = std::mem::take(&mut scan.pending);
        scan.emit_line(&pending);
    }
    let total_lines = scan.newlines + usize::from(scan.last.is_some_and(|b| b != b'\n'));
    Ok(TextWindow {
        content: scan.content,
        returned_lines: scan.lines,
        returned_chars: scan.chars,
        total_lines,
        next_line: scan.line,
        next_char: scan.offset,
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_encodings_tail_and_hash_guards() -> Result<()> {
        let text = "first\r\n한글🙂\nlast";
        for (encoding, bytes) in [
            ("utf8", text.as_bytes().to_vec()),
            (
                "utf16le",
                [
                    vec![0xff, 0xfe],
                    text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
                ]
                .concat(),
            ),
            (
                "utf16be",
                [
                    vec![0xfe, 0xff],
                    text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
                ]
                .concat(),
            ),
        ] {
            let decoded = read_extended(
                bytes.as_slice(),
                1024,
                1,
                10,
                1000,
                0,
                ReadOptions {
                    encoding: Some("auto"),
                    tail_lines: Some(2),
                    file_hash: true,
                    ..Default::default()
                },
            )?;
            assert_eq!(decoded.encoding, encoding);
            assert_eq!(decoded.start_line, 2);
            assert_eq!(decoded.window.content, "한글🙂\nlast");
            assert_eq!(decoded.window.size, bytes.len());
            let hash = decoded.file_sha256.unwrap();
            assert_eq!(hash, crate::storage::sha256(&bytes));
            assert!(
                read_extended(
                    bytes.as_slice(),
                    1024,
                    1,
                    10,
                    1000,
                    0,
                    ReadOptions {
                        encoding: Some("auto"),
                        expected_file_sha256: Some(&hash),
                        ..Default::default()
                    }
                )
                .is_ok()
            );
            let mut changed = bytes.clone();
            changed.push(b'x');
            assert!(
                read_extended(
                    changed.as_slice(),
                    1024,
                    1,
                    10,
                    1000,
                    0,
                    ReadOptions {
                        encoding: Some("auto"),
                        expected_file_sha256: Some(&hash),
                        ..Default::default()
                    }
                )
                .unwrap_err()
                .to_string()
                .contains("changed")
            );
        }
        let korean = [0xc7, 0xd1, 0xb1, 0xdb, b'\n'];
        let decoded = read_extended(
            korean.as_slice(),
            1024,
            1,
            10,
            1000,
            0,
            ReadOptions {
                encoding: Some("cp949"),
                ..Default::default()
            },
        )?;
        assert_eq!(decoded.window.content, "한글\n");
        assert!(
            read_extended(
                korean.as_slice(),
                1024,
                1,
                10,
                1000,
                0,
                ReadOptions {
                    encoding: Some("auto"),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            read_extended(
                &b"\xff\xfe\x00\xd8"[..],
                1024,
                1,
                10,
                1000,
                0,
                ReadOptions {
                    encoding: Some("auto"),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            read_extended(
                &b"abc\n"[..],
                1024,
                2,
                10,
                1000,
                0,
                ReadOptions {
                    tail_lines: Some(2),
                    ..Default::default()
                }
            )
            .is_err()
        );
        Ok(())
    }

    // The exact old range algorithm is the compatibility oracle.
    fn reference(
        payload: &[u8],
        start: usize,
        max_lines: usize,
        max_chars: usize,
        offset: usize,
    ) -> TextWindow {
        let text =
            String::from_utf8_lossy(payload.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(payload));
        let total_lines = text.split_inclusive('\n').count();
        let mut line = start.saturating_sub(1);
        let mut offset = offset;
        let mut content = String::new();
        let mut chars = 0;
        let mut touched = 0;
        let mut lines = text.split_inclusive('\n').skip(line);
        while line < total_lines && touched < max_lines && chars < max_chars {
            let Some(value) = lines.next() else { break };
            let len = value.chars().count();
            let skip = offset.min(len);
            let take = (len - skip).min(max_chars - chars);
            content.extend(value.chars().skip(skip).take(take));
            chars += take;
            touched += 1;
            if skip + take < len {
                offset = skip + take;
                break;
            }
            line += 1;
            offset = 0;
        }
        TextWindow {
            content,
            returned_lines: touched,
            returned_chars: chars,
            total_lines,
            next_line: line,
            next_char: offset,
            size: payload.len(),
        }
    }

    #[test]
    fn stream_matches_legacy_for_unicode_invalid_bytes_bom_and_chunk_boundaries() -> Result<()> {
        let mut long = "a한🙂".repeat(30_000).into_bytes();
        long.extend_from_slice(b"\r\nnext\nfinal");
        let mut many = "line 한🙂\r\n".repeat(15_000).into_bytes();
        many.extend_from_slice(b"last");
        let cases = vec![
            vec![],
            b"\n".to_vec(),
            b"a\n\nb\r\n".to_vec(),
            b"\xef\xbb\xbf".to_vec(),
            b"\xef\xbb\xbfx\n".to_vec(),
            b"\xf0\x9f\n\xff\r\nend".to_vec(),
            long,
            many,
        ];
        for data in &cases {
            for start in [0, 1, 2, 3, 500, 10_000, 20_000] {
                for offset in [0, 1, 17, 100_000] {
                    for (lines, chars) in [(1, 1), (2, 23), (9, 1000), (100, 50_000)] {
                        assert_eq!(
                            read_window(data.as_slice(), data.len(), start, lines, chars, offset)?,
                            reference(data, start, lines, chars, offset),
                            "start={start}, offset={offset}, lines={lines}, chars={chars}, bytes={}",
                            data.len()
                        );
                    }
                }
            }
        }
        assert!(read_window(&b"abcdef"[..], 5, 1, 1, 10, 0).is_err());
        assert!(read_window(&b"text\0"[..], 16, 1, 1, 10, 0).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "manual text-window benchmark"]
    fn benchmark_text_window() -> Result<()> {
        use std::{hint::black_box, time::Instant};
        let data = "fn example() { /* 한글 🙂 */ }\r\n"
            .repeat(190_000)
            .into_bytes();
        for start in [1, 100_000, 185_000] {
            let expected = reference(&data, start, 40, 20_000, 0);
            assert_eq!(
                read_window(data.as_slice(), data.len(), start, 40, 20_000, 0)?,
                expected
            );
            let before = Instant::now();
            for _ in 0..20 {
                black_box(reference(black_box(&data), start, 40, 20_000, 0));
            }
            let old = before.elapsed();
            let before = Instant::now();
            for _ in 0..20 {
                black_box(read_window(
                    black_box(data.as_slice()),
                    data.len(),
                    start,
                    40,
                    20_000,
                    0,
                )?);
            }
            let new = before.elapsed();
            println!(
                "text_window bytes={} start={start} legacy={old:?} streaming={new:?} ratio={:.2}x",
                data.len(),
                old.as_secs_f64() / new.as_secs_f64()
            );
        }
        Ok(())
    }
}
