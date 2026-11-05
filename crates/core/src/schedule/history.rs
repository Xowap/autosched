//! The history ("overlooked") signal of `docs/spec/04-scheduling.md` §History.
//!
//! A sequence that was worked on recently has *served* hours; a sequence with
//! few served hours relative to its weight is being overlooked, and the
//! surplus round robin lets it go first. Recency matters, so served hours
//! decay with a half-life, and work older than the lookback window is ignored
//! entirely.
//!
//! Pure: the only time input is the caller's `now`.

use chrono::{DateTime, Utc};

use crate::schedule::params::StrategyParams;
use crate::util::hours;
use crate::worklog::WorkInterval;

/// `served_hours_decayed` of a sequence: Σ over `intervals` of
/// `duration_hours · 0.5^(age_days / half_life_days)`, where the age is
/// measured from the end of the interval.
///
/// Intervals whose end is more than [`StrategyParams::lookback_days`] before
/// `now` contribute nothing. An interval ending in the future (a clock skew,
/// or a padded interval of a session that is still running) is counted at age
/// zero. A non-positive half-life decays every interval to zero.
///
/// The caller collects the intervals of the sequence's tickets (see
/// [`crate::worklog::WorkInterval`]); decay is linear, so overlapping
/// intervals of one ticket are simply summed.
pub fn served_hours_decayed(
    intervals: &[(DateTime<Utc>, DateTime<Utc>)],
    now: DateTime<Utc>,
    params: &StrategyParams,
) -> f64 {
    let mut served = 0.0;
    for (start, end) in intervals {
        let age_days = (hours(now - *end).max(0.0)) / 24.0;
        if age_days > params.lookback_days {
            continue;
        }
        let duration = hours(*end - *start).max(0.0);
        served += duration * 0.5_f64.powf(age_days / params.half_life_days);
    }
    served
}

/// The intervals of every ticket, grouped by identifier.
type TicketSpans = std::collections::HashMap<String, Vec<(DateTime<Utc>, DateTime<Utc>)>>;

/// `served_hours_decayed` per ticket identifier (spec 04 §History).
///
/// Decay is linear, so the sum over an identifier's intervals is that ticket's
/// served hours. The hard-deadline split uses this to keep a promise's history
/// with the promise and what stays behind with the rest of the sequence.
pub fn served_hours_by_ticket(
    intervals: &[WorkInterval],
    now: DateTime<Utc>,
    params: &StrategyParams,
) -> std::collections::HashMap<String, f64> {
    let mut spans: TicketSpans = std::collections::HashMap::new();
    for interval in intervals {
        spans
            .entry(interval.ticket.clone())
            .or_default()
            .push((interval.start, interval.end));
    }
    spans
        .into_iter()
        .map(|(ticket, spans)| (ticket, served_hours_decayed(&spans, now, params)))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn t(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&Utc)
    }

    /// `now` = 2026-10-27T10:00:00Z, balanced parameters (7 d half-life,
    /// 28 d lookback).
    fn now() -> DateTime<Utc> {
        t("2026-10-27T10:00:00Z")
    }

    fn interval(start: &str, end: &str) -> (DateTime<Utc>, DateTime<Utc>) {
        (t(start), t(end))
    }

    #[test]
    fn no_intervals_means_no_served_hours() {
        let served = served_hours_decayed(&[], now(), &StrategyParams::default());
        assert_eq!(served, 0.0);
        // Not `-0.0`: the value is printed in the suggestion reasons.
        assert!(!served.is_sign_negative());
    }

    #[test]
    fn a_recent_interval_counts_its_whole_duration() {
        let intervals = [interval("2026-10-27T08:00:00Z", "2026-10-27T10:00:00Z")];
        assert_eq!(
            served_hours_decayed(&intervals, now(), &StrategyParams::default()),
            2.0
        );
    }

    #[test]
    fn one_half_life_halves_the_duration() {
        // The interval ended exactly 7 days before `now` (2026-10-20T10:00Z).
        let intervals = [interval("2026-10-20T08:00:00Z", "2026-10-20T10:00:00Z")];
        let served = served_hours_decayed(&intervals, now(), &StrategyParams::default());
        assert!((served - 1.0).abs() < 1e-9, "served was {served}");
    }

    #[test]
    fn intervals_older_than_the_lookback_are_ignored() {
        // 30 days > the 28 d lookback of the balanced preset.
        let intervals = [interval("2026-09-20T08:00:00Z", "2026-09-20T10:00:00Z")];
        assert_eq!(
            served_hours_decayed(&intervals, now(), &StrategyParams::default()),
            0.0
        );

        // The overlooked-first preset looks 60 days back.
        let params = crate::schedule::StrategyPreset::OverlookedFirst.params();
        assert!(served_hours_decayed(&intervals, now(), &params) > 0.0);
    }

    #[test]
    fn durations_add_up_per_interval() {
        let intervals = [
            interval("2026-10-27T08:00:00Z", "2026-10-27T09:00:00Z"),
            interval("2026-10-26T08:00:00Z", "2026-10-26T10:00:00Z"),
        ];
        let served = served_hours_decayed(&intervals, now(), &StrategyParams::default());
        // 1 h at age 1 h plus 2 h at age 1 d.
        let expected = 0.5_f64.powf((1.0 / 24.0) / 7.0) + 2.0 * 0.5_f64.powf(1.0 / 7.0);
        assert!((served - expected).abs() < 1e-9, "served was {served}");
    }

    #[test]
    fn an_interval_ending_in_the_future_is_counted_at_age_zero() {
        let intervals = [interval("2026-10-27T11:00:00Z", "2026-10-27T12:00:00Z")];
        assert_eq!(
            served_hours_decayed(&intervals, now(), &StrategyParams::default()),
            1.0
        );
    }
}
