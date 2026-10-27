//! Parsing a chunk of JSONL work-report bytes (spec 05 §1, §5).
//!
//! Ingestion reads a file from its cursor offset and must only consume
//! **complete** lines: the trailing bytes after the last `\n` are left for the
//! next run. Invalid lines are counted and skipped with a warning — the one
//! tolerance spec 05 §5 mandates — while every other malformed input is an
//! error.

use autosched_core::worklog::WorkEvent;
use tracing::warn;

use crate::error::{Error, Result};

/// An invalid line found in a chunk, located by the byte offset it starts at.
#[derive(Debug, Clone, PartialEq)]
pub struct InvalidLine {
    /// Byte offset of the line inside the file.
    pub offset: u64,
    /// Line index inside the read chunk, starting at 1.
    pub chunk_line: usize,
    /// Why it was rejected.
    pub reason: String,
}

/// The complete lines of a chunk read past a cursor offset.
#[derive(Debug, Default)]
pub struct Chunk {
    /// Events parsed from the complete lines.
    pub events: Vec<WorkEvent>,
    /// Bytes consumed; always ends on a line boundary (`0` when the chunk has
    /// no complete line yet).
    pub consumed: u64,
    /// Complete lines that were not valid events.
    pub invalid: Vec<InvalidLine>,
}

impl Chunk {
    /// Nothing to ingest: the chunk held no complete line yet.
    pub fn is_empty(&self) -> bool {
        self.consumed == 0
    }
}

/// Parse the bytes read from `start` in `rel`.
///
/// `start` is the byte offset the chunk begins at, used to locate invalid
/// lines (the cursor is a byte offset, so a file line number cannot be known
/// without rescanning everything before it). Invalid lines never fail the call
/// (spec 05 §5); they come back in [`Chunk::invalid`].
pub fn parse_chunk(rel: &str, start: u64, data: &[u8]) -> Chunk {
    let Some(last_newline) = data.iter().rposition(|byte| *byte == b'\n') else {
        return Chunk::default();
    };

    let mut chunk = Chunk::default();
    let mut line_start = 0usize;
    let mut chunk_line = 0usize;
    for end in (0..=last_newline).filter(|i| data[*i] == b'\n') {
        chunk_line += 1;
        let offset = start + line_start as u64;
        let line = &data[line_start..end];
        line_start = end + 1;

        match std::str::from_utf8(line) {
            Err(error) => chunk.invalid.push(invalid(offset, chunk_line, error)),
            Ok(text) => match WorkEvent::from_jsonl_line(text) {
                Ok(event) => chunk.events.push(event),
                Err(error) => chunk.invalid.push(invalid(offset, chunk_line, error)),
            },
        }
    }
    chunk.consumed = last_newline as u64 + 1;

    for bad in &chunk.invalid {
        warn!(
            file = %rel,
            byte = bad.offset,
            chunk_line = bad.chunk_line,
            error = %bad.reason,
            "skipping invalid work-report line"
        );
    }
    chunk
}

fn invalid(offset: u64, chunk_line: usize, error: impl std::fmt::Display) -> InvalidLine {
    InvalidLine {
        offset,
        chunk_line,
        reason: error.to_string(),
    }
}

/// Read a file from `offset` to its end.
pub async fn read_from(path: &std::path::Path, offset: u64) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;

    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if offset > 0 {
        use tokio::io::AsyncSeekExt;
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(|source| Error::Io {
                path: path.to_path_buf(),
                source,
            })?;
    }
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer)
        .await
        .map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const ACTIVITY: &str = r#"{"v":1,"id":"a","kind":"activity","ts":"2026-10-20T09:00:00Z","machine":"zbook","session_id":"ses_1","role":"user","message_id":"m1"}"#;

    fn line(id: &str) -> String {
        ACTIVITY.replace(r#""id":"a""#, &format!(r#""id":"{id}""#))
    }

    #[test]
    fn parses_complete_lines_only() {
        let data = format!("{}\n{}\n{{\"v\":1,\"id\":\"partial\"", line("1"), line("2"));
        let chunk = parse_chunk("live/a.jsonl", 0, data.as_bytes());
        assert_eq!(chunk.events.len(), 2);
        // stops right after the second newline; the partial line is kept.
        assert_eq!(
            chunk.consumed,
            (line("1").len() + line("2").len() + 2) as u64
        );
        assert!(chunk.invalid.is_empty());
    }

    #[test]
    fn no_complete_line_consumes_nothing() {
        let chunk = parse_chunk("live/a.jsonl", 0, b"{\"v\":1");
        assert!(chunk.is_empty());
        assert_eq!(chunk.consumed, 0);
    }

    #[test]
    fn invalid_lines_are_counted_and_skipped() {
        let data = format!("{}\nnot json\n\n{}\n", line("1"), line("2"));
        let chunk = parse_chunk("live/a.jsonl", 0, data.as_bytes());
        assert_eq!(chunk.events.len(), 2);
        assert_eq!(chunk.invalid.len(), 2, "bad JSON and the empty line");
        assert_eq!(chunk.invalid[0].chunk_line, 2);
        assert_eq!(chunk.invalid[1].chunk_line, 3);
        // offsets are absolute (relative to the file, not the chunk)
        assert_eq!(chunk.invalid[0].offset, (line("1").len() + 1) as u64);
        // `line1`, `not json`, `` (empty) and `line2`, each followed by a `\n`.
        assert_eq!(
            chunk.consumed,
            (line("1").len() + "not json".len() + line("2").len() + 4) as u64
        );
    }

    #[test]
    fn invalid_lines_are_located_from_the_chunk_start() {
        let data = format!("{}\nbroken\n", line("9"));
        let chunk = parse_chunk("live/a.jsonl", 4096, data.as_bytes());
        assert_eq!(chunk.invalid.len(), 1);
        assert_eq!(chunk.invalid[0].offset, 4096 + (line("9").len() + 1) as u64);
    }

    #[test]
    fn invalid_utf8_is_a_skipped_line() {
        let mut data = line("1").into_bytes();
        data.push(b'\n');
        data.extend_from_slice(&[0xff, 0xfe, b'\n']);
        let chunk = parse_chunk("live/a.jsonl", 0, &data);
        assert_eq!(chunk.events.len(), 1);
        assert_eq!(chunk.invalid.len(), 1);
        assert_eq!(chunk.consumed, data.len() as u64);
    }
}
