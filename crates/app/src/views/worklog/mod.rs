//! The Work log page (`docs/spec/14-work-log.md`): what the work-report
//! pipeline detected, so the user can trust — or question — the time
//! attributed to tickets.
//!
//! The header carries the range, the machine filter, the ticket search and the
//! totals; the day list shows one row per day (its total, the day timeline and
//! its tickets with their intervals); selecting a ticket opens the detail pane
//! with the sessions its time came from, the markers that started the work and
//! the signals the rules ignored.
//!
//! The page is a [`Services`]-driven `Entity` like the others: it loads on the
//! runtime, reloads on [`DataChanged::Work`] (and on a settings change, which
//! moves the day boundary and the tuning), and is read-only.

mod model;

use autosched_core::worklog::{MarkerSource, format_minutes, format_report_line};
use chrono::{DateTime, Datelike as _, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, IndexPath, Sizable as _, StyledExt as _, ThemeStyled as _,
    button::{Button, Toggle},
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
    h_flex,
    input::{Input, InputEvent, InputState},
    resizable::h_resizable,
    searchable_list::SearchableVec,
    select::{Select, SelectEvent, SelectState},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
    rems,
};

use crate::services::{DataChanged, Services};
use crate::shell::panes::{self, Opening, Pane, Panes, Screen};
use crate::shell::{Page, PageHeader, space};
use crate::views::timeline::{DayTimeline, lane_of, ticket_color};
use crate::views::timezone;

use model::{DateRange, TicketDetail, WorklogData, WorklogRequest};

/// Element id of the page root (spec 14).
pub const WORKLOG_VIEW_ID: &str = "worklog-view";

/// Element id of the range picker (spec 14 §Header).
pub const RANGE_ID: &str = "worklog-range";

/// Element id of the machine filter.
pub const MACHINE_ID: &str = "worklog-machine";

/// Element id of the ticket search.
pub const SEARCH_ID: &str = "worklog-search";

/// Element id of the day list.
pub const DAYS_ID: &str = "worklog-days";

/// Element id of the detail pane of the selected ticket.
pub const DETAIL_ID: &str = "worklog-detail";

/// Element id of the empty state of a range without any report.
pub const EMPTY_ID: &str = "worklog-empty";

/// Element id of the dates the range covers, in the header.
pub const RANGE_LABEL_ID: &str = "worklog-range-dates";

/// Element id of the hours of the whole range, above the day list.
pub const TOTAL_ID: &str = "worklog-total";

/// Element id of the row of one day (spec 14: `("worklog-day", date)`).
pub fn day_id(date: NaiveDate) -> ElementId {
    (ElementId::from("worklog-day"), date.to_string()).into()
}

/// Element id of the line of one ticket of a day.
pub fn ticket_id(date: NaiveDate, ticket: &str) -> ElementId {
    (
        ElementId::from("worklog-ticket"),
        format!("{date}/{ticket}"),
    )
        .into()
}

/// Element id of the timeline of one day.
pub fn timeline_id(date: NaiveDate) -> ElementId {
    (ElementId::from("worklog-timeline"), date.to_string()).into()
}

/// Element id of the lane of one ticket in a day's timeline.
pub fn lane_id(date: NaiveDate, ticket: &str) -> ElementId {
    (ElementId::from("worklog-lane"), format!("{date}/{ticket}")).into()
}

/// Element id of the "Ignored signals" section of one day.
pub fn ignored_id(date: NaiveDate) -> ElementId {
    (ElementId::from("worklog-ignored"), date.to_string()).into()
}

/// Element id of one ignored signal.
fn ignored_line_id(date: NaiveDate, index: usize) -> ElementId {
    (
        ElementId::from("worklog-ignored-signal"),
        format!("{date}/{index}"),
    )
        .into()
}

/// Element id of the machine filter chip of a machine (spec 14 §Header).
fn machine_id(machine: Option<&str>) -> ElementId {
    (
        ElementId::from(MACHINE_ID),
        machine.unwrap_or("all").to_owned(),
    )
        .into()
}

/// Element id of the pane group holding the day list and the detail.
const PANES_ID: &str = "worklog-panes";

/// The two panes of the page (spec 08 §Layout & balance).
///
/// The day list is the page's primary pane: it is the content, so it takes
/// what is left of the window. The detail opens at a comfortable reading width
/// — it carries the report line, the sessions and the markers — and keeps it
/// when the window grows.
pub fn worklog_panes() -> Vec<Pane> {
    vec![
        Pane::new("days", Opening::Rest).min(22.).max(60.),
        Pane::new("detail", 30.).min(20.).max(34.).keep(),
    ]
}

/// The ranges the header offers; the first one is the default of spec 14
/// §Header ("default: this week").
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
    /// Every preset, in the order the picker offers them.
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

    /// The preset a label names.
    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.label() == label)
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

/// What the page knows about its data.
enum Load {
    /// The first load is still running: nothing may claim there is nothing.
    Loading,
    /// The days, the weeks and the verdicts.
    Ready(Box<WorklogData>),
    /// Loading failed; the "Try again" control runs it again.
    Failed(anyhow::Error),
}

/// The Work log page.
pub struct WorklogView {
    services: Services,
    focus_handle: FocusHandle,
    days_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
    state: Load,
    /// The range preset the header shows.
    preset: RangePreset,
    /// The range the loaded data covers, and what the load was asked for.
    request: WorklogRequest,
    /// The machine the page is filtered on.
    machine: Option<String>,
    /// What the user typed in the ticket search.
    search: String,
    /// The ticket whose detail is shown.
    selected: Option<(NaiveDate, String)>,
    /// Which load is the current one: a load started before a filter changed
    /// must not put its answer on screen.
    load: u64,
    /// The day list and the detail pane, with the widths the user gave them
    /// (spec 08 §Layout & balance).
    panes: Panes,
    range_select: Entity<SelectState<SearchableVec<&'static str>>>,
    search_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl WorklogView {
    /// Build the page and start loading it.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let preset = RangePreset::ThisWeek;
        // The range the first frames claim to show, before the load lands and
        // `reload` resolves the preset again against the clock.
        let range = preset.dates(services.now(), timezone(&services.settings()));
        let request = WorklogRequest {
            from: range.from,
            to: range.to,
            machine: None,
            search: String::new(),
        };
        let range_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(preset_labels()),
                Some(IndexPath::new(range_index(preset))),
                window,
                cx,
            )
        });
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search a ticket…")
                .clean_on_escape()
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &range_select,
                window,
                |this: &mut Self, _, event: &SelectEvent<SearchableVec<&'static str>>, _, cx| {
                    let SelectEvent::Confirm(Some(label)) = event else {
                        return;
                    };
                    let Some(preset) = RangePreset::from_label(label) else {
                        return;
                    };
                    this.set_range(preset, cx);
                },
            ),
            cx.subscribe_in(
                &search_input,
                window,
                |this: &mut Self, input, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.search = input.read(cx).value().to_string();
                        this.reload(cx);
                    }
                },
            ),
        ];

        let panes = Panes::new(&services, Screen::Worklog, worklog_panes(), cx);
        let mut view = Self {
            services,
            focus_handle: cx.focus_handle(),
            days_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            state: Load::Loading,
            preset,
            request,
            machine: None,
            search: String::new(),
            selected: None,
            load: 0,
            panes,
            range_select,
            search_input,
            _subscriptions: subscriptions,
        };
        view.reload(cx);
        view.watch_changes(cx);
        // The panes' widths are a preference, not data: the page draws its
        // declared layout until they arrive (spec 08 §Layout & balance).
        panes::load(
            &view.services,
            Screen::Worklog,
            window.window_handle(),
            cx,
            |view: &mut Self| &mut view.panes,
        );
        view
    }

    /// Show another range and load it (spec 14 §Header).
    fn set_range(&mut self, preset: RangePreset, cx: &mut Context<Self>) {
        self.preset = preset;
        // A ticket of a range that is no longer on screen is not selected.
        self.selected = None;
        self.reload(cx);
    }

    /// The loaded data, once it is there.
    fn data(&self) -> Option<&WorklogData> {
        match &self.state {
            Load::Ready(data) => Some(data),
            _ => None,
        }
    }

    /// The first ticket the page lists. The screenshot driver selects it to
    /// show a filled detail pane; the page itself does not read it.
    pub fn first_ticket(&self) -> Option<(NaiveDate, String)> {
        let day = self.data()?.days.first()?;
        let ticket = day.tickets.first()?;
        Some((day.date, ticket.ticket.clone()))
    }

    /// The time zone the page shows its times in (spec 12 §2: the settings').
    fn tz(&self) -> Tz {
        timezone(&self.services.settings())
    }

    /// Load the page again, keeping what is on screen until the answer
    /// arrives.
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.load = self.load.wrapping_add(1);
        let load = self.load;
        let range = self.preset.dates(self.services.now(), self.tz());
        self.request = WorklogRequest {
            from: range.from,
            to: range.to,
            machine: self.machine.clone(),
            search: self.search.clone(),
        };
        let request = self.request.clone();
        let database = self.services.database().clone();
        let settings = self.services.settings();
        let home = self.services.home().to_path_buf();
        let receiver = self
            .services
            .spawn(async move { WorklogData::load(&database, &settings, &home, &request).await });
        cx.spawn(async move |this, cx| {
            let result = match receiver.await {
                Ok(result) => result,
                Err(_) => Err(anyhow::anyhow!("the database task was cancelled")),
            };
            let _ = this.update(cx, |view, cx| view.apply(load, result, cx));
        })
        .detach();
    }

    /// Store the result of a load, when it is still the current one.
    fn apply(&mut self, load: u64, result: anyhow::Result<WorklogData>, cx: &mut Context<Self>) {
        if load != self.load {
            return;
        }
        self.state = match result {
            Ok(data) => {
                // A selection the new range does not hold is not kept: the
                // page never claims to show a ticket it does not list.
                if let Some((date, ticket)) = self.selected.clone()
                    && data.detail(date, &ticket).is_none()
                {
                    self.selected = None;
                }
                Load::Ready(Box::new(data))
            }
            Err(error) => Load::Failed(error),
        };
        cx.notify();
    }

    /// Reload on what changes the page: the work reports (spec 14) and the
    /// settings, which carry the day boundary, the tuning and the time zone.
    fn watch_changes(&self, cx: &mut Context<Self>) {
        let mut changes = self.services.subscribe();
        cx.spawn(async move |this, cx| {
            while let Ok(change) = changes.recv().await {
                if !matches!(change, DataChanged::Work | DataChanged::Settings) {
                    continue;
                }
                if this.update(cx, |view, cx| view.reload(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Filter the page on a machine (or on every machine).
    fn set_machine(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        self.machine = machine;
        self.selected = None;
        self.reload(cx);
    }

    /// Show the detail of a ticket of a day (spec 14 §Ticket detail).
    fn select(&mut self, date: NaiveDate, ticket: &str, cx: &mut Context<Self>) {
        self.selected = Some((date, ticket.to_owned()));
        cx.notify();
    }
}

/// The labels of the range picker, in `RangePreset::ALL` order.
fn preset_labels() -> Vec<&'static str> {
    RangePreset::ALL
        .into_iter()
        .map(RangePreset::label)
        .collect()
}

/// The index of `preset` in the picker.
fn range_index(preset: RangePreset) -> usize {
    RangePreset::ALL
        .iter()
        .position(|candidate| *candidate == preset)
        .expect("every preset is offered")
}

impl Render for WorklogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A window that shrank below what the panes hold gives them back the
        // room (spec 08 §Layout & balance).
        self.panes.refit(window, cx);

        let body = match &self.state {
            Load::Loading => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(Spinner::new().color(cx.theme().muted_foreground))
                .into_any_element(),
            Load::Failed(error) => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(rems(space::GROUP_GAP))
                .child(div().text_sm().child(SharedString::from(format!(
                    "The work log could not be read: {error}"
                ))))
                .child(
                    Button::new("worklog-retry")
                        .small()
                        .label("Try again")
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
                .into_any_element(),
            Load::Ready(data) => v_flex()
                .flex_1()
                .min_h_0()
                .gap(rems(space::BLOCK_GAP))
                .p(rems(space::PAGE_PAD))
                .child(self.render_weeks(data, cx))
                .child(self.render_panes(data, window, cx))
                .into_any_element(),
        };

        div()
            .id(WORKLOG_VIEW_ID)
            .role(Role::Main)
            .test_support()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_header(cx))
            .child(self.render_filters(cx))
            .child(body)
    }
}

impl WorklogView {
    /// The header band: the title and the range the page covers (spec 14
    /// §Header).
    fn render_header(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let range = format!(
            "{} – {}",
            self.request.from.format("%d %b %Y"),
            self.request.to.format("%d %b %Y")
        );
        // The title names the page, the action band the range it covers: the
        // totals are the strip above the day list, said once.
        PageHeader::new(Page::Worklog).action(
            div()
                .id(RANGE_LABEL_ID)
                .aria_label(SharedString::from(range.clone()))
                .test_support()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(SharedString::from(range)),
        )
    }

    /// The filter band: the range, the machine and the ticket search.
    fn render_filters(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let view = cx.entity();
        let machines: Vec<AnyElement> =
            std::iter::once(machine_chip(None, self.machine.is_none(), {
                let view = view.clone();
                move |_, _, cx| {
                    let view = view.clone();
                    view.update(cx, |view, cx| view.set_machine(None, cx));
                }
            }))
            .chain(
                self.data()
                    .map(|data| data.machines.clone())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|machine| {
                        let active = self.machine.as_deref() == Some(machine.as_str());
                        let selected = machine.clone();
                        let view = view.clone();
                        machine_chip(Some(machine.as_str()), active, move |_, _, cx| {
                            let machine = selected.clone();
                            view.update(cx, |view, cx| view.set_machine(Some(machine), cx));
                        })
                    }),
            )
            .collect();

        h_flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(rems(space::PANE_PAD))
            .px(rems(space::PAGE_PAD))
            .py(rems(space::BLOCK_GAP))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .items_center()
                    .gap(rems(space::GROUP_GAP))
                    .child(field_label("Range", cx))
                    .child(
                        div()
                            .w(px(150.))
                            .child(Select::new(&self.range_select).id(RANGE_ID).small()),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(rems(space::GROUP_GAP))
                    .child(field_label("Machine", cx))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap(rems(space::LABEL_GAP))
                            .children(machines),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(rems(space::GROUP_GAP))
                    .child(field_label("Ticket", cx))
                    .child(
                        div()
                            .w(px(220.))
                            .child(Input::new(&self.search_input).id(SEARCH_ID).small()),
                    ),
            )
    }

    /// The totals of the range, per ISO week (spec 14 §Header).
    fn render_weeks(&self, data: &WorklogData, cx: &Context<Self>) -> AnyElement {
        let weeks: Vec<AnyElement> = data
            .weeks
            .iter()
            .map(|week| {
                div()
                    .flex_none()
                    .flex()
                    .items_baseline()
                    .gap(rems(space::GROUP_GAP))
                    .px(rems(space::BLOCK_GAP))
                    .py(rems(space::GROUP_GAP))
                    .rounded_md()
                    .bg(cx.theme().muted)
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(week.label())),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(time_text(week.hours, week.wall_hours))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(days_text(week.days))),
                    )
                    .into_any_element()
            })
            .collect();

        // Nothing to total: the day list says why, and "0m over 0 days" would
        // be a second, weaker way of saying nothing was detected.
        if data.days.is_empty() {
            return div().flex_none().into_any_element();
        }

        let total = format!(
            "{} over {}",
            time_text(data.hours, data.wall_hours),
            days_text(data.worked_days)
        );
        h_flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(rems(space::BLOCK_GAP))
            .child(
                div()
                    .id(TOTAL_ID)
                    .aria_label(SharedString::from(total.clone()))
                    .test_support()
                    .flex_none()
                    .text_sm()
                    .font_medium()
                    .child(SharedString::from(total)),
            )
            .children(weeks)
            .into_any_element()
    }

    /// The day list and the detail pane of the selected ticket.
    fn render_panes(
        &self,
        data: &WorklogData,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let days: Vec<AnyElement> = data
            .days
            .iter()
            .map(|day| self.render_day(data, day, cx))
            .collect();
        let list: AnyElement = if days.is_empty() {
            v_flex()
                .flex_1()
                .min_h_0()
                .p(rems(space::BLOCK_GAP))
                .child(self.render_empty(cx))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .child(
                    v_flex()
                        .id(DAYS_ID)
                        .role(Role::List)
                        .test_support()
                        .size_full()
                        .track_scroll(&self.days_scroll)
                        .overflow_y_scroll()
                        .gap(rems(space::BLOCK_GAP))
                        .children(days),
                )
                .into_any_element()
        };

        h_resizable(PANES_ID)
            .with_state(self.panes.state())
            .on_resize(self.panes.on_resize())
            .child(self.panes.panel(0, window).child(list))
            .child(
                self.panes
                    .panel(1, window)
                    .child(self.render_detail(data, cx)),
            )
    }

    /// The empty state: no day of the range carries work, either because no
    /// report covers it or because the filters keep nothing (spec 14 §Header).
    fn render_empty(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let range = format!(
            "{} – {}",
            self.request.from.format("%d %b"),
            self.request.to.format("%d %b")
        );
        let filtered = self.machine.is_some() || !self.search.trim().is_empty();
        let view = cx.entity();

        // Whose emptiness it is decides what the state says: a range no report
        // covers points at the reports directory, a filtered range at the
        // filters (Design Guides §Interface language: name the state the user
        // is in).
        let (title, description) = match filtered {
            true => (
                "No ticket of this range matches the filters".to_owned(),
                "Clear the search or widen the machine filter to see the work reports \
                 of the range."
                    .to_owned(),
            ),
            false => (
                format!("No work report covers {range}"),
                "Work reports are read from the reports directory of each machine \
                 (Settings › Work reports)."
                    .to_owned(),
            ),
        };

        v_flex()
            .id(EMPTY_ID)
            .aria_label(SharedString::from(format!("{title}. {description}")))
            .test_support()
            .items_center()
            .gap(rems(space::BLOCK_GAP))
            .child(
                Empty::new().header(
                    EmptyHeader::new()
                        .media(
                            EmptyMedia::new()
                                .with_variant(EmptyMediaVariant::Icon)
                                .child(Icon::new(IconName::Calendar)),
                        )
                        .title(EmptyTitle::new().child(SharedString::from(title.clone())))
                        .description(
                            EmptyDescription::new().child(SharedString::from(description)),
                        ),
                ),
            )
            .when(filtered, |empty| {
                empty.child(
                    Button::new("worklog-clear-filters")
                        .small()
                        .label("Clear the filters")
                        .on_click(move |_, _, cx| {
                            let view = view.clone();
                            view.update(cx, |view, cx| {
                                view.search.clear();
                                view.machine = None;
                                view.reload(cx);
                            });
                        }),
                )
            })
    }

    /// One day of the list: its total, the timeline of the day and its
    /// tickets (spec 14 §Day list).
    fn render_day(
        &self,
        data: &WorklogData,
        day: &model::WorklogDay,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lanes: Vec<_> = day
            .tickets
            .iter()
            .enumerate()
            .map(|(index, ticket)| {
                lane_of(
                    lane_id(day.date, &ticket.ticket),
                    &ticket.ticket,
                    ticket_color(index, day.tickets.len(), cx),
                    &ticket.intervals,
                )
            })
            .collect();

        let tickets: Vec<AnyElement> = day
            .tickets
            .iter()
            .enumerate()
            .map(|(index, ticket)| {
                self.render_ticket_row(data.tz, day, ticket, index, day.tickets.len(), cx)
            })
            .collect();

        let mut body = v_flex()
            .id(day_id(day.date))
            .role(Role::ListItem)
            .aria_label(SharedString::from(format!(
                "{} · {}",
                day_label(day.date),
                time_text(day.hours, day.wall_hours)
            )))
            .test_support()
            .gap(rems(space::GROUP_GAP))
            .child(
                h_flex()
                    .items_baseline()
                    .gap(rems(space::BLOCK_GAP))
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(day_label(day.date))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(window_label(day, data.tz))),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_sm()
                            .child(SharedString::from(time_text(day.hours, day.wall_hours))),
                    ),
            )
            .when(!lanes.is_empty(), |body| {
                body.child(
                    DayTimeline::new(timeline_id(day.date), day.start, day.end, data.tz)
                        .lanes(lanes),
                )
            })
            .children(tickets);

        if !day.ignored.is_empty() {
            let signals: Vec<AnyElement> = day
                .ignored
                .iter()
                .enumerate()
                .map(|(index, signal)| {
                    div()
                        .id(ignored_line_id(day.date, index))
                        .test_support()
                        .aria_label(SharedString::from(ignored_text(signal, data.tz)))
                        .min_w_0()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(ignored_text(signal, data.tz)))
                        .into_any_element()
                })
                .collect();
            body = body.child(
                v_flex()
                    .id(ignored_id(day.date))
                    .test_support()
                    .gap(rems(space::LABEL_GAP))
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .child(SharedString::from(format!(
                                "Ignored signals ({})",
                                day.ignored.len()
                            ))),
                    )
                    .children(signals),
            );
        }

        div()
            .flex_none()
            .p(rems(space::BLOCK_GAP))
            .border_1()
            .border_color(cx.theme().border)
            .rounded_lg()
            .child(body)
            .into_any_element()
    }

    /// One ticket of a day: its identifier, title, time and intervals.
    fn render_ticket_row(
        &self,
        tz: Tz,
        day: &model::WorklogDay,
        ticket: &model::WorklogTicket,
        index: usize,
        count: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let selected = self
            .selected
            .as_ref()
            .is_some_and(|(date, selected)| *date == day.date && selected == &ticket.ticket);
        let intervals = intervals_text(ticket, tz);
        let label = format!(
            "{} · {} · {}",
            ticket.label(),
            hours_text(ticket.hours),
            intervals
        );
        let date = day.date;
        let identifier = ticket.ticket.clone();
        let color = ticket_color(index, count, cx);

        h_flex()
            .id(ticket_id(day.date, &ticket.ticket))
            .role(Role::Button)
            .aria_label(SharedString::from(label))
            .test_support()
            .items_center()
            .gap(rems(space::GROUP_GAP))
            .px(rems(space::GROUP_GAP))
            .py(rems(space::LABEL_GAP))
            .rounded_md()
            .cursor_pointer()
            .when(selected, |row| row.bg(cx.theme().list_active))
            .hover(|row| row.bg(cx.theme().list_hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select(date, &identifier, cx);
            }))
            .child(div().flex_none().size_2().rounded_full_style(cx).bg(color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(SharedString::from(ticket.label())),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(intervals)),
            )
            .child(
                div()
                    .flex_none()
                    .w_12()
                    .text_right()
                    .text_sm()
                    .child(SharedString::from(hours_text(ticket.hours))),
            )
            .into_any_element()
    }

    /// The detail pane of the selected ticket (spec 14 §Ticket detail).
    fn render_detail(&self, data: &WorklogData, cx: &Context<Self>) -> AnyElement {
        let Some((date, ticket)) = self.selected.clone() else {
            return div()
                .flex_none()
                .p(rems(space::PANE_PAD))
                .child(note(
                    "Select a ticket of a day to see where its time came from.",
                    cx,
                ))
                .into_any_element();
        };
        let Some(detail) = data.detail(date, &ticket) else {
            return div()
                .flex_none()
                .p(rems(space::PANE_PAD))
                .child(note(
                    "Select a ticket of a day to see where its time came from.",
                    cx,
                ))
                .into_any_element();
        };

        let tz = data.tz;

        // The header names the object; every section below it carries one
        // answer, with its title closer to its own content than to the block
        // above (Design Guides §Spatial grammar).
        let body = v_flex()
            .id(DETAIL_ID)
            .test_support()
            .gap(rems(space::SECTION_GAP))
            .p(rems(space::PANE_PAD))
            .child(
                v_flex()
                    .gap(rems(space::LABEL_GAP))
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(detail.ticket.clone())),
                    )
                    .when_some(detail.title.clone(), |this, title| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(title)),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(format!(
                                "{} on {} · {} in the range",
                                hours_text(detail.day_hours),
                                day_label(detail.date),
                                hours_text(detail.range_hours),
                            ))),
                    ),
            )
            // The report line of spec 05 §6 for the whole range: the one line
            // the work reports are read for.
            .child(
                section("Worked on from", cx).child(
                    div()
                        .id("worklog-report-line")
                        .test_support()
                        .aria_label(SharedString::from(report_line(&detail, tz)))
                        .min_w_0()
                        .text_xs()
                        .child(SharedString::from(report_line(&detail, tz))),
                ),
            )
            .child(
                section(day_label(detail.date).as_str(), cx).children(
                    detail
                        .intervals
                        .iter()
                        .enumerate()
                        .map(|(index, interval)| {
                            v_flex()
                                .gap(rems(space::step::PARTS))
                                .child(div().text_xs().child(SharedString::from(format!(
                                    "{} – {}  ({})",
                                    clock(interval.start, tz),
                                    clock(interval.end, tz),
                                    hours_text(model::hours_of(interval.end - interval.start)),
                                ))))
                                .children(interval.sessions.iter().enumerate().map(
                                    |(piece, session)| {
                                        div()
                                            .id((
                                                ElementId::from("worklog-session"),
                                                format!("{}/{index}/{piece}", detail.ticket),
                                            ))
                                            .test_support()
                                            .aria_label(SharedString::from(session.label()))
                                            .pl(rems(space::BLOCK_GAP))
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(SharedString::from(format!(
                                                "{} · {} – {}",
                                                session.label(),
                                                clock(session.start, tz),
                                                clock(session.end, tz),
                                            )))
                                    },
                                ))
                                .children(if interval.sessions.is_empty() {
                                    vec![
                                        note("no session is stored for this interval", cx)
                                            .into_any_element(),
                                    ]
                                } else {
                                    Vec::new()
                                })
                                .into_any_element()
                        }),
                ),
            )
            .child(
                section("Markers", cx).children(if detail.markers.is_empty() {
                    vec![note("No marker of this day started this ticket.", cx).into_any_element()]
                } else {
                    detail
                        .markers
                        .iter()
                        .map(|marker| {
                            div()
                                .text_xs()
                                .child(SharedString::from(format!(
                                    "{} · {} · {:.2}{}",
                                    clock(marker.ts, tz),
                                    source_label(marker.source),
                                    marker.confidence.unwrap_or_default(),
                                    marker
                                        .evidence
                                        .as_deref()
                                        .map(|evidence| format!(" · {evidence}"))
                                        .unwrap_or_default(),
                                )))
                                .into_any_element()
                        })
                        .collect()
                }),
            )
            .child(
                section("Ignored signals", cx).children(if detail.ignored.is_empty() {
                    vec![note("No signal of this ticket was ignored.", cx).into_any_element()]
                } else {
                    detail
                        .ignored
                        .iter()
                        .map(|signal| {
                            div()
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(ignored_text(signal, tz)))
                                .into_any_element()
                        })
                        .collect()
                }),
            );

        v_flex()
            .flex_1()
            .min_h_0()
            .relative()
            .child(
                div()
                    .id("worklog-detail-scroll")
                    .size_full()
                    .track_scroll(&self.detail_scroll)
                    .overflow_y_scroll()
                    .child(body),
            )
            .into_any_element()
    }
}

/// The report line of spec 05 §6 for the selected ticket over the range.
fn report_line(detail: &TicketDetail, tz: Tz) -> String {
    format_report_line(&detail.ticket, &detail.range_intervals, tz)
}

/// `09:12` in `tz`.
fn clock(at: DateTime<Utc>, tz: Tz) -> String {
    at.with_timezone(&tz).format("%H:%M").to_string()
}

/// `Tue 27 Oct`.
fn day_label(date: NaiveDate) -> String {
    date.format("%a %d %b").to_string()
}

/// The day's window as its header shows it: `04:00 → 04:00`.
fn window_label(day: &model::WorklogDay, tz: Tz) -> String {
    format!("{} → {}", clock(day.start, tz), clock(day.end, tz))
}

/// `1 day`, `3 days`: how many days carry work.
fn days_text(days: usize) -> String {
    match days {
        1 => "1 day".to_owned(),
        days => format!("{days} days"),
    }
}

/// `1h45m`, `45m`, `0m`: the time the report lines use (spec 05 §6).
fn hours_text(hours: f64) -> String {
    format_minutes(minutes_of(hours))
}

/// The time of a day or of a range: the attributed total, and the wall clock
/// beside it when tickets were worked on in parallel (spec 11 §1).
///
/// Full attribution credits every ticket its own time, so the day's total is
/// larger than the clock as soon as two tickets ran at once. Showing the two
/// together is what keeps the total readable: `4h0m` of work in a `3h0m` day is
/// two shares of the same hours, not four hours at the desk.
fn time_text(hours: f64, wall_hours: f64) -> String {
    let (attributed, wall) = (minutes_of(hours), minutes_of(wall_hours));
    match wall < attributed {
        true => format!(
            "{} (wall {})",
            format_minutes(attributed),
            format_minutes(wall)
        ),
        false => format_minutes(attributed),
    }
}

/// `hours` as a whole number of minutes, never negative.
fn minutes_of(hours: f64) -> i64 {
    (hours * 60.0).round().max(0.0) as i64
}

/// `[09:12–11:40], [14:03–15:10]`: the intervals of a ticket of a day.
fn intervals_text(ticket: &model::WorklogTicket, tz: Tz) -> String {
    ticket
        .intervals
        .iter()
        .map(|(start, end)| format!("[{}–{}]", clock(*start, tz), clock(*end, tz)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One ignored signal, as the day row and the detail pane read it.
fn ignored_text(signal: &model::IgnoredSignal, tz: Tz) -> String {
    format!(
        "{} · {} · {} {:.2} — {}{}",
        clock(signal.ts, tz),
        signal.ticket,
        source_label(signal.source),
        signal.confidence.unwrap_or_default(),
        signal.reason(),
        signal
            .evidence
            .as_deref()
            .map(|evidence| format!(" · {evidence}"))
            .unwrap_or_default(),
    )
}

/// The name of a marker source (spec 05 §1), as the page shows it: a marker
/// that carries no source at all reads as the unknown one.
fn source_label(source: Option<MarkerSource>) -> &'static str {
    source.unwrap_or(MarkerSource::Unknown).wire_name()
}

/// A section of the detail pane: its title, then its own content one step
/// below it.
fn section(title: &str, cx: &App) -> gpui_kit::Div {
    v_flex().gap(rems(space::LABEL_GAP)).child(
        div()
            .text_xs()
            .font_medium()
            .text_color(cx.theme().muted_foreground)
            .child(SharedString::from(title.to_owned())),
    )
}

/// What a section says when it has nothing to show.
fn note(text: &str, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(SharedString::from(text.to_owned()))
}

/// A small muted label in front of a filter control.
fn field_label(text: &str, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(SharedString::from(text.to_owned()))
}

/// A machine filter chip; `None` is the "All machines" chip.
fn machine_chip(
    machine: Option<&str>,
    active: bool,
    on_click: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Toggle::new(machine_id(machine))
        .label(machine.unwrap_or("All machines").to_owned())
        .xsmall()
        .checked(active)
        .on_click(on_click)
        .into_any_element()
}
