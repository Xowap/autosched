//! Working hours and the focus hours available before a deadline
//! (`docs/spec/04-scheduling.md` §Work hours).
//!
//! Pure and timezone-aware: the schedule carries a [`chrono_tz::Tz`] and the
//! only time input is the caller-provided `now`.

use chrono::{DateTime, Datelike, MappedLocalTime, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::{Europe, Tz};

/// The user's working week: which days, which window, and how much of the
/// window is eaten by meetings.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkSchedule {
    /// Timezone the days and the window are expressed in.
    pub tz: Tz,
    /// Working days.
    pub days: Vec<Weekday>,
    /// Start of the daily window (local time).
    pub start: NaiveTime,
    /// End of the daily window (local time).
    pub end: NaiveTime,
    /// Fraction of the window lost to meetings, `0.0 ..= 1.0`.
    pub meeting_fraction: f64,
}

impl Default for WorkSchedule {
    /// The defaults of `~/.config/autosched/config.toml`: Europe/Madrid,
    /// Mon–Fri 09:00–18:00, half the time in meetings.
    fn default() -> Self {
        Self {
            tz: Europe::Madrid,
            days: vec![
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
            ],
            start: NaiveTime::from_hms_opt(9, 0, 0).expect("09:00 is a valid time"),
            end: NaiveTime::from_hms_opt(18, 0, 0).expect("18:00 is a valid time"),
            meeting_fraction: 0.5,
        }
    }
}

impl WorkSchedule {
    /// `true` if `day` is a working day.
    pub fn is_workday(&self, day: Weekday) -> bool {
        self.days.contains(&day)
    }

    /// Focus hours available from `now` until the end of `deadline`; see
    /// [`available_focus_hours`].
    pub fn focus_hours_until(&self, now: DateTime<Utc>, deadline: NaiveDate) -> f64 {
        available_focus_hours(now, deadline, self)
    }
}

/// The focus hours available between `now` and `deadline` at `end`, in the
/// schedule's timezone.
///
/// Counts only the configured [`WorkSchedule::days`] and the daily
/// `[start, end]` window, iterating day by day so that DST transitions are
/// handled exactly (the window of a day may be 23 or 25 hours long around a
/// transition), then multiplies by `1 − meeting_fraction`.
///
/// Returns `0.0` when the deadline is in the past, when the schedule has no
/// working day or an empty window, or when the deadline day has no such local
/// time (DST gap).
pub fn available_focus_hours(
    now: DateTime<Utc>,
    deadline: NaiveDate,
    schedule: &WorkSchedule,
) -> f64 {
    if schedule.days.is_empty() || schedule.end <= schedule.start {
        return 0.0;
    }
    let local_now = now.with_timezone(&schedule.tz);
    let Some(deadline_end) = local_datetime(&schedule.tz, deadline, schedule.end) else {
        return 0.0;
    };
    if deadline_end <= local_now {
        return 0.0;
    }

    let mut raw_hours = 0.0;
    let mut day = local_now.date_naive();
    while day <= deadline {
        if schedule.is_workday(day.weekday())
            && let (Some(start), Some(end)) = (
                local_datetime(&schedule.tz, day, schedule.start),
                local_datetime(&schedule.tz, day, schedule.end),
            )
        {
            let from = start.max(local_now);
            let to = end.min(deadline_end);
            if to > from {
                raw_hours += (to - from).num_milliseconds() as f64 / 3_600_000.0;
            }
        }
        match day.succ_opt() {
            Some(next) => day = next,
            None => break,
        }
    }

    let meeting_fraction = schedule.meeting_fraction.clamp(0.0, 1.0);
    raw_hours * (1.0 - meeting_fraction)
}

/// Resolves a local wall-clock time in `tz`, taking the earlier instant of an
/// ambiguous (repeated) hour and `None` for a nonexistent one (DST gap).
fn local_datetime(tz: &Tz, date: NaiveDate, time: NaiveTime) -> Option<DateTime<Tz>> {
    match tz.from_local_datetime(&date.and_time(time)) {
        MappedLocalTime::Single(dt) => Some(dt),
        MappedLocalTime::Ambiguous(earlier, _) => Some(earlier),
        MappedLocalTime::None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveTime, Offset, TimeZone, Timelike};
    use chrono_tz::Europe::Madrid;

    fn at(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).expect("valid time")
    }

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
    }

    /// Parses an RFC3339 instant, as `AUTOSCHED_NOW` provides it.
    fn now(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .expect("valid rfc3339 timestamp")
            .with_timezone(&Utc)
    }

    fn office_hours() -> WorkSchedule {
        WorkSchedule {
            tz: Madrid,
            days: vec![
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
            ],
            start: at(9, 0),
            end: at(18, 0),
            meeting_fraction: 0.0,
        }
    }

    #[test]
    fn defaults_match_the_config_document() {
        let schedule = WorkSchedule::default();
        assert_eq!(schedule.tz, Europe::Madrid);
        assert_eq!(schedule.days.len(), 5);
        assert!(!schedule.is_workday(Weekday::Sat));
        assert_eq!(schedule.start, at(9, 0));
        assert_eq!(schedule.end, at(18, 0));
        assert_eq!(schedule.meeting_fraction, 0.5);
    }

    #[test]
    fn now_inside_work_hours_counts_the_rest_of_the_day() {
        let schedule = office_hours();
        // Wednesday 2026-10-21, 13:00 CEST.
        let hours = available_focus_hours(
            now("2026-10-21T13:00:00+02:00"),
            date(2026, 10, 21),
            &schedule,
        );
        assert_eq!(hours, 5.0);
    }

    #[test]
    fn now_before_work_hours_counts_the_whole_day() {
        let schedule = office_hours();
        let hours = available_focus_hours(
            now("2026-10-21T07:00:00+02:00"),
            date(2026, 10, 21),
            &schedule,
        );
        assert_eq!(hours, 9.0);
    }

    #[test]
    fn now_after_work_hours_counts_nothing_today() {
        let schedule = office_hours();
        let hours = available_focus_hours(
            now("2026-10-21T19:00:00+02:00"),
            date(2026, 10, 21),
            &schedule,
        );
        assert_eq!(hours, 0.0);
    }

    #[test]
    fn weekends_are_skipped() {
        let schedule = office_hours();
        // Friday 2026-10-23 09:00 CEST through Monday 2026-10-26 (CET).
        let hours = available_focus_hours(
            now("2026-10-23T09:00:00+02:00"),
            date(2026, 10, 26),
            &schedule,
        );
        assert_eq!(hours, 18.0);
    }

    #[test]
    fn meeting_fraction_is_applied() {
        let mut schedule = office_hours();
        schedule.meeting_fraction = 0.5;
        let hours = available_focus_hours(
            now("2026-10-21T07:00:00+02:00"),
            date(2026, 10, 21),
            &schedule,
        );
        assert_eq!(hours, 4.5);
    }

    #[test]
    fn deadline_in_the_past_returns_zero() {
        let schedule = office_hours();
        let hours = available_focus_hours(
            now("2026-10-21T07:00:00+02:00"),
            date(2026, 10, 20),
            &schedule,
        );
        assert_eq!(hours, 0.0);
    }

    #[test]
    fn deadline_tomorrow_counts_both_days() {
        let schedule = office_hours();
        // Thursday 2026-10-22 09:00+02:00, deadline Friday 2026-10-23.
        let hours = available_focus_hours(
            now("2026-10-22T09:00:00+02:00"),
            date(2026, 10, 23),
            &schedule,
        );
        assert_eq!(hours, 18.0);
    }

    #[test]
    fn empty_window_or_no_days_returns_zero() {
        let mut schedule = office_hours();
        schedule.days.clear();
        assert_eq!(
            available_focus_hours(
                now("2026-10-21T07:00:00+02:00"),
                date(2026, 10, 21),
                &schedule
            ),
            0.0
        );

        let mut schedule = office_hours();
        schedule.start = at(18, 0);
        schedule.end = at(9, 0);
        assert_eq!(
            available_focus_hours(
                now("2026-10-21T07:00:00+02:00"),
                date(2026, 10, 21),
                &schedule
            ),
            0.0
        );
    }

    #[test]
    fn focus_hours_until_matches_the_free_function() {
        let schedule = office_hours();
        let instant = now("2026-10-21T13:00:00+02:00");
        assert_eq!(
            schedule.focus_hours_until(instant, date(2026, 10, 22)),
            available_focus_hours(instant, date(2026, 10, 22), &schedule)
        );
    }

    /// Europe/Madrid moves from CEST (+02:00) to CET (+01:00) on
    /// Sunday 2026-10-25 at 03:00 local: the 02:00–02:59 hour happens twice.
    /// A window that contains the repeat therefore lasts 7 real hours even
    /// though it is 6 wall-clock hours wide.
    #[test]
    fn dst_fall_back_2026_10_25_counts_the_repeated_hour_once_per_real_time() {
        let schedule = WorkSchedule {
            tz: Madrid,
            days: vec![Weekday::Sun],
            start: at(0, 0),
            end: at(6, 0),
            meeting_fraction: 0.0,
        };
        let hours = available_focus_hours(
            // 2026-10-25 00:00 CEST = 2026-10-24 22:00 UTC.
            now("2026-10-25T00:00:00+02:00"),
            date(2026, 10, 25),
            &schedule,
        );
        assert_eq!(hours, 7.0);

        // Starting after the switch, 04:00 CET (03:00 UTC) → 06:00 CET = 2h.
        let hours = available_focus_hours(
            now("2026-10-25T03:00:00+00:00"),
            date(2026, 10, 25),
            &schedule,
        );
        assert_eq!(hours, 2.0);
    }

    /// Across the transition the offset changes, so the same *wall-clock*
    /// window is worth one hour more of real time on the Sunday, and the
    /// days after it are CET. Office hours only see the offset through the
    /// conversion of `now`, which must stay exact.
    #[test]
    fn dst_fall_back_keeps_office_hours_exact() {
        let schedule = office_hours();
        // Friday 2026-10-23 12:00 CEST = 10:00 UTC, still on summer time.
        let instant = now("2026-10-23T12:00:00+02:00");
        let friday = instant.with_timezone(&Madrid);
        assert_eq!(friday.hour(), 12);
        assert_eq!(friday.offset().fix().local_minus_utc(), 2 * 3600);
        // Friday 6h + Monday 9h = 15h; Monday is CET already.
        assert_eq!(
            available_focus_hours(instant, date(2026, 10, 26), &schedule),
            15.0
        );
        // CET after the transition: 2026-10-27 13:00 local = 12:00 UTC.
        let after = Utc
            .with_ymd_and_hms(2026, 10, 27, 12, 0, 0)
            .single()
            .expect("valid instant");
        let tuesday = after.with_timezone(&Madrid);
        assert_eq!(tuesday.hour(), 13);
        assert_eq!(tuesday.offset().fix().local_minus_utc(), 3600);
        // 13:00 → 18:00 = 5h.
        assert_eq!(
            available_focus_hours(after, date(2026, 10, 27), &schedule),
            5.0
        );
    }

    /// Europe/Madrid 2026-03-29: 02:00 CET → 03:00 CEST, so the window
    /// 01:00–06:00 lasts 4 real hours although the wall clock advances 5.
    #[test]
    fn dst_spring_forward_window_is_one_hour_shorter_than_wall_clock() {
        let schedule = WorkSchedule {
            tz: Madrid,
            days: vec![Weekday::Sun],
            start: at(1, 0),
            end: at(6, 0),
            meeting_fraction: 0.0,
        };
        let hours = available_focus_hours(
            now("2026-03-29T00:00:00+01:00"),
            date(2026, 3, 29),
            &schedule,
        );
        assert_eq!(hours, 4.0);
    }

    /// A daily window that *starts* inside the spring-forward gap has no such
    /// local time that day; that day is skipped.
    #[test]
    fn dst_gap_day_window_start_is_skipped() {
        let schedule = WorkSchedule {
            tz: Madrid,
            days: vec![Weekday::Sun],
            start: at(2, 30),
            end: at(6, 0),
            meeting_fraction: 0.0,
        };
        let hours = available_focus_hours(
            now("2026-03-29T00:00:00+01:00"),
            date(2026, 3, 29),
            &schedule,
        );
        assert_eq!(hours, 0.0);
    }
}
