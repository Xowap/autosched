//! Local day windows with a configurable boundary
//! (`docs/spec/11-everhour-export.md` §1, `docs/spec/14-work-log.md`).
//!
//! Everhour records time per date and the Work log lists days, and both use
//! the same rule: a working day runs from the configured boundary — `04:00`
//! local time by default (`config.everhour.day_boundary`) — to the same
//! boundary the next day, so work between 00:00 and 04:00 belongs to the date
//! it started on (late-night work stays on the day it started).
//!
//! Everything here is pure: an instant, a boundary and a time zone in, dates
//! and instants out, no clock. A local wall-clock time is resolved the way
//! [`crate::workhours`] resolves it — the earlier instant of an ambiguous
//! (repeated) hour, `None` for a nonexistent one (DST gap) — so a day whose
//! boundary the spring-forward transition skipped has no window, and the
//! caller reports that instead of inventing one.

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike as _, NaiveDate, NaiveTime, TimeDelta, Timelike as _, Utc};
use chrono_tz::Tz;

use crate::workhours::local_datetime;
use crate::worklog::WorkInterval;

/// The local time of day a working day starts at (spec 11 §1).
///
/// It is a plain [`NaiveTime`] and not a [`chrono::Duration`] because it names
/// a wall-clock time: the same `04:00` is a different instant on either side of
/// a DST transition, which is exactly what the day windows of
/// [`window`] follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayBoundary {
    time: NaiveTime,
}

impl Default for DayBoundary {
    /// `04:00`, the default of `config.everhour.day_boundary`
    /// (`docs/spec/00-overview.md` §Configuration).
    fn default() -> Self {
        Self::new(NaiveTime::from_hms_opt(4, 0, 0).expect("04:00 is a valid time"))
    }
}

impl DayBoundary {
    /// The boundary at `time`.
    pub fn new(time: NaiveTime) -> Self {
        Self { time }
    }

    /// The local time the boundary names.
    pub fn time(self) -> NaiveTime {
        self.time
    }
}

/// A half-open `[start, end)` span of instants: one day for [`window`], one
/// piece of an interval for [`intersect`].
pub type Window = (DateTime<Utc>, DateTime<Utc>);

/// The date of the window that contains `instant`.
///
/// It is the local wall-clock date of `instant` shifted back by the boundary:
/// an instant at 01:00 local with a `04:00` boundary is at 21:00 of the
/// previous date's window, which is the date the work started on. On the night
/// the clock goes back the local time 01:00 happens twice; both instants shift
/// to the same date, which is what "stays on the day it started" means.
pub fn day_of(instant: DateTime<Utc>, boundary: DayBoundary, tz: Tz) -> NaiveDate {
    (instant.with_timezone(&tz).naive_local() - boundary_offset(boundary)).date()
}

/// The `[start, end)` instants of the day named `date`: `date` at the boundary
/// and the following day at the boundary.
///
/// `None` when either boundary has no such local time that day — a
/// spring-forward gap swallows a boundary of `02:30` on the transition Sunday,
/// and a day with no start cannot be windowed (the caller says so; see the
/// module docs).
pub fn window(date: NaiveDate, boundary: DayBoundary, tz: Tz) -> Option<Window> {
    let start = local_datetime(&tz, date, boundary.time())?;
    let end = local_datetime(&tz, date.succ_opt()?, boundary.time())?;
    Some((start.with_timezone(&Utc), end.with_timezone(&Utc)))
}

/// The `[start, end)` instants of the whole range `from …= to`: the start of
/// `from`'s window to the end of `to`'s window. `from` must not be after `to`.
///
/// This is the half-open interval a query for "the work of this range" uses,
/// so the last day is included and the first instant after the range is not.
pub fn range_window(
    from: NaiveDate,
    to: NaiveDate,
    boundary: DayBoundary,
    tz: Tz,
) -> Option<Window> {
    let (start, _) = window(from, boundary, tz)?;
    let (_, end) = window(to, boundary, tz)?;
    Some((start, end))
}

/// The part of `range` that falls inside `window`, or `None` when it only
/// touches it.
///
/// The one place the cut rule lives, for the Work log and the Everhour export
/// alike: touching a boundary is not being in the window (`[start, end)`), so
/// an interval ending at `04:00` belongs to the day that starts at `04:00`.
pub fn intersect(range: Window, window: Window) -> Option<Window> {
    let start = range.0.max(window.0);
    let end = range.1.min(window.1);
    (start < end).then_some((start, end))
}

/// Cut `intervals` at the day boundaries of `from …= to` and group the pieces
/// by the date of the window they belong to.
///
/// Only the days that carry work appear in the result. A piece keeps its
/// ticket, session and machine, so a caller can still say where the time came
/// from (spec 14 §Ticket detail); an interval that already sits inside one
/// window comes back unchanged. The result is ordered by date, so it is
/// deterministic without a second sort.
///
/// `None` when one of the range's days has no window (see [`window`]).
pub fn split_by_day(
    intervals: &[WorkInterval],
    from: NaiveDate,
    to: NaiveDate,
    boundary: DayBoundary,
    tz: Tz,
) -> Option<BTreeMap<NaiveDate, Vec<WorkInterval>>> {
    let mut days: Vec<(NaiveDate, Window)> = Vec::new();
    let mut date = from;
    while date <= to {
        days.push((date, window(date, boundary, tz)?));
        date = date.succ_opt()?;
    }

    let mut split: BTreeMap<NaiveDate, Vec<WorkInterval>> = BTreeMap::new();
    for interval in intervals {
        for (date, window) in &days {
            let Some((start, end)) = intersect((interval.start, interval.end), *window) else {
                continue;
            };
            split.entry(*date).or_default().push(WorkInterval {
                ticket: interval.ticket.clone(),
                start,
                end,
                session_id: interval.session_id.clone(),
                machine: interval.machine.clone(),
            });
        }
    }
    Some(split)
}

/// The local time of `boundary`, as a duration from local midnight.
fn boundary_offset(boundary: DayBoundary) -> TimeDelta {
    TimeDelta::seconds(i64::from(boundary.time().num_seconds_from_midnight()))
}

/// The days of `from …= to`, oldest first.
///
/// Empty when `from > to`; the callers build their ranges from presets that
/// cannot invert.
pub fn days_between(from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
    let mut days = Vec::new();
    let mut date = from;
    while date <= to {
        days.push(date);
        match date.succ_opt() {
            Some(next) => date = next,
            None => break,
        }
    }
    days
}

/// The ISO week `date` belongs to, as `(year, week)`.
///
/// The totals of the Work log and of the Everhour preview are per ISO week
/// ("W43"), which is a property of the date and not of the day boundary: a
/// night shift that stays on the day it started still counts in the week of
/// that date.
pub fn iso_week(date: NaiveDate) -> (i32, u32) {
    let week = date.iso_week();
    (week.year(), week.week())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::worklog::WorkInterval;
    use chrono::NaiveTime;
    use chrono_tz::{Europe::Madrid, UTC};

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("a valid date")
    }

    fn at(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).expect("a valid time")
    }

    fn instant(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .expect("a valid RFC 3339 instant")
            .with_timezone(&Utc)
    }

    fn interval(ticket: &str, start: &str, end: &str) -> WorkInterval {
        WorkInterval {
            ticket: ticket.to_owned(),
            start: instant(start),
            end: instant(end),
            session_id: format!("ses_{ticket}"),
            machine: "zbook".to_owned(),
        }
    }

    #[test]
    fn the_default_boundary_is_four_in_the_morning() {
        // `config.everhour.day_boundary` (docs/spec/00-overview.md §Configuration).
        assert_eq!(DayBoundary::default().time(), at(4, 0));
    }
    /// Madrid is CEST (+02:00) until 2026-10-25 03:00 local, CET (+01:00) after.
    #[test]
    fn a_window_starts_at_the_boundary_and_covers_exactly_one_day() {
        let boundary = DayBoundary::default();
        let (start, end) = window(date(2026, 10, 20), boundary, Madrid).expect("a summer window");
        assert_eq!(
            start,
            instant("2026-10-20T02:00:00Z"),
            "04:00 CEST is 02:00Z"
        );
        assert_eq!(end - start, TimeDelta::hours(24));
        assert_eq!(end, instant("2026-10-21T02:00:00Z"));

        // The same boundary is a different instant once the clock is back.
        let (start, end) = window(date(2026, 10, 27), boundary, Madrid).expect("a winter window");
        assert_eq!(
            start,
            instant("2026-10-27T03:00:00Z"),
            "04:00 CET is 03:00Z"
        );
        assert_eq!(end - start, TimeDelta::hours(24));
    }

    /// The night the clock goes back is 25 real hours long: the day window
    /// that contains the transition keeps the repeated hour, and the windows
    /// still tile the timeline — they do not skip or repeat an instant.
    #[test]
    fn windows_tile_the_timeline_across_a_dst_transition() {
        let boundary = DayBoundary::default();
        let days = [date(2026, 10, 24), date(2026, 10, 25), date(2026, 10, 26)];
        let windows: Vec<(DateTime<Utc>, DateTime<Utc>)> = days
            .into_iter()
            .map(|day| window(day, boundary, Madrid).expect("the boundary exists"))
            .collect();

        assert_eq!(
            windows[0].1 - windows[0].0,
            TimeDelta::hours(25),
            "the window of the 24th contains the transition, at 04:00 on the 25th"
        );
        assert_eq!(windows[1].1 - windows[1].0, TimeDelta::hours(24));
        for pair in windows.windows(2) {
            assert_eq!(pair[0].1, pair[1].0, "one day ends where the next starts");
        }
    }

    /// Spring forward: Madrid jumps from 02:00 to 03:00 local on 2026-03-29.
    #[test]
    fn a_boundary_inside_the_spring_forward_gap_has_no_window() {
        let boundary = DayBoundary::new(at(2, 30));
        assert_eq!(window(date(2026, 3, 29), boundary, Madrid), None);
        // The day after it exists again, and so does the boundary in UTC.
        assert!(window(date(2026, 3, 30), boundary, Madrid).is_some());
        let utc = DayBoundary::new(at(2, 30));
        assert!(window(date(2026, 3, 29), utc, UTC).is_some());
    }

    #[test]
    fn work_before_the_boundary_belongs_to_the_day_it_started_on() {
        let boundary = DayBoundary::default();
        // 2026-10-20 01:30 CEST is still the 19th's working day.
        assert_eq!(
            day_of(instant("2026-10-19T23:30:00Z"), boundary, Madrid),
            date(2026, 10, 19)
        );
        assert_eq!(
            day_of(instant("2026-10-20T02:00:00Z"), boundary, Madrid),
            date(2026, 10, 20),
            "04:00 local is the first instant of the new day"
        );
        assert_eq!(
            day_of(instant("2026-10-20T01:59:59Z"), boundary, Madrid),
            date(2026, 10, 19)
        );
    }

    /// An instant is in the window its date names, wherever the boundary sits.
    #[test]
    fn the_window_of_a_date_contains_exactly_the_instants_of_that_date() {
        let boundary = DayBoundary::default();
        for iso in [
            "2026-10-19T22:00:00Z",
            "2026-10-20T02:00:00Z",
            "2026-10-20T12:00:00Z",
            "2026-10-21T02:59:59Z",
        ] {
            let moment = instant(iso);
            let day = day_of(moment, boundary, Madrid);
            let (start, end) = window(day, boundary, Madrid).expect("a window");
            assert!(start <= moment && moment < end, "{iso} is outside {day}");
        }
    }

    #[test]
    fn the_range_window_covers_every_day_of_the_range() {
        let boundary = DayBoundary::default();
        let (start, end) =
            range_window(date(2026, 10, 20), date(2026, 10, 22), boundary, Madrid).unwrap();
        assert_eq!(start, instant("2026-10-20T02:00:00Z"));
        assert_eq!(
            end,
            instant("2026-10-23T02:00:00Z"),
            "the whole last day is inside"
        );
    }

    #[test]
    fn intervals_are_cut_at_the_boundary_and_grouped_by_day() {
        let boundary = DayBoundary::default();
        let intervals = vec![
            // 23:00 → 01:30 local stays on one day (spec 11 §1).
            interval("A-1", "2026-10-20T21:00:00Z", "2026-10-20T23:30:00Z"),
            // Crossing 04:00 local splits into two days.
            interval("A-2", "2026-10-21T01:00:00Z", "2026-10-21T05:00:00Z"),
        ];
        let split = split_by_day(
            &intervals,
            date(2026, 10, 18),
            date(2026, 10, 22),
            boundary,
            Madrid,
        )
        .expect("every window exists");

        assert_eq!(
            split.keys().copied().collect::<Vec<_>>(),
            [date(2026, 10, 20), date(2026, 10, 21)],
            "only the days that carry work"
        );
        assert_eq!(
            split[&date(2026, 10, 20)],
            vec![
                interval("A-1", "2026-10-20T21:00:00Z", "2026-10-20T23:30:00Z"),
                interval("A-2", "2026-10-21T01:00:00Z", "2026-10-21T02:00:00Z"),
            ]
        );
        assert_eq!(
            split[&date(2026, 10, 21)],
            vec![interval(
                "A-2",
                "2026-10-21T02:00:00Z",
                "2026-10-21T05:00:00Z"
            )],
            "the piece of the 21st starts at 04:00 local"
        );
    }

    #[test]
    fn an_interval_ending_at_the_boundary_stays_on_its_day() {
        let boundary = DayBoundary::default();
        let split = split_by_day(
            &[interval(
                "A-1",
                "2026-10-20T02:00:00Z",
                "2026-10-21T02:00:00Z",
            )],
            date(2026, 10, 20),
            date(2026, 10, 21),
            boundary,
            Madrid,
        )
        .expect("every window exists");
        assert_eq!(split.len(), 1);
        assert_eq!(split[&date(2026, 10, 20)].len(), 1);
    }

    #[test]
    fn a_range_without_work_has_no_day() {
        let split = split_by_day(
            &[interval(
                "A-1",
                "2026-10-20T08:00:00Z",
                "2026-10-20T09:00:00Z",
            )],
            date(2026, 10, 25),
            date(2026, 10, 26),
            DayBoundary::default(),
            Madrid,
        )
        .expect("every window exists");
        assert!(split.is_empty());
    }

    #[test]
    fn split_by_day_reports_a_day_without_a_window() {
        let gap = DayBoundary::new(at(2, 30));
        assert_eq!(
            split_by_day(
                &[interval(
                    "A-1",
                    "2026-03-28T08:00:00Z",
                    "2026-03-28T09:00:00Z"
                )],
                date(2026, 3, 29),
                date(2026, 3, 29),
                gap,
                Madrid,
            ),
            None
        );
    }

    #[test]
    fn days_and_iso_weeks() {
        assert_eq!(
            days_between(date(2026, 10, 26), date(2026, 10, 28)),
            [date(2026, 10, 26), date(2026, 10, 27), date(2026, 10, 28)]
        );
        assert!(days_between(date(2026, 10, 28), date(2026, 10, 26)).is_empty());

        // 2026-10-26 is the Monday of ISO week 44; the Sunday before it is
        // still week 43.
        assert_eq!(iso_week(date(2026, 10, 26)), (2026, 44));
        assert_eq!(iso_week(date(2026, 10, 25)), (2026, 43));
        // The week containing 1 January belongs to the previous ISO year when
        // it starts in December.
        assert_eq!(iso_week(date(2027, 1, 1)), (2026, 53));
    }
}
