//! Splitting a range of work into per-day, per-ticket allocations
//! (`docs/spec/11-everhour-export.md` §1).
//!
//! Everhour records time per date, so the time of a range must be turned into
//! "what date, which ticket, how many minutes" before anything can be posted.
//! The rules are the spec's, and they are all pure — the intervals in, the
//! allocations out:
//!
//! 1. Every interval is cut at the day boundary (`04:00` local by default,
//!    [`crate::day`]), so work between midnight and the boundary belongs to the
//!    day it started on.
//! 2. Per date, the intervals of every ticket are unioned into **continuous
//!    work segments**: intervals that overlap or touch chain into one segment
//!    ([`merge_ranges`]).
//! 3. Inside a segment, ticket `i` is credited `t_i`, the duration of the union
//!    of its own intervals.
//! 4. Each ticket's share of the segment is pro-rata to the segment's
//!    wall-clock length `W`: `a_i = W · t_i / Σ t_j`. Two tickets worked on at
//!    once therefore split the time instead of each claiming it whole, which is
//!    what a timesheet must say: an hour at the desk is an hour, however many
//!    tickets were open.
//! 5. Allocations are summed per ticket and day, then rounded to whole minutes
//!    with the largest-remainder method so the day's entries add up to the
//!    day's own wall clock; an entry that rounds to zero is dropped.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;

use crate::day::{self, DayBoundary};
use crate::worklog::{TicketIntervals, merge_ranges};

/// Seconds in a minute, as the allocation math carries them.
const SECONDS_PER_MINUTE: f64 = 60.0;

/// The `[start, end)` ranges of one ticket inside a day.
type Ranges = Vec<(DateTime<Utc>, DateTime<Utc>)>;

/// One piece of work inside a segment: the merged interval of one ticket, cut
/// at the day boundary.
///
/// It is what the preview's day timeline draws (spec 11 §3b: "the continuous
/// segments as horizontal bars ... each ticket a colour").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// Ticket the time is attributed to.
    pub ticket: String,
    /// Start of the piece.
    pub start: DateTime<Utc>,
    /// End of the piece.
    pub end: DateTime<Utc>,
}

/// One continuous work segment of a day: a run of intervals whose union is
/// connected (spec 11 §1 step 2), with the pieces it was built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Start of the segment: the earliest instant of its pieces.
    pub start: DateTime<Utc>,
    /// End of the segment.
    pub end: DateTime<Utc>,
    /// The pieces of the segment, oldest first (ties by ticket).
    pub pieces: Vec<Piece>,
}

/// What one date of the range is exported with (spec 11 §1 step 5).
///
/// `entries` is the spec's `Vec<(String, u32)>`: the ticket and the whole
/// minutes attributed to it that date. `wall_minutes` is the rounded wall clock
/// of the date's segments — the number the entries add up to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayAllocation {
    /// The date, as the day boundary names it.
    pub date: NaiveDate,
    /// Whole minutes per ticket, heaviest first, entries rounding to zero
    /// dropped.
    pub entries: Vec<(String, u32)>,
    /// Whole minutes the date's segments cover: the time that passed.
    pub wall_minutes: u32,
    /// The day's continuous segments, oldest first, for the timeline.
    pub segments: Vec<Segment>,
}

/// The allocations of `intervals` over `from …= to`, oldest date first
/// (spec 11 §1).
///
/// `intervals` is the merged per-ticket form of spec 05 §6
/// ([`autosched_core::worklog::merge_by_ticket`]): the caller merges the stored
/// intervals first, so the same ticket worked on in two sessions is one entry.
///
/// Only the dates that carry work appear: a date with no interval has nothing
/// to allocate and nothing to export.
///
/// `None` when a day of the range has no window: the boundary falls inside the
/// spring-forward gap, so the range has no such day (see [`crate::day::window`]).
pub fn allocate(
    intervals: &TicketIntervals,
    from: NaiveDate,
    to: NaiveDate,
    boundary: DayBoundary,
    tz: Tz,
) -> Option<Vec<DayAllocation>> {
    let mut allocations = Vec::new();

    for date in day::days_between(from, to) {
        let (day_start, day_end) = day::window(date, boundary, tz)?;

        // The pieces of the date, per ticket: the part of every merged interval
        // that falls inside the day window. Touching the window's start is
        // being in it; touching its end is not (`[start, end)`).
        let mut by_ticket: BTreeMap<&str, Ranges> = BTreeMap::new();
        for (ticket, ranges) in intervals {
            for (start, end) in ranges {
                let piece_start = (*start).max(day_start);
                let piece_end = (*end).min(day_end);
                if piece_start < piece_end {
                    by_ticket
                        .entry(ticket.as_str())
                        .or_default()
                        .push((piece_start, piece_end));
                }
            }
        }
        if by_ticket.is_empty() {
            continue;
        }

        let all: Vec<(DateTime<Utc>, DateTime<Utc>)> =
            by_ticket.values().flatten().copied().collect::<Vec<_>>();
        let segments = segments_of(&all, &by_ticket);

        // Exact seconds per ticket, and the wall clock the date covers: the
        // segments are disjoint, so their lengths add up.
        let mut seconds: BTreeMap<&str, f64> = BTreeMap::new();
        let mut wall_seconds = 0.0;
        for segment in &segments {
            let length = (segment.end - segment.start).num_milliseconds() as f64 / 1000.0;
            let total: f64 = segment
                .pieces
                .iter()
                .map(|piece| (piece.end - piece.start).num_milliseconds() as f64 / 1000.0)
                .sum();
            for piece in &segment.pieces {
                let piece_seconds = (piece.end - piece.start).num_milliseconds() as f64 / 1000.0;
                // `a_i = W · t_i / Σ t_j` (spec 11 §1 step 4). The sum of the
                // shares is exactly `W`, which is what the rounding below
                // relies on.
                *seconds.entry(piece.ticket.as_str()).or_default() +=
                    length * piece_seconds / total;
            }
            wall_seconds += length;
        }

        allocations.push(DayAllocation {
            date,
            entries: largest_remainder(&seconds, wall_seconds),
            wall_minutes: (wall_seconds / SECONDS_PER_MINUTE).round() as u32,
            segments,
        });
    }

    Some(allocations)
}

/// The continuous segments of `ranges`, with the pieces of `by_ticket` each one
/// holds.
///
/// A segment is a maximal connected union of the pieces (spec 11 §1 step 2), so
/// every piece is inside exactly one of them: the ranges of one ticket are
/// already merged, and a merged range cannot span two components of a union it
/// belongs to.
fn segments_of(
    ranges: &[(DateTime<Utc>, DateTime<Utc>)],
    by_ticket: &BTreeMap<&str, Ranges>,
) -> Vec<Segment> {
    merge_ranges(ranges)
        .into_iter()
        .map(|(start, end)| {
            let mut pieces: Vec<(String, DateTime<Utc>, DateTime<Utc>)> = by_ticket
                .iter()
                .flat_map(|(ticket, ranges)| {
                    ranges
                        .iter()
                        .filter(|(piece_start, piece_end)| *piece_start < end && start < *piece_end)
                        .map(|(piece_start, piece_end)| {
                            ((*ticket).to_owned(), *piece_start, *piece_end)
                        })
                })
                .collect();
            pieces.sort();
            Segment {
                start,
                end,
                pieces: pieces
                    .into_iter()
                    .map(|(ticket, start, end)| Piece { ticket, start, end })
                    .collect(),
            }
        })
        .collect()
}

/// Round `seconds` (per ticket) to whole minutes so that the entries add up to
/// the rounded wall clock of the same date (spec 11 §1 step 5).
///
/// The largest-remainder method: every entry keeps its whole minutes, and the
/// minutes left over from the exact sum go to the entries with the largest
/// fractions, heaviest fraction first (ties by ticket, so the result is
/// deterministic). The exact shares sum to `wall_seconds` by construction, so
/// the leftover is never negative.
fn largest_remainder(seconds: &BTreeMap<&str, f64>, wall_seconds: f64) -> Vec<(String, u32)> {
    let target = (wall_seconds / SECONDS_PER_MINUTE).round() as i64;
    let exact: Vec<(&str, f64)> = seconds
        .iter()
        .map(|(ticket, seconds)| (*ticket, seconds / SECONDS_PER_MINUTE))
        .collect();

    let mut whole: Vec<(&str, i64, f64)> = exact
        .iter()
        .map(|(ticket, minutes)| (*ticket, minutes.floor() as i64, minutes.fract()))
        .collect();
    let assigned: i64 = whole.iter().map(|(_, minutes, _)| *minutes).sum();
    let leftover = (target - assigned).max(0) as usize;

    let mut order: Vec<usize> = (0..whole.len()).collect();
    order.sort_by(|left, right| {
        whole[*right]
            .2
            .partial_cmp(&whole[*left].2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| whole[*left].0.cmp(whole[*right].0))
    });

    let per_entry = match order.is_empty() {
        true => 0,
        false => leftover / order.len(),
    };
    let remainder = match order.is_empty() {
        true => 0,
        false => leftover % order.len(),
    };
    for (rank, index) in order.iter().enumerate() {
        let bonus = i64::from(rank < remainder);
        whole[*index].1 += (per_entry as i64) + bonus;
    }

    let mut entries: Vec<(String, u32)> = whole
        .into_iter()
        .filter(|(_, minutes, _)| *minutes > 0)
        .map(|(ticket, minutes, _)| {
            (
                ticket.to_owned(),
                u32::try_from(minutes).expect("a whole number of minutes"),
            )
        })
        .collect();
    entries.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    entries
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::worklog::merge_ranges;
    use chrono::TimeDelta;
    use chrono_tz::Europe::Madrid;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("a valid date")
    }

    /// An instant, from its `YYYY-MM-DDTHH:MM:SSZ` form.
    fn at(iso: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(iso)
            .expect("a valid instant")
            .with_timezone(&Utc)
    }

    /// `local(year, month, day, hour, minute)` in Madrid, as an instant. The
    /// tests fix Madrid's offset themselves, so this is a helper of the tests
    /// only: 2026-10-25 is the night the clock goes back (CEST +02:00 until
    /// 03:00 local, CET +01:00 after).
    fn local(date: NaiveDate, hour: u32, minute: u32, summer: bool) -> DateTime<Utc> {
        let offset = match summer {
            true => TimeDelta::hours(2),
            false => TimeDelta::hours(1),
        };
        DateTime::from_naive_utc_and_offset(
            date.and_hms_opt(hour, minute, 0).expect("a valid time") - offset,
            Utc,
        )
    }

    /// The merged per-ticket intervals of `(ticket, start, end)` triples.
    fn intervals(entries: &[(&str, DateTime<Utc>, DateTime<Utc>)]) -> TicketIntervals {
        let mut map: TicketIntervals = BTreeMap::new();
        for (ticket, start, end) in entries {
            map.entry((*ticket).to_owned())
                .or_default()
                .push((*start, *end));
        }
        for ranges in map.values_mut() {
            *ranges = merge_ranges(ranges);
        }
        map
    }

    fn allocate_day(
        entries: &[(&str, DateTime<Utc>, DateTime<Utc>)],
        from: NaiveDate,
        to: NaiveDate,
    ) -> Vec<DayAllocation> {
        allocate(
            &intervals(entries),
            from,
            to,
            DayBoundary::default(),
            Madrid,
        )
        .expect("every window of these ranges exists")
    }

    /// The spec's own example: A 13:00–14:00 and B 13:30–14:30 are one segment
    /// of 1h30, `t_A = t_B = 1h`, so each is credited 45 minutes.
    #[test]
    fn two_overlapping_tickets_split_the_segment_pro_rata() {
        let day = date(2026, 10, 20);
        let allocations = allocate_day(
            &[
                ("A-1", local(day, 13, 0, true), local(day, 14, 0, true)),
                ("B-2", local(day, 13, 30, true), local(day, 14, 30, true)),
            ],
            day,
            day,
        );
        assert_eq!(allocations.len(), 1);
        let day = &allocations[0];
        assert_eq!(day.wall_minutes, 90);
        assert_eq!(
            day.entries,
            vec![("A-1".to_owned(), 45), ("B-2".to_owned(), 45)]
        );
        assert_eq!(day.segments.len(), 1);
        assert_eq!(day.segments[0].pieces.len(), 2);
    }

    /// Intervals that neither overlap nor touch are separate segments, and each
    /// ticket takes the whole of its own.
    #[test]
    fn disjoint_intervals_are_separate_segments() {
        let day = date(2026, 10, 20);
        let allocations = allocate_day(
            &[
                ("A-1", local(day, 9, 0, true), local(day, 10, 0, true)),
                ("B-2", local(day, 14, 0, true), local(day, 15, 0, true)),
            ],
            day,
            day,
        );
        let day = &allocations[0];
        assert_eq!(day.segments.len(), 2);
        assert_eq!(day.wall_minutes, 120);
        assert_eq!(
            day.entries,
            vec![("A-1".to_owned(), 60), ("B-2".to_owned(), 60)]
        );
    }

    /// A chain A–B–C where A and C do not overlap but both touch B is one
    /// segment, and the shares are pro-rata to what each covers.
    #[test]
    fn a_chain_through_a_middle_interval_is_one_segment() {
        let day = date(2026, 10, 20);
        // A 09:00–10:00, B 10:00–11:00, C 11:00–12:00: 3h of wall clock, 1h
        // each.
        let allocations = allocate_day(
            &[
                ("A-1", local(day, 9, 0, true), local(day, 10, 0, true)),
                ("B-2", local(day, 10, 0, true), local(day, 11, 0, true)),
                ("C-3", local(day, 11, 0, true), local(day, 12, 0, true)),
            ],
            day,
            day,
        );
        let day = &allocations[0];
        assert_eq!(day.segments.len(), 1, "touching intervals chain");
        assert_eq!(day.segments[0].pieces.len(), 3);
        assert_eq!(day.wall_minutes, 180);
        assert_eq!(
            day.entries,
            vec![
                ("A-1".to_owned(), 60),
                ("B-2".to_owned(), 60),
                ("C-3".to_owned(), 60)
            ]
        );
    }

    /// A segment from 23:00 to 01:30 local stays on the date it started on
    /// (spec 11 §1 step 1).
    #[test]
    fn work_before_the_boundary_stays_on_the_date_it_started() {
        let day = date(2026, 10, 20);
        let allocations = allocate_day(
            &[(
                "A-1",
                local(day, 23, 0, true),
                local(day + TimeDelta::days(1), 1, 30, true),
            )],
            day,
            day + TimeDelta::days(1),
        );
        assert_eq!(allocations.len(), 1, "the whole run is the 20th's day");
        assert_eq!(allocations[0].date, day);
        assert_eq!(allocations[0].wall_minutes, 150);
        assert_eq!(allocations[0].entries, vec![("A-1".to_owned(), 150)]);
    }

    /// An interval crossing the boundary is cut in two, one piece per date.
    #[test]
    fn an_interval_crossing_the_boundary_lands_on_two_dates() {
        let day = date(2026, 10, 20);
        let allocations = allocate_day(
            &[("A-1", local(day, 3, 0, true), local(day, 5, 0, true))],
            day - TimeDelta::days(1),
            day,
        );
        assert_eq!(allocations.len(), 2);
        assert_eq!(allocations[0].date, day - TimeDelta::days(1));
        assert_eq!(allocations[0].wall_minutes, 60);
        assert_eq!(allocations[1].date, day);
        assert_eq!(allocations[1].wall_minutes, 60);
        assert_eq!(allocations[1].entries, vec![("A-1".to_owned(), 60)]);
    }

    /// The night the clock goes back: the repeated hour is real time, so a run
    /// through it is credited what actually passed, and the window it belongs
    /// to is the 25-hour one.
    #[test]
    fn a_dst_change_night_keeps_the_real_duration() {
        let day = date(2026, 10, 24);
        // 01:00 CEST (23:00Z on the 24th) to 03:30 CET (02:30Z on the 25th):
        // 3h30 of real time, all inside the 24th's window (which ends at 04:00
        // local on the 25th, 03:00Z).
        let allocations = allocate_day(
            &[(
                "A-1",
                at("2026-10-24T23:00:00Z"),
                at("2026-10-25T02:30:00Z"),
            )],
            day,
            day + TimeDelta::days(1),
        );
        assert_eq!(allocations.len(), 1);
        assert_eq!(allocations[0].date, day);
        assert_eq!(allocations[0].wall_minutes, 210);
        assert_eq!(
            (allocations[0].segments[0].end - allocations[0].segments[0].start),
            TimeDelta::minutes(210)
        );
    }

    /// An entry that rounds to zero is dropped, and the day's entries still add
    /// up to the day's wall clock.
    #[test]
    fn rounding_keeps_the_day_total() {
        let day = date(2026, 10, 20);
        // One segment of 100 minutes shared by three tickets active for the
        // same 100 minutes: 33.33 each. Three floors are 33 → 99, so one entry
        // keeps the minute that is left.
        let started = local(day, 9, 0, true);
        let ended = local(day, 10, 40, true);
        let allocations = allocate_day(
            &[
                ("A-1", started, ended),
                ("B-2", started, ended),
                ("C-3", started, ended),
            ],
            day,
            day,
        );
        let the_day = &allocations[0];
        assert_eq!(the_day.wall_minutes, 100);
        let total: u32 = the_day.entries.iter().map(|(_, minutes)| minutes).sum();
        assert_eq!(total, the_day.wall_minutes, "{:?}", the_day.entries);
        assert_eq!(the_day.entries.iter().map(|(_, m)| *m).max(), Some(34));
        assert_eq!(the_day.entries.iter().map(|(_, m)| *m).min(), Some(33));

        // A ticket that barely appears rounds away, and its share is not given
        // to anyone: 30 s of B-2 against 3 h of A-1 in one segment is 0.498 of
        // a minute of wall clock, which is a whole minute only after rounding
        // the *day* — that minute goes to A-1, whose fraction is larger.
        let allocations = allocate_day(
            &[
                ("A-1", local(day, 13, 0, true), local(day, 16, 0, true)),
                (
                    "B-2",
                    local(day, 13, 0, true),
                    local(day, 13, 0, true) + TimeDelta::seconds(30),
                ),
            ],
            day,
            day,
        );
        let the_day = &allocations[0];
        assert_eq!(the_day.entries, vec![("A-1".to_owned(), 180)]);
        assert_eq!(
            the_day.wall_minutes, 180,
            "the dropped share is not given away"
        );
    }

    /// A date without work is not in the allocations at all: there is nothing
    /// to allocate and nothing to export.
    #[test]
    fn a_date_without_work_has_no_allocation() {
        let day = date(2026, 10, 20);
        let allocations = allocate_day(
            &[("A-1", local(day, 9, 0, true), local(day, 10, 0, true))],
            day - TimeDelta::days(2),
            day + TimeDelta::days(2),
        );
        assert_eq!(allocations.len(), 1);
        assert_eq!(allocations[0].date, day);
    }

    /// An inverted range has nothing to allocate; a boundary inside the
    /// spring-forward gap makes the range have no window.
    #[test]
    fn an_inverted_range_is_empty_and_a_gap_has_no_window() {
        let day = date(2026, 10, 20);
        assert!(
            allocate(
                &intervals(&[(
                    "A-1",
                    day.and_hms_opt(0, 0, 0).unwrap().and_utc(),
                    day.and_hms_opt(1, 0, 0).unwrap().and_utc()
                )]),
                day,
                day - TimeDelta::days(1),
                DayBoundary::default(),
                Madrid,
            )
            .expect("no day is looked at")
            .is_empty()
        );

        assert_eq!(
            allocate(
                &intervals(&[(
                    "A-1",
                    at("2026-03-28T08:00:00Z"),
                    at("2026-03-28T09:00:00Z")
                )]),
                date(2026, 3, 29),
                date(2026, 3, 29),
                DayBoundary::new(chrono::NaiveTime::from_hms_opt(2, 30, 0).unwrap()),
                Madrid,
            ),
            None,
            "02:30 does not exist on the spring-forward Sunday"
        );
    }

    /// The allocations of a date cover exactly its segments, and a merged
    /// interval of one ticket is one piece (spec 05 §6 step 5).
    #[test]
    fn the_share_of_a_ticket_is_its_own_union_inside_the_segment() {
        let day = date(2026, 10, 20);
        // A: 13:00–14:00 and 14:00–15:00 (one merged piece of 2h), B:
        // 13:30–14:30 (1h). W = 2h, t_A = 2h, t_B = 1h → A 80m, B 40m.
        let allocations = allocate_day(
            &[
                ("A-1", local(day, 13, 0, true), local(day, 14, 0, true)),
                ("A-1", local(day, 14, 0, true), local(day, 15, 0, true)),
                ("B-2", local(day, 13, 30, true), local(day, 14, 30, true)),
            ],
            day,
            day,
        );
        let day = &allocations[0];
        assert_eq!(day.wall_minutes, 120);
        assert_eq!(
            day.entries,
            vec![("A-1".to_owned(), 80), ("B-2".to_owned(), 40)]
        );
        assert_eq!(
            day.segments[0].pieces.len(),
            2,
            "the merged interval is one piece"
        );
    }
}
