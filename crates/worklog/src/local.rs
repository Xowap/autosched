//! Local work-report ingestion (spec 05 §5).
//!
//! Walks `work-reports/**.jsonl` under a root, reads only the bytes past the
//! cursor of each file (see [`crate::cursor`]), inserts the events with the
//! repository's idempotent insert
//! ([`autosched_db::repo::worklog::insert_events`], which keeps the highest
//! confidence of a repeated id) and moves the cursors forward. The root is
//! passed in by the caller — the `work-reports/` tree, or one machine's
//! directory under it; this crate never looks at `$HOME` or the environment.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use autosched_core::worklog::WorkEvent;
use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;

use crate::cursor::{self, FileMeta};
use crate::error::{Error, Result};
use crate::jsonl;

/// `ingest_cursor.source` of the local tree (spec 01: `local`).
pub const LOCAL_SOURCE: &str = "local";

/// The work-report root of one machine: where `live/` and `backfill/` live
/// (spec 05 §1).
///
/// `data_dir` is the XDG data directory (`$XDG_DATA_HOME`, default
/// `~/.local/share`) and `machine` the machine name; both are resolved by the
/// caller, this crate never reads the environment.
pub fn work_reports_root(data_dir: &Path, machine: &str) -> PathBuf {
    data_dir.join("autosched/work-reports").join(machine)
}

/// What one local ingestion run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IngestSummary {
    /// Files that had new bytes.
    pub files: usize,
    /// Bytes consumed (the reads all end on a line boundary).
    pub bytes: u64,
    /// Complete lines read, valid or not.
    pub lines: usize,
    /// Lines that were not valid events (counted and skipped).
    pub invalid: usize,
    /// Events handed to the repository.
    pub events: usize,
    /// Rows written: new events plus the ones whose confidence was upgraded
    /// (already-known events with an equal or lower confidence write nothing).
    pub written: usize,
}

/// Ingest every new byte of the `*.jsonl` files anywhere under `root`
/// (spec 05 §5), at any depth, in sorted relative-path order.
///
/// `now` stamps the cursor rows. The events are inserted with the repository's
/// idempotent insert, so re-reading a rewritten backfill file is safe (the
/// highest confidence of a repeated id wins); nothing is ever removed.
pub async fn ingest_local(
    db: &DatabaseConnection,
    root: &Path,
    now: DateTime<Utc>,
) -> Result<IngestSummary> {
    let (mut position, updated_at) = cursor::load(db, LOCAL_SOURCE).await?;
    let cursor_at = updated_at.unwrap_or(now);

    let mut summary = IngestSummary::default();
    let mut events: Vec<WorkEvent> = Vec::new();

    for meta in collect_jsonl(root)? {
        let stored = position.get(&meta.rel);
        let start = cursor::start_offset(&meta, stored, cursor_at);
        if start >= meta.size {
            continue;
        }

        let path = root.join(&meta.rel);
        let data = jsonl::read_from(&path, start).await?;
        let chunk = jsonl::parse_chunk(&meta.rel, start, &data);
        if chunk.is_empty() {
            // Only a partial line so far; leave the cursor where it is.
            continue;
        }

        position.set(&meta.rel, start + chunk.consumed);
        summary.files += 1;
        summary.bytes += chunk.consumed;
        summary.lines += chunk.events.len() + chunk.invalid.len();
        summary.invalid += chunk.invalid.len();
        events.extend(chunk.events);
    }

    summary.events = events.len();
    if !events.is_empty() {
        summary.written = autosched_db::repo::worklog::insert_events(db, &events).await?;
    }
    if summary.files > 0 {
        cursor::save(db, LOCAL_SOURCE, &position, now).await?;
    }
    Ok(summary)
}

/// Every session the `*.jsonl` files under `root` cover (spec 05 §4, re-import).
///
/// Read for [`crate::forget_reports`]: the sessions of a report tree are the
/// scope of a re-import, so that replacing one machine's reports never touches
/// the events another machine's reports produced. Invalid lines are skipped like
/// everywhere else in ingestion (spec 05 §5) — a line that is not an event names
/// no session.
pub fn covered_sessions(root: &Path) -> Result<HashSet<String>> {
    let mut sessions = HashSet::new();
    for meta in collect_jsonl(root)? {
        let path = root.join(&meta.rel);
        let data = std::fs::read(&path).map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        for event in jsonl::parse_chunk(&meta.rel, 0, &data).events {
            sessions.insert(event.session_id);
        }
    }
    Ok(sessions)
}

/// Every `*.jsonl` file under `root`, relative paths, sorted for determinism.
fn collect_jsonl(root: &Path) -> Result<Vec<FileMeta>> {
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<FileMeta>) -> Result<()> {
    let entries = std::fs::read_dir(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| Error::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        if file_type.is_dir() {
            walk(root, &path, out)?;
        } else if file_type.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push(file_meta(root, &path)?);
        }
    }
    Ok(())
}

/// `FileMeta` of a file we just listed under `root`.
fn file_meta(root: &Path, path: &Path) -> Result<FileMeta> {
    let metadata = std::fs::metadata(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let modified = metadata.modified().map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(FileMeta {
        rel: relative_path(root, path)?,
        size: metadata.len(),
        mtime: DateTime::<Utc>::from(modified),
    })
}

/// `path` relative to `root`, with `/` separators (cursor keys, spec 01).
fn relative_path(root: &Path, path: &Path) -> Result<String> {
    let rel = path.strip_prefix(root).map_err(|_| Error::Io {
        path: path.to_path_buf(),
        source: std::io::Error::other(format!(
            "{} is not under the work-report root {}",
            path.display(),
            root.display()
        )),
    })?;
    Ok(rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn relative_paths_use_forward_slashes() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("zbook");
        let file = root.join("backfill/2026-10-22.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "\n").unwrap();

        let meta = file_meta(&root, &file).unwrap();
        assert_eq!(meta.rel, "backfill/2026-10-22.jsonl");
        assert_eq!(meta.size, 1);
    }

    #[test]
    fn work_reports_root_follows_the_spec_layout() {
        assert_eq!(
            work_reports_root(Path::new("/home/remys/.local/share"), "zbook"),
            PathBuf::from("/home/remys/.local/share/autosched/work-reports/zbook")
        );
    }

    #[test]
    fn relative_path_rejects_files_outside_the_root() {
        let error = relative_path(Path::new("/a"), Path::new("/b/c.jsonl")).unwrap_err();
        assert!(matches!(error, Error::Io { .. }));
    }
}
