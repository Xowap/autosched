//! Deriving and storing `work_interval` rows (spec 05 §5, §6).
//!
//! The rules themselves are pure and live in [`autosched_core::worklog`]; this
//! module only wires them to the database: read the cached issue identifiers,
//! load every event, derive the intervals, replace the table.
//!
//! The identifiers the rules accept are the ones that resolve to exactly one
//! cached issue (`docs/spec/13-multi-account.md`): a marker an identifier two
//! connected workspaces both use is ambiguous and is decided nowhere here.

use std::collections::HashSet;

use autosched_core::worklog::{IntervalParams, IntervalTuning, derive_intervals};
use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;

use crate::error::Result;

/// What one recomputation did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecomputeSummary {
    /// Events read from `work_event`.
    pub events: usize,
    /// Intervals derived.
    pub intervals: usize,
    /// Interval rows deleted.
    pub deleted: u64,
    /// Interval rows inserted.
    pub inserted: u64,
}

/// Recompute `work_interval` from every stored `work_event` (spec 05 §5).
///
/// `tuning` carries the configured tunables only: the identifiers of the
/// `issue` table are read here and are authoritative for
/// [`IntervalParams::known_tickets`] (spec 05 §6 rule 1) — every identifier
/// that names exactly one cached issue, ambiguous ones excluded (spec 13).
/// `now` stamps `computed_at`.
pub async fn recompute_intervals(
    db: &DatabaseConnection,
    tuning: IntervalTuning,
    now: DateTime<Utc>,
) -> Result<RecomputeSummary> {
    let index = autosched_db::repo::issues::IdentifierIndex::load(db).await?;
    let known: HashSet<String> = index.known().map(str::to_owned).collect();

    let events = autosched_db::repo::worklog::events(db).await?;
    let intervals = derive_intervals(&events, &IntervalParams::new(tuning, known));
    let (deleted, inserted) =
        autosched_db::repo::worklog::replace_intervals(db, &intervals, now).await?;

    Ok(RecomputeSummary {
        events: events.len(),
        intervals: intervals.len(),
        deleted,
        inserted,
    })
}
