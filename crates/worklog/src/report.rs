//! The `autosched worklog report` lines (spec 05 §5, §6 output).

use autosched_core::worklog::{format_report_line, merge_by_ticket};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use sea_orm::DatabaseConnection;

use crate::error::Result;

/// One line per ticket with work, most recently active first (spec 05 §6).
///
/// `since` keeps the intervals that overlap `[since, ∞)`; `ticket` restricts
/// the report to one identifier. The lines are the ones
/// [`format_report_line`] renders, with the times in `tz`.
pub async fn report(
    db: &DatabaseConnection,
    since: Option<DateTime<Utc>>,
    ticket: Option<&str>,
    tz: Tz,
) -> Result<Vec<String>> {
    let mut intervals = match ticket {
        Some(ticket) => autosched_db::repo::worklog::intervals_for_ticket(db, ticket).await?,
        None => autosched_db::repo::worklog::intervals(db).await?,
    };
    intervals.retain(|interval| since.is_none_or(|since| interval.end > since));

    let merged = merge_by_ticket(&intervals);
    // Most recent activity first; ties broken by identifier for determinism.
    let mut tickets: Vec<String> = merged.keys().cloned().collect();
    tickets.sort_by(|left, right| {
        let left_end = merged[left].last().map(|(_, end)| *end);
        let right_end = merged[right].last().map(|(_, end)| *end);
        right_end.cmp(&left_end).then_with(|| left.cmp(right))
    });

    Ok(tickets
        .into_iter()
        .map(|ticket| format_report_line(&ticket, &merged[&ticket], tz))
        .collect())
}
