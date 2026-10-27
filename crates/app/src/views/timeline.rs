//! The day timeline: horizontal bars over one day window, one lane per ticket
//! (`docs/spec/14-work-log.md` §Day list, `docs/spec/11-everhour-export.md`
//! §3b).
//!
//! The Work log and the Everhour export preview show the same picture — what
//! was worked on when, inside a 04:00–04:00 window — so they share this
//! component instead of drawing two bars that drift apart: the Work log draws
//! one lane per ticket with one bar per interval, the preview one lane per
//! continuous segment (whose bars belong to different tickets, which is why
//! every bar carries its own colour rather than inheriting its lane's).
//!
//! Colours are the theme's chart scale — no literal colour lives here (Design
//! Guides §Color and themes). Which ticket takes which entry is the caller's
//! decision, from [`ticket_color`]: a timeline that colours two of its lanes
//! alike is unreadable, so the palette is indexed by the ticket's position in
//! the day, not by a hash of its identifier.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, ThemeStyled as _, h_flex, v_flex};
use gpui_kit::{
    App, ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
    rems,
};

use crate::shell::space;

/// Height of one lane's track.
const TRACK_HEIGHT: f32 = 14.;

/// Width of the label column of a lane, in rem.
const LABEL_WIDTH_REMS: f32 = 9.;

/// Number of grid lines drawn inside a track, evenly spaced.
const GRID_LINES: usize = 3;

/// One bar of a [`DayTimeline`]: what was worked on, and when.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineBar {
    /// Ticket the bar stands for; it is what the bar announces, so the picture
    /// is readable without seeing it.
    pub ticket: String,
    /// Start of the bar (inside the timeline's window).
    pub start: DateTime<Utc>,
    /// End of the bar (inside the timeline's window).
    pub end: DateTime<Utc>,
    /// The bar's colour: its ticket's entry in the palette.
    pub color: Hsla,
}

/// One lane of a [`DayTimeline`]: a label and the bars under it.
///
/// A lane keeps its bars from overlapping: the Work log puts one ticket per
/// lane, so its bars are the ticket's merged intervals. An export segment puts
/// the intervals of several tickets in one lane, each in its ticket's colour.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineLane {
    /// The lane's element: a caller that draws several lanes must tell them
    /// apart, exactly as it does for a list's rows. The bars of the lane get
    /// their own elements under it.
    pub id: ElementId,
    /// Text at the lane's left edge, in the timeline's own reading order.
    pub label: SharedString,
    /// The label's own colour (the dot in front of it).
    pub color: Hsla,
    /// The bars, in any order; they are drawn where their instants fall.
    pub bars: Vec<TimelineBar>,
}

/// The lane of one ticket: its label and one bar per merged interval, all in
/// the ticket's colour.
///
/// The intervals are `[start, end)` pairs — the shape
/// [`merge_by_ticket`](autosched_core::worklog::merge_by_ticket) yields and the
/// report line of spec 05 §6 is built from.
pub fn lane_of(
    id: impl Into<ElementId>,
    ticket: &str,
    color: Hsla,
    intervals: &[(DateTime<Utc>, DateTime<Utc>)],
) -> TimelineLane {
    TimelineLane {
        id: id.into(),
        label: SharedString::from(ticket.to_owned()),
        color,
        bars: intervals
            .iter()
            .map(|(start, end)| TimelineBar {
                ticket: ticket.to_owned(),
                start: *start,
                end: *end,
                color,
            })
            .collect(),
    }
}

/// The colour of ticket `index` of `count` in a timeline: one of the theme's
/// chart colours.
///
/// The position is the key and not the identifier, because two tickets of one
/// day must be told apart: a hash would put two of them on the same colour
/// often enough to make the timeline unreadable. The caller paints the ticket's
/// dot and its bars with the same colour, so the two always agree within a day.
///
/// The theme's chart scale is a ramp of one hue, so its neighbouring entries
/// are close: a timeline spreads `count` tickets over the whole ramp rather
/// than taking the entries in order, which is what makes the first two lanes
/// of a day as different as the palette allows. `count` is the number of
/// tickets the timeline draws and is never zero.
pub fn ticket_color(index: usize, count: usize, cx: &App) -> Hsla {
    let theme = cx.theme();
    let palette = [
        theme.chart_1,
        theme.chart_2,
        theme.chart_3,
        theme.chart_4,
        theme.chart_5,
    ];
    // More tickets than entries: the ramp is cycled, and two of the day's
    // tickets may share a colour.
    let entry = match count <= palette.len() {
        true => index * palette.len() / count,
        false => index % palette.len(),
    };
    palette[entry]
}

/// A day timeline: every bar of `lanes` placed on the `[start, end)` window,
/// with its hours as an axis under the tracks.
///
/// The window is the day window the caller computed (spec 11 §1) — the bars are
/// positioned by their instant inside it, so a bar that starts before the
/// window is clamped to its left edge and one that ends after it to the right
/// one. The axis labels a quarter of the window each, which for a 24 h window
/// is every six hours.
#[derive(IntoElement)]
pub struct DayTimeline {
    id: ElementId,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    tz: Tz,
    lanes: Vec<TimelineLane>,
}

impl DayTimeline {
    /// An empty timeline over `[start, end)`.
    pub fn new(id: impl Into<ElementId>, start: DateTime<Utc>, end: DateTime<Utc>, tz: Tz) -> Self {
        Self {
            id: id.into(),
            start,
            end,
            tz,
            lanes: Vec::new(),
        }
    }

    /// Add every lane of `lanes`, under the ones already added.
    pub fn lanes(mut self, lanes: impl IntoIterator<Item = TimelineLane>) -> Self {
        self.lanes.extend(lanes);
        self
    }

    /// Where `at` falls in the window, as a fraction of its length.
    ///
    /// Clamped to `0.0 ..= 1.0`: a bar whose instants come from a wider range
    /// (an interval the caller clipped) must not overflow its track.
    fn fraction(&self, at: DateTime<Utc>) -> f32 {
        let total = (self.end - self.start).num_milliseconds() as f64;
        if total <= 0.0 {
            return 0.0;
        }
        let offset = (at - self.start).num_milliseconds() as f64;
        (offset / total).clamp(0.0, 1.0) as f32
    }

    /// `09:12` at `at`, in the timeline's own time zone.
    fn clock(&self, at: DateTime<Utc>) -> String {
        at.with_timezone(&self.tz).format("%H:%M").to_string()
    }
}

impl RenderOnce for DayTimeline {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let rem = window.rem_size();
        let label_width = rem * LABEL_WIDTH_REMS;

        let tracks: Vec<gpui_kit::AnyElement> = self
            .lanes
            .iter()
            .map(|lane| {
                let bars: Vec<gpui_kit::AnyElement> = lane
                    .bars
                    .iter()
                    .enumerate()
                    .map(|(index, bar)| {
                        let left = self.fraction(bar.start);
                        // A bar shorter than a fraction of a pixel would
                        // vanish: it keeps a sliver at its position instead.
                        let width = (self.fraction(bar.end) - left).max(0.004);
                        div()
                            .id((lane.id.clone(), index.to_string()))
                            .role(Role::Image)
                            .aria_label(SharedString::from(format!(
                                "{} · {} – {}",
                                bar.ticket,
                                self.clock(bar.start),
                                self.clock(bar.end)
                            )))
                            .test_support()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(left))
                            .w(relative(width))
                            .bg(bar.color)
                            .rounded_sm()
                            .into_any_element()
                    })
                    .collect();

                // The bars are a picture: without a name, a screen reader
                // reads an empty box. The lane announces its ticket and the
                // count, each bar its own ticket and instants.
                h_flex()
                    .id(lane.id.clone())
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(format!(
                        "{} · {} interval{}",
                        lane.label,
                        lane.bars.len(),
                        if lane.bars.len() == 1 { "" } else { "s" }
                    )))
                    .test_support()
                    .items_center()
                    .gap(rems(space::GROUP_GAP))
                    .child(
                        div()
                            .flex_none()
                            .w(label_width)
                            .flex()
                            .items_center()
                            .gap(rems(space::LABEL_GAP))
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_none()
                                    .size_2()
                                    .rounded_full_style(cx)
                                    .bg(lane.color),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .child(lane.label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .relative()
                            .h(px(TRACK_HEIGHT))
                            .rounded_sm()
                            .bg(cx.theme().muted)
                            .children(
                                (1..=GRID_LINES)
                                    .map(|line| {
                                        div()
                                            .absolute()
                                            .top_0()
                                            .bottom_0()
                                            .left(relative(line as f32 / (GRID_LINES + 1) as f32))
                                            .w(px(1.))
                                            .bg(cx.theme().chart_grid)
                                            .into_any_element()
                                    })
                                    .collect::<Vec<_>>(),
                            )
                            .children(bars),
                    )
                    .into_any_element()
            })
            .collect();

        // The axis is the same two-column layout as a lane, so every label
        // sits exactly under its grid line.
        let mut axis = h_flex()
            .items_center()
            .gap(rems(space::GROUP_GAP))
            .child(div().flex_none().w(label_width));
        let mut track = div().flex_1().min_w_0().flex().items_center();
        for line in 0..=GRID_LINES {
            let fraction = line as f32 / (GRID_LINES + 1) as f32;
            let at = self.start
                + chrono::Duration::milliseconds(
                    ((self.end - self.start).num_milliseconds() as f64 * f64::from(fraction))
                        .round() as i64,
                );
            track = track.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(self.clock(at))),
            );
        }
        axis = axis.child(track);

        v_flex()
            .id(self.id)
            .role(Role::List)
            .test_support()
            .gap(rems(space::step::PARTS))
            .children(tracks)
            .child(axis)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn instant(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .expect("a valid instant")
            .with_timezone(&Utc)
    }

    fn timeline(start: &str, end: &str) -> DayTimeline {
        DayTimeline::new("timeline", instant(start), instant(end), chrono_tz::UTC)
    }

    /// One merged interval, as `merge_by_ticket` yields it.
    fn interval(start: &str, end: &str) -> (DateTime<Utc>, DateTime<Utc>) {
        (instant(start), instant(end))
    }

    #[test]
    fn a_bar_is_placed_by_its_instants() {
        let timeline = timeline("2026-10-20T04:00:00Z", "2026-10-21T04:00:00Z");
        assert_eq!(timeline.fraction(instant("2026-10-20T04:00:00Z")), 0.0);
        assert_eq!(timeline.fraction(instant("2026-10-20T16:00:00Z")), 0.5);
        assert_eq!(timeline.fraction(instant("2026-10-20T10:00:00Z")), 0.25);
        assert_eq!(timeline.fraction(instant("2026-10-21T04:00:00Z")), 1.0);
    }

    #[test]
    fn a_bar_outside_the_window_is_clamped_to_it() {
        let timeline = timeline("2026-10-20T04:00:00Z", "2026-10-21T04:00:00Z");
        assert_eq!(timeline.fraction(instant("2026-10-19T04:00:00Z")), 0.0);
        assert_eq!(timeline.fraction(instant("2026-10-22T04:00:00Z")), 1.0);
    }

    #[test]
    fn a_window_without_length_places_everything_at_the_start() {
        let timeline = timeline("2026-10-20T04:00:00Z", "2026-10-20T04:00:00Z");
        assert_eq!(timeline.fraction(instant("2026-10-20T04:00:00Z")), 0.0);
    }

    #[test]
    fn a_lane_takes_one_bar_per_interval_in_its_own_colour() {
        let intervals = [
            interval("2026-10-20T09:00:00Z", "2026-10-20T10:00:00Z"),
            interval("2026-10-20T14:00:00Z", "2026-10-20T15:00:00Z"),
        ];
        let color = gpui_kit::black();
        let lane = lane_of("worklog-lane", "KFF-129", color, &intervals);
        assert_eq!(lane.label.as_ref(), "KFF-129");
        assert_eq!(lane.bars.len(), 2);
        assert_eq!(lane.bars[0].ticket, "KFF-129");
        assert_eq!(lane.bars[0].start, instant("2026-10-20T09:00:00Z"));
        assert_eq!(lane.bars[1].end, instant("2026-10-20T15:00:00Z"));
        assert_eq!(lane.bars[0].color, color);
    }

    #[test]
    fn a_lane_may_hold_bars_of_several_tickets() {
        // The Everhour preview draws one lane per continuous segment: its bars
        // belong to different tickets and keep their own colours.
        let lane = TimelineLane {
            id: "segment".into(),
            label: "13:00 – 14:30".into(),
            color: gpui_kit::black(),
            bars: vec![
                TimelineBar {
                    ticket: "KFF-129".to_owned(),
                    start: instant("2026-10-20T11:00:00Z"),
                    end: instant("2026-10-20T12:00:00Z"),
                    color: gpui_kit::white(),
                },
                TimelineBar {
                    ticket: "FAH-84".to_owned(),
                    start: instant("2026-10-20T11:30:00Z"),
                    end: instant("2026-10-20T12:30:00Z"),
                    color: gpui_kit::black(),
                },
            ],
        };
        assert_eq!(lane.bars.len(), 2);
        assert_ne!(lane.bars[0].color, lane.bars[1].color);
    }

    /// An instant has to round-trip through the grid positions exactly for the
    /// quartered window the axis labels.
    #[test]
    fn the_grid_lines_fall_on_quarter_days() {
        let start = instant("2026-10-20T04:00:00Z");
        let end = start + chrono::Duration::hours(24);
        for (line, hour) in [(1, 6), (2, 12), (3, 18)] {
            let at = start + chrono::Duration::hours(hour);
            let fraction =
                (at - start).num_milliseconds() as f64 / (end - start).num_milliseconds() as f64;
            assert_eq!(fraction, f64::from(line) / f64::from(GRID_LINES as u32 + 1));
        }
    }

    /// The axis labels the window in the timeline's own time zone: a day
    /// window is a local construct (spec 11 §1), so the hours it shows are the
    /// local ones — a 04:00–04:00 Madrid window reads 04:00, 10:00, 16:00 and
    /// 22:00, not the four UTC quarters of the same instants.
    #[test]
    fn the_axis_fractions_are_quarter_days_of_the_window() {
        let tz = chrono_tz::Europe::Madrid;
        let day = chrono::NaiveDate::from_ymd_opt(2026, 10, 20).expect("a valid date");
        let (start, end) =
            autosched_core::day::window(day, autosched_core::day::DayBoundary::default(), tz)
                .expect("the boundary exists that day");
        let quarters: Vec<String> = (0..=GRID_LINES)
            .map(|line| {
                let at = start
                    + chrono::Duration::milliseconds(
                        ((end - start).num_milliseconds() as f64
                            * f64::from(line as f32 / (GRID_LINES + 1) as f32))
                        .round() as i64,
                    );
                at.with_timezone(&tz).format("%H:%M").to_string()
            })
            .collect();
        assert_eq!(quarters, ["04:00", "10:00", "16:00", "22:00"]);
    }
}
