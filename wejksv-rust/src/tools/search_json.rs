//! Bounded decoding of ripgrep's JSON-lines protocol. Never return a partial
//! JSON record; discard the unfinished record when the output cap is reached.
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

const EVENT_BYTES_LIMIT: usize = 256 * 1024;

#[derive(Default)]
pub(super) struct SearchRecords {
    pub matches: Vec<String>,
    pub structured: Vec<Value>,
    pub returned_chars: usize,
    pub truncated: bool,
}

fn field(value: &Value) -> Result<(String, Option<String>)> {
    if let Some(text) = value["text"].as_str() {
        return Ok((text.to_owned(), None));
    }
    let encoded = value["bytes"]
        .as_str()
        .context("rg event has no text or bytes")?;
    let bytes = STANDARD.decode(encoded)?;
    Ok((
        String::from_utf8_lossy(&bytes).into_owned(),
        Some(encoded.to_owned()),
    ))
}

impl SearchRecords {
    fn event(
        &mut self,
        event: &[u8],
        result_limit: usize,
        char_limit: usize,
        session: Option<&super::search_sessions::SearchSession>,
    ) -> Result<bool> {
        let value: Value = serde_json::from_slice(event).context("invalid rg JSON event")?;
        if value["type"] != "match" {
            return Ok(true);
        }
        if self.matches.len() >= result_limit {
            self.truncated = true;
            return Ok(false);
        }
        let data = &value["data"];
        let (path, path_bytes) = field(&data["path"])?;
        let (line, line_bytes) = field(&data["lines"])?;
        let line_number = data["line_number"]
            .as_u64()
            .context("rg match missing line number")?;
        let absolute_offset = data["absolute_offset"]
            .as_u64()
            .context("rg match missing offset")?;
        let spans = data["submatches"]
            .as_array()
            .context("rg match missing spans")?
            .iter()
            .map(|item| -> Result<Value> {
                let start = item["start"].as_u64().context("rg match missing start")?;
                let end = item["end"].as_u64().context("rg match missing end")?;
                Ok(json!({"start_byte":start,"end_byte":end,"column_byte":start.saturating_add(1)}))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut record = json!({
            "path":path,"line_number":line_number,"absolute_byte_offset":absolute_offset,
            "line_text":line.trim_end_matches(['\r','\n']),"spans":spans
        });
        if let Some(raw) = path_bytes {
            record["path_base64"] = json!(raw);
        }
        if let Some(raw) = line_bytes {
            record["line_base64"] = json!(raw);
        }
        let display = format!(
            "{path}:{line_number}:{}",
            line.trim_end_matches(['\r', '\n'])
        );
        // Charge for both compatibility strings and complete structured
        // records, including JSON escaping. No oversized row is returned.
        let cost = serde_json::to_string(&record)?.chars().count()
            + serde_json::to_string(&display)?.chars().count()
            + 2;
        if cost > char_limit.saturating_sub(self.returned_chars)
            || (session.is_some() && cost > super::MAX_READ_CHARS)
        {
            self.truncated = true;
            return Ok(false);
        }
        self.returned_chars += cost;
        if let Some(session) = session {
            session.publish(&display, &record, cost);
        }
        self.matches.push(display);
        self.structured.push(record);
        Ok(true)
    }

    #[cfg(test)]
    pub async fn read(
        &mut self,
        stream: impl AsyncRead + Unpin,
        result_limit: usize,
        char_limit: usize,
    ) -> Result<()> {
        self.read_session(stream, result_limit, char_limit, None)
            .await
    }
    pub(super) async fn read_session(
        &mut self,
        mut stream: impl AsyncRead + Unpin,
        result_limit: usize,
        char_limit: usize,
        session: Option<&super::search_sessions::SearchSession>,
    ) -> Result<()> {
        let mut chunk = [0u8; 8192];
        let mut pending = Vec::new();
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                if !pending.is_empty() {
                    self.event(&pending, result_limit, char_limit, session)?;
                }
                break;
            }
            for part in chunk[..n].split_inclusive(|b| *b == b'\n') {
                if pending.len() + part.len() > EVENT_BYTES_LIMIT {
                    self.truncated = true;
                    return Ok(());
                }
                pending.extend_from_slice(part);
                if pending.ends_with(b"\n") {
                    if !self.event(&pending, result_limit, char_limit, session)? {
                        return Ok(());
                    }
                    pending.clear();
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn structured_matches_keep_exact_byte_columns_and_respect_limits() -> Result<()> {
        let event = json!({"type":"match","data":{"path":{"text":"D:\\한글:name.txt"},"lines":{"text":"한글:abc\n"},"line_number":3,"absolute_offset":20,"submatches":[{"start":7,"end":10}]}}).to_string() + "\n";
        let data = event.repeat(2);
        let mut records = SearchRecords::default();
        records.read(data.as_bytes(), 1, 1000).await?;
        assert_eq!(records.matches.len(), 1);
        assert_eq!(records.structured[0]["path"], "D:\\한글:name.txt");
        assert_eq!(records.structured[0]["line_text"], "한글:abc");
        assert_eq!(records.structured[0]["spans"][0]["column_byte"], 8);
        assert!(records.truncated);
        let mut records = SearchRecords::default();
        records.read(event.as_bytes(), 1, 1000).await?;
        assert!(!records.truncated);
        let mut records = SearchRecords::default();
        records.read(event.as_bytes(), 2, 10).await?;
        assert!(records.matches.is_empty() && records.truncated);
        let mut records = SearchRecords::default();
        records
            .read(&vec![b'x'; EVENT_BYTES_LIMIT + 1][..], 2, 1000)
            .await?;
        assert!(records.matches.is_empty() && records.truncated);
        Ok(())
    }
}
