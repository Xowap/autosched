//! Ingestion cursors: where each source left off (spec 05 §5).
//!
//! A cursor is a JSON map `{ "<relpath>": <byte offset> }` stored in the
//! `position` column of `ingest_cursor` (spec 01), keyed by the path of the
//! file *relative to the work-report root* (`live/2026-10-27.jsonl`,
//! `backfill/2026-10-22.jsonl`). Offsets always sit on a line boundary: a
//! partial last line is left for the next run.
//!
//! Rewritten backfill files are re-read from 0 (dedupe protects): the backfill
//! script regenerates whole files (spec 05 §4) instead of appending to them, so
//! a file that shrank below its cursor, or whose mtime is newer than the
//! `updated_at` of the cursor itself, is read again from the start. Live files
//! are append-only and normally only move forward.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// `<relpath>` → byte offset of the next unread byte.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CursorPosition(BTreeMap<String, u64>);

impl CursorPosition {
    /// The stored offset of `rel`, if the file has been read before.
    pub fn get(&self, rel: &str) -> Option<u64> {
        self.0.get(rel).copied()
    }

    /// Record how many bytes of `rel` have been consumed.
    pub fn set(&mut self, rel: &str, offset: u64) {
        self.0.insert(rel.to_owned(), offset);
    }

    /// Serialize for the `position` column.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.0)
    }

    /// Parse a `position` column value.
    pub fn from_json(source: &str, position: &str) -> Result<Self> {
        serde_json::from_str(position).map_err(|error| Error::Cursor {
            cursor: source.to_owned(),
            message: error.to_string(),
        })
    }

    /// Number of files with a recorded offset.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no file has an offset yet.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What the source (the local filesystem, or the `find` listing of a remote
/// host) reports about one work-report file.
#[derive(Debug, Clone, PartialEq)]
pub struct FileMeta {
    /// Path relative to the work-report root.
    pub rel: String,
    /// Size in bytes.
    pub size: u64,
    /// Last modification time.
    pub mtime: DateTime<Utc>,
}

impl FileMeta {
    /// Whether this is a regenerated-by-backfill file (spec 05 §4) rather than
    /// an append-only live one.
    pub fn is_backfill(&self) -> bool {
        is_backfill(&self.rel)
    }
}

/// Whether `rel` lives under `backfill/` (spec 05 §1 file layout).
pub fn is_backfill(rel: &str) -> bool {
    rel.starts_with("backfill/") || rel.starts_with("backfill\\")
}

/// Where to start reading `meta`, given the offset stored for it.
///
/// * never seen (or seen with a different path) → 0;
/// * smaller than its cursor (truncated/regenerated shorter) → 0;
/// * backfill file touched after the cursor was written → 0;
/// * otherwise the stored offset.
pub fn start_offset(meta: &FileMeta, stored: Option<u64>, cursor_updated_at: DateTime<Utc>) -> u64 {
    let Some(offset) = stored else {
        return 0;
    };
    if meta.size < offset {
        return 0;
    }
    if meta.is_backfill() && meta.mtime > cursor_updated_at {
        return 0;
    }
    offset
}

/// The stored cursor of `source`: the offsets and when they were written.
///
/// A source with no row yet starts empty and is never affected by the
/// mtime rule (nothing has been read).
pub async fn load<C>(db: &C, source: &str) -> Result<(CursorPosition, Option<DateTime<Utc>>)>
where
    C: ConnectionTrait,
{
    match autosched_db::repo::cursors::get_with_updated_at(db, source).await? {
        Some((position, updated_at)) => Ok((
            CursorPosition::from_json(source, &position)?,
            Some(updated_at),
        )),
        None => Ok((CursorPosition::default(), None)),
    }
}

/// Persist `position` as the cursor of `source`, stamped `now`.
pub async fn save<C>(
    db: &C,
    source: &str,
    position: &CursorPosition,
    now: DateTime<Utc>,
) -> Result<()>
where
    C: ConnectionTrait,
{
    let position = position.to_json().map_err(|error| Error::Cursor {
        cursor: source.to_owned(),
        message: format!("could not serialize: {error}"),
    })?;
    autosched_db::repo::cursors::set(db, source, &position, now).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn meta(rel: &str, size: u64, mtime: &str) -> FileMeta {
        FileMeta {
            rel: rel.to_owned(),
            size,
            mtime: t(mtime),
        }
    }

    #[test]
    fn position_round_trips_through_json() {
        let mut position = CursorPosition::default();
        position.set("live/2026-10-27.jsonl", 42);
        position.set("backfill/2026-10-22.jsonl", 7);
        let json = position.to_json().unwrap();
        assert_eq!(
            json,
            r#"{"backfill/2026-10-22.jsonl":7,"live/2026-10-27.jsonl":42}"#
        );
        assert_eq!(CursorPosition::from_json("local", &json).unwrap(), position);
        assert_eq!(position.get("live/2026-10-27.jsonl"), Some(42));
        assert_eq!(position.get("live/other.jsonl"), None);
    }

    #[test]
    fn corrupt_position_is_an_error() {
        let error = CursorPosition::from_json("local", "not json").unwrap_err();
        assert!(matches!(error, Error::Cursor { cursor, .. } if cursor == "local"));
    }

    #[test]
    fn unknown_file_starts_at_zero() {
        assert_eq!(
            start_offset(
                &meta("live/a.jsonl", 10, "2026-10-27T09:00:00Z"),
                None,
                t("2026-10-27T10:00:00Z")
            ),
            0
        );
    }

    #[test]
    fn append_only_file_resumes_at_its_offset() {
        let cursor_at = t("2026-10-27T10:00:00Z");
        // live files keep appending: a newer mtime does not rewind them.
        assert_eq!(
            start_offset(
                &meta("live/a.jsonl", 100, "2026-10-27T11:00:00Z"),
                Some(40),
                cursor_at
            ),
            40
        );
    }

    #[test]
    fn truncated_file_is_read_again_from_zero() {
        assert_eq!(
            start_offset(
                &meta("live/a.jsonl", 30, "2026-10-27T11:00:00Z"),
                Some(40),
                t("2026-10-27T10:00:00Z")
            ),
            0
        );
    }

    #[test]
    fn regenerated_backfill_file_is_read_again_from_zero() {
        let cursor_at = t("2026-10-27T10:00:00Z");
        // bigger than the cursor but written after it: the backfill rewrote it.
        assert_eq!(
            start_offset(
                &meta("backfill/2026-10-22.jsonl", 900, "2026-10-27T11:00:00Z"),
                Some(40),
                cursor_at
            ),
            0
        );
        // untouched since the cursor: resume.
        assert_eq!(
            start_offset(
                &meta("backfill/2026-10-22.jsonl", 900, "2026-10-27T09:00:00Z"),
                Some(40),
                cursor_at
            ),
            40
        );
    }
}
