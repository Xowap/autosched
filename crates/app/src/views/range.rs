//! The one date-range control of the application
//! (`docs/spec/14-work-log.md` §Header, `docs/spec/11-everhour-export.md` §3b).
//!
//! The Work log and the Everhour export both ask the same question — *which
//! days am I looking at?* — so they ask it with the same control instead of two
//! pickers that drift apart: a GPUI Kit [`DatePicker`] in range mode with the
//! app's presets beside it, and the days the user picked as a [`DateRange`].
//!
//! The control is an `Entity` the page owns and subscribes to: a change emits
//! [`RangeEvent`], and the page reloads with [`RangeControl::range`]. The
//! presets are resolved against the clock the control was built with; the page
//! re-resolves the *selected* one against the clock of the moment, so a page
//! left open overnight shows the week it is on (see [`RangeControl::preset`]).

use chrono::{DateTime, Datelike as _, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::date_picker::{
    DatePicker, DatePickerEvent, DatePickerState, DateRangePreset,
};
use gpui_kit::{
    AppContext as _, Context, ElementId, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window, div,
};

use autosched_core::day;

/// An inclusive range of local days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateRange {
    /// First day.
    pub from: NaiveDate,
    /// Last day, included.
    pub to: NaiveDate,
}

impl DateRange {
    /// The range of `from …= to`.
    pub fn new(from: NaiveDate, to: NaiveDate) -> Self {
        Self { from, to }
    }

    /// The days of the range, oldest first.
    pub fn days(self) -> Vec<NaiveDate> {
        day::days_between(self.from, self.to)
    }
}

/// The named ranges the app offers, resolved against the clock when they are
/// used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangePreset {
    /// Monday to Sunday of the week `now` falls in.
    ThisWeek,
    /// The week before it.
    LastWeek,
    /// The calendar month `now` falls in.
    ThisMonth,
    /// The calendar month before it.
    LastMonth,
}

impl RangePreset {
    /// Every preset, in the order a picker that offers all of them lists them.
    pub const ALL: [RangePreset; 4] = [
        RangePreset::ThisWeek,
        RangePreset::LastWeek,
        RangePreset::ThisMonth,
        RangePreset::LastMonth,
    ];

    /// The label the picker shows.
    pub fn label(self) -> &'static str {
        match self {
            RangePreset::ThisWeek => "This week",
            RangePreset::LastWeek => "Last week",
            RangePreset::ThisMonth => "This month",
            RangePreset::LastMonth => "Last month",
        }
    }

    /// The days of the preset, relative to `now` read in `tz`.
    ///
    /// The preset is resolved against the clock every time it is used, so a
    /// page left open overnight does not keep showing yesterday's week.
    pub fn dates(self, now: DateTime<Utc>, tz: Tz) -> DateRange {
        let today = now.with_timezone(&tz).date_naive();
        let monday = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
        match self {
            RangePreset::ThisWeek => DateRange::new(monday, monday + Duration::days(6)),
            RangePreset::LastWeek => {
                DateRange::new(monday - Duration::days(7), monday - Duration::days(1))
            }
            RangePreset::ThisMonth => month_of(today),
            RangePreset::LastMonth => {
                let previous = month_of(today).from - Duration::days(1);
                month_of(previous)
            }
        }
    }
}

/// The calendar month `date` falls in.
fn month_of(date: NaiveDate) -> DateRange {
    let first = date.with_day(1).expect("the first of a month exists");
    let next = match first.month() {
        12 => NaiveDate::from_ymd_opt(first.year() + 1, 1, 1),
        month => NaiveDate::from_ymd_opt(first.year(), month + 1, 1),
    }
    .expect("the first of the next month exists");
    DateRange::new(
        first,
        next.pred_opt().expect("a day before the first of a month"),
    )
}

/// What a [`RangeControl`] tells its page: the days it now covers.
///
/// The state is the control's, so the page reads it with
/// [`RangeControl::range`]; the event only says *that* it changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeEvent {
    /// The range changed (a preset, or a range picked in the calendar).
    Changed,
}

/// The app's date-range control: a range picker with the presets of `offers`.
pub struct RangeControl {
    /// The control's element: the id the page's tests and the spec's ids name
    /// (`worklog-range`, `export-range`). The picker inside has an id of its
    /// own that nothing outside the Kit can set, so the control carries the
    /// stable one.
    id: ElementId,
    picker: Entity<DatePickerState>,
    range: DateRange,
    /// The preset the range is equal to, when it is one of `offers`.
    preset: Option<RangePreset>,
    /// The presets this control offers, in the order the picker lists them.
    offers: Vec<RangePreset>,
    /// The clock the preset *values* are resolved against, and the time zone
    /// the days are read in: both come from the caller, which owns the clock.
    now: DateTime<Utc>,
    tz: Tz,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RangeEvent> for RangeControl {}

impl RangeControl {
    /// A control named `id`, offering `offers` (the first one is what it opens
    /// on), resolving its presets with `now` read in `tz`.
    pub fn new(
        id: impl Into<ElementId>,
        offers: &[RangePreset],
        now: DateTime<Utc>,
        tz: Tz,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let default = offers.first().copied().unwrap_or(RangePreset::ThisWeek);
        let range = default.dates(now, tz);
        let picker = cx.new(|cx| {
            // The range as `19 Oct - 25 Oct`: the pages that carry this control
            // show the full range with its year beside it, so the picker keeps
            // the short form its own width holds.
            let mut picker = DatePickerState::range(window, cx).date_format("%d %b");
            picker.set_date((range.from, range.to), window, cx);
            picker
        });
        let subscriptions = vec![cx.subscribe_in(
            &picker,
            window,
            |this: &mut Self, _, event: &DatePickerEvent, _, cx| {
                // A range picker reports the day it has so far — a first click
                // is half a range, and only a complete one is a range to look
                // at.
                let DatePickerEvent::Change(value) = event;
                let (Some(from), Some(to)) = (value.date().start(), value.date().end()) else {
                    return;
                };
                this.adopt(DateRange::new(from, to), cx);
            },
        )];

        Self {
            id: id.into(),
            picker,
            range,
            preset: Some(default),
            offers: offers.to_vec(),
            now,
            tz,
            _subscriptions: subscriptions,
        }
    }

    /// The days the control covers.
    pub fn range(&self) -> DateRange {
        self.range
    }

    /// The preset the range is equal to, when it is one of the offered ones.
    ///
    /// A page reads it to resolve the range again against the clock of the
    /// moment — "this week" is not the days of the week the window opened in.
    /// `None` is a range the user picked in the calendar, which is what it is
    /// and never moves on its own.
    pub fn preset(&self) -> Option<RangePreset> {
        self.preset
    }

    /// Take `range` as the value, work out which preset it is, and tell the
    /// page.
    fn adopt(&mut self, range: DateRange, cx: &mut Context<Self>) {
        self.range = range;
        self.preset = self
            .offers
            .iter()
            .copied()
            .find(|preset| preset.dates(self.now, self.tz) == range);
        cx.emit(RangeEvent::Changed);
        cx.notify();
    }

    /// The picker's presets, as the popup lists them.
    fn presets(&self) -> Vec<DateRangePreset> {
        self.offers
            .iter()
            .map(|preset| {
                let dates = preset.dates(self.now, self.tz);
                DateRangePreset::range(preset.label(), dates.from, dates.to)
            })
            .collect()
    }
}

impl Render for RangeControl {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(self.id.clone())
            .test_support()
            .flex_none()
            .min_w_0()
            // The width is the picker's own: it is exactly as wide as what it
            // shows, so the field after it is placed after it (a declared
            // width on the wrapper would be painted, not laid out).
            .child(
                DatePicker::new(&self.picker)
                    .small()
                    .placeholder("Pick a range")
                    .presets(self.presets()),
            )
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use chrono_tz::Europe::Madrid;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("a valid date")
    }

    /// The demo instant: 27 October 2026, a Tuesday.
    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-27T09:00:00Z")
            .expect("a valid instant")
            .with_timezone(&Utc)
    }

    #[test]
    fn the_week_presets_are_monday_to_sunday() {
        // 2026-10-26 is the Monday of the week the demo instant falls in
        // (spec 14 §Header: the range is local days).
        assert_eq!(
            RangePreset::ThisWeek.dates(now(), Madrid),
            DateRange::new(date(2026, 10, 26), date(2026, 11, 1))
        );
        assert_eq!(
            RangePreset::LastWeek.dates(now(), Madrid),
            DateRange::new(date(2026, 10, 19), date(2026, 10, 25))
        );
    }

    #[test]
    fn the_month_presets_cover_whole_calendar_months() {
        assert_eq!(
            RangePreset::ThisMonth.dates(now(), Madrid),
            DateRange::new(date(2026, 10, 1), date(2026, 10, 31))
        );
        assert_eq!(
            RangePreset::LastMonth.dates(now(), Madrid),
            DateRange::new(date(2026, 9, 1), date(2026, 9, 30))
        );
        // A January looks back at the December of the year before.
        let january = DateTime::parse_from_rfc3339("2027-01-15T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            RangePreset::LastMonth.dates(january, Madrid),
            DateRange::new(date(2026, 12, 1), date(2026, 12, 31))
        );
    }

    #[test]
    fn a_range_lists_its_days_oldest_first() {
        let range = DateRange::new(date(2026, 10, 26), date(2026, 10, 28));
        assert_eq!(
            range.days(),
            [date(2026, 10, 26), date(2026, 10, 27), date(2026, 10, 28)]
        );
        assert!(
            DateRange::new(date(2026, 10, 28), date(2026, 10, 26))
                .days()
                .is_empty()
        );
    }

    #[test]
    fn every_preset_has_a_label_of_its_own() {
        let labels: Vec<&str> = RangePreset::ALL
            .iter()
            .map(|preset| preset.label())
            .collect();
        assert_eq!(
            labels,
            ["This week", "Last week", "This month", "Last month"]
        );
    }
}
