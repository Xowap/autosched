//! Deriving and storing `work_interval` rows (spec 05 §5, §6).
//!
//! The rules themselves are pure and live in [`autosched_core::worklog`]; this
//! module only wires them to the database: load every event, derive the
//! intervals, replace the table.

use autosched_core::worklog::{IntervalParams, derive_intervals};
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
/// The identifier set of the `issue` table is authoritative for
/// [`IntervalParams::known_tickets`] (spec 05 §6 rule 1: the app always passes
/// the identifiers of the `issue` table) and replaces whatever the caller put
/// there. `now` stamps `computed_at`.
pub async fn recompute_intervals(
    db: &DatabaseConnection,
    params: &IntervalParams,
    now: DateTime<Utc>,
) -> Result<RecomputeSummary> {
    let known: std::collections::HashSet<String> = autosched_db::repo::issues::list(db)
        .await?
        .into_iter()
        .map(|issue| issue.identifier)
        .collect();

    let params = IntervalParams {
        known_tickets: known,
        ..params.clone()
    };

    let events = autosched_db::repo::worklog::events(db).await?;
    let intervals = derive_intervals(&events, &params);
    let (deleted, inserted) =
        autosched_db::repo::worklog::replace_intervals(db, &intervals, now).await?;

    Ok(RecomputeSummary {
        events: events.len(),
        intervals: intervals.len(),
        deleted,
        inserted,
    })
}
