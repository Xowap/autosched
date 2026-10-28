//! Replacing what a report tree produced (spec 05 §4, §5).
//!
//! Ingestion only ever inserts: an event is keyed by `<machine>:<sha1>` and a
//! repeated id upgrades its row. That is the right rule for an append-only
//! stream, but it cannot express "the detector changed, the reports of a machine
//! were rebuilt, and the markers of the old one are gone" — the stale rows would
//! survive forever and keep attributing work to tickets nobody worked on.
//!
//! **Import history** therefore *forgets* a tree before reading it again:
//! [`forget_reports`] deletes the events of the sessions the tree covers
//! ([`crate::covered_sessions`] / [`crate::remote_covered_sessions`]) and resets
//! the source's cursor, so the next [`crate::ingest_local`] /
//! [`crate::ingest_remote`] reads every file of the tree from byte 0 and the
//! freshly generated reports are the only evidence left for those sessions.
//!
//! Two deliberate limits:
//!
//! * only the sessions a *file still covers* are forgotten — a session whose
//!   report file was removed keeps its events rather than losing them silently,
//!   and a remote machine's sessions (which the local tree never names) are never
//!   touched by the local replacement;
//! * the deletion and the re-read are not one transaction (the ingestion follows
//!   in the same job, seconds later): a crash in between leaves the affected
//!   sessions without events until the next ingestion, never with the wrong ones.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;

use crate::cursor::{CursorPosition, save};
use crate::error::Result;

/// What one replacement did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplaceSummary {
    /// Sessions covered by the report tree.
    pub sessions: usize,
    /// Event rows deleted before the tree is read again.
    pub events: u64,
}

/// Forget what the report tree of `source` produced, so the next ingestion reads
/// it from scratch (spec 05 §4).
///
/// `sessions` are the sessions the tree covers (`covered_sessions`, or
/// `remote_covered_sessions` for a remote tree) and `source` the cursor the
/// ingestion uses for that tree (`local`, `remote:<name>`). Nothing is deleted
/// when the tree covers no session: an unreadable or empty report directory must
/// never empty the database.
pub async fn forget_reports(
    db: &DatabaseConnection,
    source: &str,
    sessions: &HashSet<String>,
    now: DateTime<Utc>,
) -> Result<ReplaceSummary> {
    if sessions.is_empty() {
        return Ok(ReplaceSummary::default());
    }

    let sessions: Vec<String> = sessions.iter().cloned().collect();
    let events = autosched_db::repo::worklog::delete_events_of_sessions(db, &sessions).await?;
    // Every file of the tree is read again, from byte 0: the cursor of the
    // source is reset rather than advanced past a file the caller cannot see.
    save(db, source, &CursorPosition::default(), now).await?;

    Ok(ReplaceSummary {
        sessions: sessions.len(),
        events,
    })
}
