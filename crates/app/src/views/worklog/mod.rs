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

use std::collections::HashSet;

use autosched_core::worklog::{MarkerSource, format_minutes};
use chrono::NaiveDate;
use chrono_tz::Tz;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, ThemeStyled as _,
    WindowExt as _,
    button::{Button, ButtonVariants as _, Toggle},
    collapsible::Collapsible,
    date_picker::DatePickerState,
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::ContextMenuExt as _,
    notification::Notification,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, ElementId, Entity,
    EventEmitter, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, px, rems,
};

use crate::issue_state::CloseKind;
use crate::quick_actions::{self, QuickCommand, QuickHost, QuickIssue};
use crate::services::{DataChanged, Services};
use crate::shell::panes::{self, Opening, Pane, Panes, Screen};
use crate::shell::{Page, PageHeader, space};
use crate::text::{clock, day_label, days_text, inline_then_count, muted};
use crate::views::full_text_tooltip;
use crate::views::range::{DateRange, RangeControl, RangeEvent, RangePreset};
use crate::views::timeline::{DayTimeline, lane_of, ticket_color};
use crate::views::timezone;

use model::{TicketDetail, WeekTotals, WorklogData, WorklogRequest, minutes_of};

/// The width of the week total at the trailing edge of a strip row, in rem:
/// the week's own figure, which the seven day cells of the strip share what is
/// left of the row with.
const WEEK_TOTAL_REMS: f32 = 7.;

/// The width of the intervals column of a ticket row, in rem: the row's title
/// shrinks around it, never the other way (spec 08 §Layout & balance).
const INTERVALS_REMS: f32 = 9.;

/// The width of the time column of a ticket row, in rem.
const TICKET_TIME_REMS: f32 = 4.;

/// How many intervals a day row shows before it counts the rest as `+N more`:
/// one, because a second one already pushes the count out of the column on a
/// day of many short intervals (spec 08 §Layout & balance).
const INLINE_INTERVALS: usize = 1;

/// Element id of the page root (spec 14).
pub const WORKLOG_VIEW_ID: &str = "worklog-view";

/// Key context of the page: the quick actions it shares with the other pages
/// (`docs/spec/08-ui.md` §Quick actions) are bound to it.
pub const KEY_CONTEXT: &str = "Worklog";

/// Bind the page's shortcuts: the quick actions every page shares
/// (`docs/spec/08-ui.md` §Quick actions).
pub fn bind_keys(cx: &mut App) {
    quick_actions::bind_keys(cx, KEY_CONTEXT);
}

/// Element id of the range picker (spec 14 §Header).
pub const RANGE_ID: &str = "worklog-range";

/// Element id of the machine filter.
pub const MACHINE_ID: &str = "worklog-machine";

/// Element id of the ticket search.
pub const SEARCH_ID: &str = "worklog-search";

/// Element id of the **Locate in buckets** button of a ticket's detail
/// (spec 08 §Work log page, item 7 of the user feedback).
pub const LOCATE_IN_BUCKETS_ID: &str = "worklog-locate-in-buckets";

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

/// Element id of the **Copy Markdown report** control (spec 14).
pub const COPY_MARKDOWN_ID: &str = "worklog-copy-markdown";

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

/// Element id of the control that opens the day's ignored signals (closed by
/// default: they are the page's explanation, not its content).
pub fn ignored_toggle_id(date: NaiveDate) -> ElementId {
    (ElementId::from("worklog-ignored-toggle"), date.to_string()).into()
}

/// Element id of one ignored signal.
fn ignored_line_id(date: NaiveDate, index: usize) -> ElementId {
    (
        ElementId::from("worklog-ignored-signal"),
        format!("{date}/{index}"),
    )
        .into()
}

/// Element id of the strip row of one ISO week (spec 14 §Header).
pub fn week_id(week: (i32, u32)) -> ElementId {
    (
        ElementId::from("worklog-week"),
        format!("{}-{}", week.0, week.1),
    )
        .into()
}

/// Element id of the cell of one day in the week strip.
pub fn week_day_id(date: NaiveDate) -> ElementId {
    (ElementId::from("worklog-week-day"), date.to_string()).into()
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

/// What the page knows about its data.
enum Load {
    /// The first load is still running: nothing may claim there is nothing.
    Loading,
    /// The days, the weeks and the verdicts.
    Ready(Box<WorklogData>),
    /// Loading failed; the "Try again" control runs it again.
    Failed(anyhow::Error),
}

/// What the page asks the shell for (spec 08: "Locate in buckets" reaches the
/// Work log too).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorklogEvent {
    /// Show the ticket in the Work buckets tree.
    ShowInBuckets {
        /// The ticket's identifier, e.g. `KFF-129`.
        identifier: String,
    },
}

impl EventEmitter<WorklogEvent> for WorklogView {}

/// The Work log page.
pub struct WorklogView {
    services: Services,
    focus_handle: FocusHandle,
    days_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
    state: Load,
    /// The range the loaded data covers, and what the load was asked for.
    request: WorklogRequest,
    /// The machine the page is filtered on.
    machine: Option<String>,
    /// What the user typed in the ticket search.
    search: String,
    /// The ticket whose detail is shown.
    selected: Option<(NaiveDate, String)>,
    /// The days whose ignored signals the user opened. Closed by default: the
    /// list explains the work, it is not the work (spec 14 §Day list).
    ignored_open: HashSet<NaiveDate>,
    /// Whether the selected ticket's ignored signals are open: the same rule as
    /// the days', on the ones its own detail lists.
    detail_ignored_open: bool,
    /// Which load is the current one: a load started before a filter changed
    /// must not put its answer on screen.
    load: u64,
    /// The day list and the detail pane, with the widths the user gave them
    /// (spec 08 §Layout & balance).
    panes: Panes,
    /// The date picker the hard-deadline dialog edits (spec 08 §Quick actions).
    due_date: Entity<DatePickerState>,
    /// The range control of the header (spec 14 §Header): the one the Work log
    /// and the Everhour preview share.
    range_control: Entity<RangeControl>,
    search_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl WorklogView {
    /// Build the page and start loading it.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The range the first frames claim to show, before the load lands and
        // `reload` resolves the preset again against the clock.
        let tz = timezone(&services.settings());
        let range_control = cx.new(|cx| {
            RangeControl::new(RANGE_ID, &RangePreset::ALL, services.now(), tz, window, cx)
        });
        let range = range_control.read(cx).range();
        let request = WorklogRequest {
            from: range.from,
            to: range.to,
            machine: None,
            search: String::new(),
        };
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search a ticket…")
                .clean_on_escape()
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &range_control,
                window,
                |this: &mut Self, _, event: &RangeEvent, _, cx| {
                    let RangeEvent::Changed = event;
                    this.set_range(cx);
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
            request,
            machine: None,
            search: String::new(),
            selected: None,
            ignored_open: HashSet::new(),
            detail_ignored_open: false,
            load: 0,
            panes,
            due_date: quick_actions::due_date_picker(window, cx),
            range_control,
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

    /// Look at another range and load it (spec 14 §Header).
    ///
    /// A ticket of a range that is no longer on screen is not selected.
    fn set_range(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.reload(cx);
    }

    /// The days the page covers.
    ///
    /// A preset is resolved against the clock of the moment — a page left open
    /// overnight shows the week it is on — while a range the user picked in the
    /// calendar is exactly the days they picked
    /// ([`RangeControl::preset`]).
    fn range(&self, cx: &App) -> DateRange {
        let control = self.range_control.read(cx);
        match control.preset() {
            Some(preset) => preset.dates(self.services.now(), self.tz()),
            None => control.range(),
        }
    }

    /// The loaded data, once it is there.
    fn data(&self) -> Option<&WorklogData> {
        match &self.state {
            Load::Ready(data) => Some(data),
            _ => None,
        }
    }

    /// Every ticket the page lists, in the order it lists them: the newest day
    /// first, most time first inside a day. The screenshot driver picks from it
    /// and the UI tests pick one to open; the page itself does not read it.
    pub fn tickets(&self) -> Vec<(NaiveDate, String)> {
        self.data()
            .into_iter()
            .flat_map(|data| {
                data.days.iter().flat_map(|day| {
                    day.tickets
                        .iter()
                        .map(move |ticket| (day.date, ticket.ticket.clone()))
                })
            })
            .collect()
    }

    /// The first ticket the page lists.
    pub fn first_ticket(&self) -> Option<(NaiveDate, String)> {
        self.tickets().into_iter().next()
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
        let range = self.range(cx);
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
        let now = self.services.now();
        let receiver = self.services.spawn(async move {
            WorklogData::load(&database, &settings, &home, &request, now).await
        });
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
                if !matches!(
                    change,
                    DataChanged::Work | DataChanged::Snoozes | DataChanged::Settings
                ) {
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

    /// Open or close the ignored signals of a day (spec 14 §Day list).
    fn toggle_ignored(&mut self, date: NaiveDate, cx: &mut Context<Self>) {
        if !self.ignored_open.insert(date) {
            self.ignored_open.remove(&date);
        }
        cx.notify();
    }

    /// Put the page's Markdown report on the clipboard (spec 14 §Copy Markdown
    /// report) and confirm it.
    fn copy_markdown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(data) = self.data() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(data.markdown()));
        window.push_notification(Notification::success("Copied the Markdown report"), cx);
    }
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
                // The page's own band carries the page's padding; the pane
                // group below it is mounted flush, the way every other page
                // mounts it — the panes are fitted to the window minus the
                // sidebar, and a padded wrapper would leave them wider than the
                // room they are given (the last pane's trailing edge would be
                // cut off at the window's minimum size, spec 08 §Layout &
                // balance).
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(rems(space::PAGE_PAD))
                        .pt(rems(space::PAGE_PAD))
                        .child(self.render_weeks(data, cx)),
                )
                .child(self.render_panes(data, window, cx))
                .into_any_element(),
        };

        div()
            .id(WORKLOG_VIEW_ID)
            .role(Role::Main)
            .test_support()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            // The quick actions of spec 08 on the ticket the detail pane shows:
            // the same commands as the other pages' panels and context menus.
            .on_action(
                cx.listener(|this, _: &quick_actions::ToggleHardDeadline, window, cx| {
                    quick_actions::run(this, QuickCommand::HardDeadline { due: None }, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::ToggleWorking, window, cx| {
                    quick_actions::run(this, QuickCommand::Working, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::ToggleSnooze, window, cx| {
                    quick_actions::run(this, QuickCommand::Snooze, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::MarkDone, window, cx| {
                    quick_actions::run(this, QuickCommand::Close(CloseKind::Done), window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::MarkCanceled, window, cx| {
                    quick_actions::run(this, QuickCommand::Close(CloseKind::Canceled), window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::CopyIdentifier, window, cx| {
                    quick_actions::run(this, QuickCommand::CopyIdentifier, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::CopyStartPrompt, window, cx| {
                    quick_actions::run(this, QuickCommand::CopyStartPrompt, window, cx);
                }),
            )
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_header(cx))
            .child(self.render_filters(cx))
            .child(body)
    }
}

impl QuickHost for WorklogView {
    fn services(&self) -> &Services {
        &self.services
    }

    fn quick_issue(&self) -> Option<QuickIssue> {
        let (_, ticket) = self.selected.as_ref()?;
        let data = match &self.state {
            Load::Ready(data) => data,
            _ => return None,
        };
        data.quick_issue(ticket).cloned()
    }

    fn due_date_picker(&self) -> &Entity<DatePickerState> {
        &self.due_date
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
        // totals are the strip above the day list, said once. **Copy Markdown
        // report** exists only when there is work to report (spec 14, nothing
        // fake is drawn).
        let work = self
            .data()
            .is_some_and(|data| data.days.iter().any(model::WorklogDay::has_work));
        PageHeader::new(Page::Worklog)
            .action(
                div()
                    .id(RANGE_LABEL_ID)
                    .aria_label(SharedString::from(range.clone()))
                    .test_support()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(range)),
            )
            .when(work, |header| {
                header.action(
                    Button::new(COPY_MARKDOWN_ID)
                        .small()
                        .label("Copy Markdown report")
                        .icon(IconName::Copy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.copy_markdown(window, cx);
                        })),
                )
            })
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
                    .child(muted("Range", cx))
                    .child(div().w(px(150.)).child(self.range_control.clone())),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(rems(space::GROUP_GAP))
                    .child(muted("Machine", cx))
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
                    .child(muted("Ticket", cx))
                    .child(
                        div()
                            .w(px(220.))
                            .child(Input::new(&self.search_input).id(SEARCH_ID).small()),
                    ),
            )
    }

    /// The totals of the range and of each of its ISO weeks, one row per week
    /// with one cell per day (spec 14 §Header).
    ///
    /// The headline number is the **wall clock** — the time that actually
    /// passed — and it is what every level of the page totals: the range, the
    /// week, the day. The Full-attribution sum (each ticket credited its own
    /// time) is the page's second number: muted, beside the wall clock, and
    /// only while tickets ran in parallel, because that is when the two differ.
    fn render_weeks(&self, data: &WorklogData, cx: &Context<Self>) -> AnyElement {
        // Nothing to total: the day list says why, and "0m over 0 days" would
        // be a second, weaker way of saying nothing was detected.
        if data.days.is_empty() {
            return div().flex_none().into_any_element();
        }

        let total = format!(
            "{} of wall clock over {}",
            hours_text(data.wall_hours),
            days_text(data.worked_days)
        );
        let headline = h_flex()
            .items_center()
            .flex_wrap()
            .gap(rems(space::GROUP_GAP))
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
            .when_some(attributed_note(data.hours), |row, note| {
                row.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(note)),
                )
            });

        let weeks: Vec<AnyElement> = data
            .weeks
            .iter()
            .map(|week| self.render_week(week, cx))
            .collect();

        v_flex()
            .flex_none()
            .min_w_0()
            .gap(rems(space::GROUP_GAP))
            .child(headline)
            .children(weeks)
            .into_any_element()
    }

    /// One ISO week of the strip: its label, one cell per day of the range in
    /// that week and its own wall-clock total (spec 14 §Header).
    fn render_week(&self, week: &WeekTotals, cx: &Context<Self>) -> AnyElement {
        let days: Vec<AnyElement> = week
            .days
            .iter()
            .map(|day| {
                let worked = day.wall_hours > 0.0;
                let text = format!("{} {}", day.date.format("%a"), day.wall_hours_text());
                h_flex()
                    .id(week_day_id(day.date))
                    .aria_label(SharedString::from(format!(
                        "{} {}",
                        day.date.format("%a %d %b"),
                        day.wall_hours_text()
                    )))
                    .test_support()
                    // One of seven cells that share the strip: the cells give
                    // their width back with the pane, so the week's trailing
                    // total stays on it at the smallest window (spec 08 §Layout
                    // & balance). A cell too narrow for its own text ellipsizes
                    // it and keeps the whole of it in its tooltip and its
                    // accessible name (spec 14 §Layout).
                    // Weekday over hours: the cell needs the width of "2h55m"
                    // only, so a week still reads at the minimum window.
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .text_xs()
                    .when(!worked, |cell| cell.text_color(cx.theme().muted_foreground))
                    .tooltip(full_text_tooltip(text.clone()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(day.date.format("%a").to_string())),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(day.wall_hours_text())),
                    )
                    .into_any_element()
            })
            .collect();

        h_flex()
            .id(week_id(week.week))
            // The row says the week's wall clock; its name also carries the
            // days it holds and, while tickets ran in parallel, the attributed
            // sum the range and the days show (spec 14 §Header).
            .aria_label(SharedString::from(format!(
                "{} · {} · {} of wall clock{}",
                week.label(),
                days_text(week.worked_days()),
                hours_text(week.wall_hours),
                match attributed_note(week.hours) {
                    Some(note) => format!(" · {note}"),
                    None => String::new(),
                }
            )))
            .test_support()
            .w_full()
            .min_w_0()
            .items_baseline()
            .gap(rems(space::GROUP_GAP))
            .px(rems(space::BLOCK_GAP))
            .py(rems(space::LABEL_GAP))
            .rounded_md()
            .bg(cx.theme().muted)
            .child(
                div()
                    .flex_none()
                    .w(rems(3.))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(week.label())),
            )
            .children(days)
            .child(div().flex_1().min_w_0())
            // The week's wall clock, its attributed sum under it: stacked, so
            // the day cells keep the row's width at the minimum window.
            .child(
                v_flex()
                    .flex_none()
                    .w(rems(WEEK_TOTAL_REMS))
                    .items_end()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(hours_text(week.wall_hours))),
                    )
                    .when_some(attributed_note(week.hours), |column, note| {
                        column.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(note)),
                        )
                    }),
            )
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
                .min_w_0()
                .p(rems(space::BLOCK_GAP))
                .child(self.render_empty(cx))
                .into_any_element()
        } else {
            // The pane's own scroll area, clipped to the pane: a day row whose
            // content refuses to shrink must never paint over its neighbour
            // (spec 08 §Layout & balance).
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .relative()
                .overflow_hidden()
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

        self.panes.group(
            PANES_ID,
            vec![
                self.panes.panel(0, window).child(list),
                self.panes
                    .panel(1, window)
                    .child(self.render_detail(data, cx)),
            ],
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

    /// One day of the list: its wall clock, the timeline of the day, its
    /// tickets and — closed — the signals the rules ignored (spec 14 §Day
    /// list).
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

        // The day's headline is its wall clock — the time that actually
        // passed — and the Full-attribution sum is the muted note beside it,
        // shown only while the two differ (spec 14 §Day list).
        let mut header = h_flex()
            .w_full()
            .min_w_0()
            .items_baseline()
            .gap(rems(space::GROUP_GAP))
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_medium()
                    .child(SharedString::from(day_label(day.date))),
            )
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_medium()
                    .child(SharedString::from(hours_text(day.wall_hours))),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(window_label(day, data.tz))),
            )
            .child(div().flex_1().min_w_0());
        header = match attributed_note(day.hours) {
            Some(note) => header.child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(note)),
            ),
            None => header,
        };

        let mut body = v_flex()
            .id(day_id(day.date))
            .role(Role::ListItem)
            .aria_label(SharedString::from(format!(
                "{} · {} of wall clock{}",
                day_label(day.date),
                hours_text(day.wall_hours),
                match attributed_note(day.hours) {
                    Some(note) => format!(" · {note}"),
                    None => String::new(),
                }
            )))
            .test_support()
            .w_full()
            .min_w_0()
            .gap(rems(space::GROUP_GAP))
            .child(header)
            .when(!lanes.is_empty(), |body| {
                body.child(
                    DayTimeline::new(timeline_id(day.date), day.start, day.end, data.tz)
                        .lanes(lanes),
                )
            })
            // The columns of the ticket rows, said once: what the identifier
            // and title are, the intervals the work was done in, and the time
            // attributed to the ticket (spec 14 §Day list).
            .when(!tickets.is_empty(), |body| {
                body.child(self.render_ticket_columns(cx))
            })
            .children(tickets);

        if !day.ignored.is_empty() {
            body = body.child(self.render_ignored(day, data.tz, cx));
        }

        div()
            .flex_none()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .p(rems(space::BLOCK_GAP))
            .border_1()
            .border_color(cx.theme().border)
            .rounded_lg()
            .child(body)
            .into_any_element()
    }

    /// The header of a day's ticket rows: the labels of the three columns the
    /// rows keep on the same spines (Design Guides §Alignment details).
    fn render_ticket_columns(&self, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(rems(space::GROUP_GAP))
            .px(rems(space::GROUP_GAP))
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().flex_none().size_2())
            .child(div().flex_1().min_w_0().child(SharedString::from("Ticket")))
            .child(
                div()
                    .flex_none()
                    .w(rems(INTERVALS_REMS))
                    .child(SharedString::from("Intervals")),
            )
            .child(
                div()
                    .flex_none()
                    .w(rems(TICKET_TIME_REMS))
                    .text_right()
                    .child(SharedString::from("Attributed")),
            )
            .into_any_element()
    }

    /// The signals of the day the rules ignored, closed by default: they
    /// explain the work, they are not it (spec 14 §Day list). One line each,
    /// the whole excerpt on hover.
    fn render_ignored(&self, day: &model::WorklogDay, tz: Tz, cx: &Context<Self>) -> AnyElement {
        let date = day.date;
        let open = self.ignored_open.contains(&date);

        v_flex()
            .id(ignored_id(date))
            .test_support()
            .w_full()
            .min_w_0()
            .gap(rems(space::LABEL_GAP))
            .child(
                ignored_toggle(ignored_toggle_id(date), day.ignored.len(), open).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_ignored(date, cx);
                    }),
                ),
            )
            .child(ignored_list(
                open,
                &day.ignored,
                tz,
                move |index| ignored_line_id(date, index),
                cx,
            ))
            .into_any_element()
    }

    /// One ticket of a day: its identifier and title, the intervals it was
    /// worked in and the time attributed to it (spec 14 §Day list).
    ///
    /// The three columns are fixed at their trailing edge: the title shrinks
    /// with the pane, the numbers never move and never overlap it.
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
            "{} · {} attributed · {}",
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
            .w_full()
            .min_w_0()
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
                    .id((
                        ElementId::from("worklog-ticket-title"),
                        format!("{}/{}", day.date, ticket.ticket),
                    ))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .tooltip(full_text_tooltip(ticket.label()))
                    .child(SharedString::from(ticket.label())),
            )
            .child(
                div()
                    .id((
                        ElementId::from("worklog-intervals"),
                        format!("{}/{}", day.date, ticket.ticket),
                    ))
                    .flex_none()
                    .w(rems(INTERVALS_REMS))
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .tooltip(full_text_tooltip(human_ranges(&ticket.intervals, tz)))
                    .child(SharedString::from(intervals)),
            )
            .child(
                div()
                    .flex_none()
                    .w(rems(TICKET_TIME_REMS))
                    .text_right()
                    .text_sm()
                    .child(SharedString::from(hours_text(ticket.hours))),
            )
            .into_any_element()
    }

    /// The detail pane of the selected ticket (spec 14 §Ticket detail): one
    /// heading, then one section per question — the range's intervals, the
    /// sessions they came from, the markers that started the work and the
    /// signals that did not.
    ///
    /// Every line is one line: a report's excerpt is as long as the excerpt,
    /// and the pane is a pane. What does not fit is ellipsized, with the whole
    /// text one hover away.
    fn render_detail(&self, data: &WorklogData, cx: &Context<Self>) -> AnyElement {
        let detail = self
            .selected
            .clone()
            .and_then(|(date, ticket)| data.detail(date, &ticket));
        let Some(detail) = detail else {
            return detail_pane(
                &self.detail_scroll,
                div()
                    .p(rems(space::PANE_PAD))
                    .child(muted(
                        "Select a ticket of a day to see where its time came from.",
                        cx,
                    ))
                    .into_any_element(),
            );
        };

        let tz = data.tz;
        let quick = data.quick_issue(&detail.ticket).cloned();
        let menu_issue = quick.clone();

        // The header names the object; every section below it carries one
        // answer, with its title closer to its own content than to the block
        // above (Design Guides §Spatial grammar).
        let mut body = v_flex()
            .id(DETAIL_ID)
            .test_support()
            .w_full()
            .min_w_0()
            // The whole pane carries the quick actions of the ticket
            // (spec 08 §Quick actions): a right click anywhere in the detail
            // offers the same commands as its buttons.
            .context_menu(move |menu, _, _| match &menu_issue {
                Some(issue) => quick_actions::menu(menu, issue),
                None => menu,
            })
            .gap(rems(space::SECTION_GAP))
            .p(rems(space::PANE_PAD))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(rems(space::LABEL_GAP))
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(detail.ticket.clone())),
                    )
                    .when_some(detail.title.clone(), |this, title| {
                        this.child(
                            div()
                                .id("worklog-detail-title")
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .tooltip(full_text_tooltip(title.clone()))
                                .child(SharedString::from(title)),
                        )
                    })
                    .when_some(
                        quick.as_ref().and_then(|quick| quick.snoozed_until),
                        |this, until| {
                            this.child(crate::quick_actions::snoozed_tag(
                                (ElementId::from("worklog-snoozed"), detail.ticket.clone()),
                                &detail.ticket,
                                until,
                                tz,
                            ))
                        },
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(summary_line(&detail))),
                    )
                    .child(
                        h_flex().child(
                            Button::new(LOCATE_IN_BUCKETS_ID)
                                .ghost()
                                .xsmall()
                                .label("Locate in buckets")
                                .on_click(cx.listener({
                                    let identifier = detail.ticket.clone();
                                    move |_, _: &ClickEvent, _, cx| {
                                        cx.emit(WorklogEvent::ShowInBuckets {
                                            identifier: identifier.clone(),
                                        });
                                    }
                                })),
                        ),
                    ),
            )
            // The quick actions of spec 08 on the ticket the detail describes,
            // with the same buttons as the other pages; a ticket the cache does
            // not resolve to one issue draws none (nothing fake).
            .when_some(quick, |this, quick| {
                this.child(quick_actions::action_row(
                    &quick,
                    &quick_actions::hard_deadline_label(&self.services),
                    cx.weak_entity(),
                ))
            })
            // The one line the work reports are read for (spec 05 §6), as the
            // ranges a person reads rather than the raw `[YYYY-mm-dd HH:MM, …]`
            // the report file carries.
            .child(
                section("Worked on from", cx).child(
                    div()
                        .id("worklog-report-line")
                        .test_support()
                        .aria_label(SharedString::from(report_line(&detail, tz)))
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .tooltip(full_text_tooltip(report_line(&detail, tz)))
                        .child(SharedString::from(human_ranges(
                            &detail.range_intervals,
                            tz,
                        ))),
                ),
            );

        // The day's intervals, each with the sessions its time came from.
        let intervals: Vec<AnyElement> = detail
            .intervals
            .iter()
            .enumerate()
            .map(|(index, interval)| {
                let head = format!(
                    "{} – {}  ({})",
                    clock(interval.start, tz),
                    clock(interval.end, tz),
                    hours_text(model::hours_of(interval.end - interval.start)),
                );
                let sessions: Vec<AnyElement> = if interval.sessions.is_empty() {
                    vec![muted("no session is stored for this interval", cx).into_any_element()]
                } else {
                    interval
                        .sessions
                        .iter()
                        .enumerate()
                        .map(|(piece, session)| {
                            // The times come before the directory: the pane
                            // cuts the tail, and two pieces of one session are
                            // told apart by them, not by where it ran.
                            let text = match &session.directory {
                                Some(directory) => format!(
                                    "{} · {} – {} · {directory}",
                                    session.label(),
                                    clock(session.start, tz),
                                    clock(session.end, tz),
                                ),
                                None => format!(
                                    "{} · {} – {}",
                                    session.label(),
                                    clock(session.start, tz),
                                    clock(session.end, tz),
                                ),
                            };
                            div()
                                .id((
                                    ElementId::from("worklog-session"),
                                    format!("{}/{index}/{piece}", detail.ticket),
                                ))
                                .role(Role::ListItem)
                                .test_support()
                                .aria_label(SharedString::from(text.clone()))
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .tooltip(full_text_tooltip(text.clone()))
                                .child(SharedString::from(text))
                                .into_any_element()
                        })
                        .collect()
                };

                // The sessions belong to the interval above them: they are
                // indented by the block step, and each interval starts its own
                // group (Design Guides §Spatial grammar).
                v_flex()
                    .w_full()
                    .min_w_0()
                    .pl(rems(space::BLOCK_GAP))
                    .gap(rems(space::step::PARTS))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .child(SharedString::from(head)),
                    )
                    .children(sessions)
                    .into_any_element()
            })
            .collect();

        body = body
            .child(section(day_label(detail.date).as_str(), cx).children(intervals))
            .child(
                section("Markers", cx).children(if detail.markers.is_empty() {
                    vec![muted("No marker of this day started this ticket.", cx).into_any_element()]
                } else {
                    detail
                        .markers
                        .iter()
                        .enumerate()
                        .map(|(index, marker)| {
                            let text = format!(
                                "{} · {}{}{}",
                                clock(marker.ts, tz),
                                source_label(marker.source),
                                confidence_note(marker.confidence),
                                marker
                                    .evidence
                                    .as_deref()
                                    .map(|evidence| format!(" · {evidence}"))
                                    .unwrap_or_default(),
                            );
                            detail_line(
                                (
                                    ElementId::from("worklog-marker"),
                                    format!("{}/{index}", detail.ticket),
                                ),
                                &text,
                                cx,
                            )
                        })
                        .collect()
                }),
            )
            // The signals of this ticket the rules ignored: the same closed
            // list the days show, on the same rule — they explain the work,
            // they are not it (spec 14 §Day list).
            .child(if detail.ignored.is_empty() {
                section("Ignored signals", cx)
                    .child(muted("No signal was ignored for this ticket.", cx))
                    .into_any_element()
            } else {
                let open = self.detail_ignored_open;
                let ticket = detail.ticket.clone();
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(rems(space::LABEL_GAP))
                    .child(
                        ignored_toggle(
                            (
                                ElementId::from("worklog-detail-ignored-toggle"),
                                ticket.clone(),
                            ),
                            detail.ignored.len(),
                            open,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.detail_ignored_open = !this.detail_ignored_open;
                                cx.notify();
                            },
                        )),
                    )
                    .child(ignored_list(
                        open,
                        &detail.ignored,
                        tz,
                        move |index| {
                            (
                                ElementId::from("worklog-detail-ignored"),
                                format!("{ticket}/{index}"),
                            )
                                .into()
                        },
                        cx,
                    ))
                    .into_any_element()
            });

        detail_pane(&self.detail_scroll, body.into_any_element())
    }
}

/// The control that opens a list of ignored signals (spec 14: they explain the
/// work, they are not it). It counts what it hides and its chevron says which
/// way it goes; the page that owns the list gives it its click.
fn ignored_toggle(id: impl Into<ElementId>, count: usize, open: bool) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(Icon::new(match open {
            true => IconName::ChevronDown,
            false => IconName::ChevronRight,
        }))
        .label(format!("Ignored signals ({count})"))
        .tooltip(match open {
            true => "Hide the signals the rules ignored",
            false => "Show the signals the rules ignored, and why",
        })
}

/// A list of ignored signals, closed unless the page says otherwise: one line
/// each — `14:08 · KIT-0 · user_intent 0.40 — the ticket is not cached · …` —
/// ellipsized at its pane, with the whole text on hover (spec 14 §Day list).
fn ignored_list(
    open: bool,
    signals: &[model::IgnoredSignal],
    tz: Tz,
    id_of: impl Fn(usize) -> ElementId + 'static,
    cx: &App,
) -> AnyElement {
    let lines: Vec<AnyElement> = signals
        .iter()
        .enumerate()
        .map(|(index, signal)| {
            let text = ignored_text(signal, tz);
            div()
                .id(id_of(index))
                .test_support()
                .aria_label(SharedString::from(text.clone()))
                .w_full()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .tooltip(full_text_tooltip(text.clone()))
                .child(SharedString::from(text))
                .into_any_element()
        })
        .collect();

    Collapsible::new()
        .open(open)
        .content(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(rems(space::LABEL_GAP))
                .children(lines),
        )
        .into_any_element()
}

/// The detail pane's scroll area: the pane's full height, clipped, so nothing
/// it holds is ever painted outside it (spec 08 §Layout & balance).
fn detail_pane(scroll: &ScrollHandle, content: AnyElement) -> AnyElement {
    div()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .relative()
        .overflow_hidden()
        .child(
            div()
                .id("worklog-detail-scroll")
                .size_full()
                .track_scroll(scroll)
                .overflow_y_scroll()
                .child(content),
        )
        .into_any_element()
}

/// One line of the detail pane: a session, a marker, an ignored signal. The
/// whole text is on hover, because the line is as long as the report made it
/// and the pane is not.
fn detail_line(id: impl Into<ElementId>, text: &str, cx: &App) -> AnyElement {
    div()
        .id(id)
        .test_support()
        .aria_label(SharedString::from(text.replace('\n', " ")))
        .w_full()
        .min_w_0()
        .truncate()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .tooltip(full_text_tooltip(text.to_owned()))
        .child(SharedString::from(text.to_owned()))
        .into_any_element()
}

/// The report line of spec 05 §6 for the selected ticket's range: the ranges
/// as a person reads them, and the total the report file carries.
fn report_line(detail: &TicketDetail, tz: Tz) -> String {
    let total: i64 = detail
        .range_intervals
        .iter()
        .map(|(start, end)| (*end - *start).num_seconds().max(0))
        .sum();
    format!(
        "{}: worked on from {}  ({})",
        detail.ticket,
        human_ranges(&detail.range_intervals, tz),
        format_minutes(total / 60)
    )
}

/// What the detail pane's header says: the time the ticket is credited in the
/// day, and over the whole range — both attributed to this ticket alone, which
/// is why they say so (spec 14 §Ticket detail).
fn summary_line(detail: &TicketDetail) -> String {
    format!(
        "{} attributed on {} · {} in the range",
        hours_text(detail.day_hours),
        day_label(detail.date),
        hours_text(detail.range_hours),
    )
}

/// One interval as a person reads it: `14:10–14:14`.
///
/// A range that crosses midnight keeps both days: `23:40 – 28 Oct 00:30`, since
/// an hour that started yesterday cannot be read off a clock alone.
fn range_text((start, end): model::Interval, tz: Tz) -> String {
    let (start, end) = (start.with_timezone(&tz), end.with_timezone(&tz));
    match start.date_naive() == end.date_naive() {
        true => format!("{}–{}", start.format("%H:%M"), end.format("%H:%M")),
        false => format!("{} – {}", start.format("%H:%M"), end.format("%d %b %H:%M")),
    }
}

/// `14:10–14:14, 14:21–14:28`: the intervals of a ticket, as the detail pane and
/// the report line read them.
fn human_ranges(intervals: &[model::Interval], tz: Tz) -> String {
    intervals
        .iter()
        .copied()
        .map(|range| range_text(range, tz))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The day's window as its header shows it: `04:00 → 04:00`.
fn window_label(day: &model::WorklogDay, tz: Tz) -> String {
    format!("{} → {}", clock(day.start, tz), clock(day.end, tz))
}

/// `1h45m`, `45m`, `0m`: the time the report lines use (spec 05 §6).
fn hours_text(hours: f64) -> String {
    autosched_core::worklog::format_minutes(minutes_of(hours))
}

/// The Full-attribution sum: the page's second number, muted, beside every
/// wall clock (range, week, day) so both can be read at once (spec 14
/// §Header).
///
/// Full attribution credits every ticket its own time, so the sum is larger
/// than the clock as soon as two tickets ran at once: `4h0m` of work in a
/// `3h0m` day is two shares of the same hours, not four hours at the desk.
/// A span with no work has nothing to attribute and carries no note.
fn attributed_note(hours: f64) -> Option<String> {
    (minutes_of(hours) > 0).then(|| format!("{} attributed", hours_text(hours)))
}

/// `14:10–14:19, +2 more`: the intervals of a ticket of a day, as its row shows
/// them. Past [`INLINE_INTERVALS`] the row counts the rest — the column is a
/// column, not a place for the list to grow (spec 08 §Layout & balance). The
/// whole list is on hover.
fn intervals_text(ticket: &model::WorklogTicket, tz: Tz) -> String {
    inline_then_count(
        ticket
            .intervals
            .iter()
            .copied()
            .map(|range| range_text(range, tz))
            .collect(),
        INLINE_INTERVALS,
    )
}

/// One ignored signal, as the day row and the detail pane read it.
fn ignored_text(signal: &model::IgnoredSignal, tz: Tz) -> String {
    format!(
        "{} · {} · {}{} — {}{}",
        clock(signal.ts, tz),
        signal.ticket,
        source_label(signal.source),
        confidence_note(signal.confidence),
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

/// The detector's confidence, as the lines that explain a marker show it: only
/// when the report carries one — a marker the detector left unscored was not
/// scored `0.00`, and the reason beside it already says it is below the
/// threshold (spec 05 §6).
fn confidence_note(confidence: Option<f64>) -> String {
    confidence.map_or_else(String::new, |confidence| format!(" {confidence:.2}"))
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
