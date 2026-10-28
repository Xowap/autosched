//! The Export to Everhour preview window
//! (`docs/spec/11-everhour-export.md` §3b, `docs/spec/13-multi-account.md`).
//!
//! A separate window (root id `everhour-preview`), opened from the main
//! window's title bar while an Everhour account is configured. It shows *what
//! will be posted, and what will not*, before anything is:
//!
//! * a range (the shared [`RangeControl`], presets: last week, this month, last
//!   month, or any range picked in the calendar) — changing it replans in the
//!   background, never blocking the UI;
//! * the totals of the range (wall-clock hours, one row per ISO week, the
//!   average per worked day, how many days will be exported and how many are
//!   skipped);
//! * the day-by-day list: each day's status per account (`Will export`,
//!   `Already in Everhour`, `Nothing in Everhour`, `Today — not exported`) and
//!   its entries, with the tickets nothing posts listed dimmed and the accounts
//!   that could take them tickable (`docs/spec/13-multi-account.md`);
//! * selecting a day shows its timeline — the continuous segments of
//!   [`autosched_core::export`] as bars over the day window, one colour per
//!   ticket (the component the Work log draws, spec 14);
//! * **Export N days to Everhour** posts the "will export" days through the
//!   job runner (spec 12 §1, §5: a manual run, recorded in Activity), and the
//!   plan reloads when it finishes — those days then read `Already in
//!   Everhour`, because a posted date is no longer empty.

mod model;

use std::collections::{BTreeMap, HashSet};

use anyhow::Result;
use autosched_everhour::{Choices, DayStatus, DropReason, Dropped, ExportPlan, PlanDay};
use chrono::NaiveDate;
use chrono_tz::Tz;
use gpui_kit::base::{Disableable as _, TestSupportExt as _};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, StyledExt as _, ThemeStyled as _, TitleBar,
    button::Button,
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
    h_flex,
    resizable::h_resizable,
    spinner::Spinner,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, ElementId, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, WindowBounds,
    WindowOptions, div, point, px, rems, size,
};

use crate::jobs::{JobId, Outcome};
use crate::services::{DataChanged, Services};
use crate::shell::panes::{self, Opening, Pane, Panes, Screen};
use crate::shell::space;
use crate::text::{clock, day_label, days_text, muted};
use crate::views::range::{RangeControl, RangeEvent, RangePreset};
use crate::views::timeline::{DayTimeline, TimelineBar, TimelineLane, ticket_color};
use crate::views::timezone;

use model::{ExportData, ExportRequest};

/// Element id of the window's root (spec 11 §3b).
pub const EXPORT_WINDOW_ID: &str = "everhour-preview";

/// Window title, also used for the task-bar entry.
pub const TITLE: &str = "Autosched — Export to Everhour";

/// Default size of the window (spec 11 §3b: ~1000×700).
const DEFAULT_SIZE: (f32, f32) = (1000., 700.);

/// Smallest size the plan still reads at.
const MIN_SIZE: (f32, f32) = (760., 520.);

/// The width of the minutes column of a day's entry rows, in rem: the list's
/// numbers never move and never overlap the titles (spec 08 §Layout & balance).
const EXPORT_MINUTES_REMS: f32 = 4.;

/// Element id of the range picker (spec 11 §3b).
pub const RANGE_ID: &str = "export-range";

/// Element id of the summary strip.
pub const SUMMARY_ID: &str = "export-summary";

/// Element id of the day list.
pub const DAYS_ID: &str = "export-days";

/// Element id of the day detail (the selected day's timeline).
pub const DETAIL_ID: &str = "export-day-detail";

/// Element id of the button that posts the plan (spec 11 §3b).
pub const APPLY_ID: &str = "export-apply";

/// Element id of the spinner a replan shows.
pub const LOADING_ID: &str = "export-loading";

/// Element id of the state that says nothing can be exported.
pub const EMPTY_ID: &str = "export-empty";

/// Element id of the indicator a replan of another range shows
/// (spec 11 §3b: the plan is computed "in the background with a spinner,
/// never blocking the UI").
pub const PLANNING_ID: &str = "export-planning";

/// Element id of the line that reads what the last export did
/// (spec 11 §3 step 4: "shows what was posted").
pub const RESULT_ID: &str = "export-result";

/// Element id of the row of one day (spec 11 §3b:
/// `("export-day", date)`).
pub fn day_id(date: NaiveDate) -> ElementId {
    (ElementId::from("export-day"), date.to_string()).into()
}

/// Element id of the timeline of one day.
pub fn timeline_id(date: NaiveDate) -> ElementId {
    (ElementId::from("export-timeline"), date.to_string()).into()
}

/// Element id of the lane of one segment of a day.
pub fn lane_id(date: NaiveDate, index: usize) -> ElementId {
    (ElementId::from("export-lane"), format!("{date}/{index}")).into()
}

/// Element id of one row of the selected day's legend: a ticket and the minutes
/// the day's allocation gives it (spec 11 §3b).
pub fn legend_id(date: NaiveDate, ticket: &str) -> ElementId {
    (ElementId::from("export-legend"), format!("{date}/{ticket}")).into()
}

/// Element id of the toggle that exports a ticket of one day to one account
/// (`docs/spec/13-multi-account.md`): a ticket a plan holds on several days has
/// one toggle per day, so the day is part of the id.
pub fn account_toggle_id(date: NaiveDate, ticket: &str, account_id: i32) -> ElementId {
    (
        ElementId::from("export-account"),
        format!("{date}/{ticket}/{account_id}"),
    )
        .into()
}

/// Element id of the line that folds the tickets of a day nothing posts
/// (spec 11 §3b): one per reason, with the whole list on hover.
pub fn dropped_id(date: NaiveDate, reason: DropReason) -> ElementId {
    (
        ElementId::from("export-dropped"),
        format!("{date}/{}", reason_text(reason)),
    )
        .into()
}

/// The two panes of the window (spec 08 §Layout & balance): the day list is the
/// window's content, the selected day's timeline opens at a comfortable reading
/// width beside it.
pub fn export_panes() -> Vec<Pane> {
    vec![
        Pane::new("days", Opening::Rest).min(22.).max(60.),
        Pane::new("day", 30.).min(20.).max(34.).keep(),
    ]
}

/// The window options of the preview (spec 11 §3b: ~1000×700).
pub fn options() -> WindowOptions {
    options_at(DEFAULT_SIZE)
}

/// The window options at `width` × `height` logical pixels (the screenshot
/// driver renders the window at the sizes it has to survive).
pub fn options_at((width, height): (f32, f32)) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(width), px(height)),
        })),
        window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
        app_id: Some("autosched".to_owned()),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some(TITLE.into()),
            ..TitleBar::title_bar_options()
        }),
        ..TitleBar::window_options()
    }
}

/// The presets the export's range control offers (spec 11 §3b: "last week, this
/// month, last month, custom"): the three named ranges, and any other range
/// picked in the calendar.
pub const PRESETS: [RangePreset; 3] = [
    RangePreset::LastWeek,
    RangePreset::ThisMonth,
    RangePreset::LastMonth,
];

/// What the window knows about its plan.
enum Load {
    /// A replan is running: nothing may claim there is nothing to export.
    Loading,
    /// The plan, and the allocations behind it.
    Ready(Box<ExportData>),
    /// Planning failed; **Try again** runs it again.
    Failed(anyhow::Error),
}

/// The Export to Everhour preview window.
pub struct ExportWindow {
    services: Services,
    focus_handle: FocusHandle,
    days_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
    state: Load,
    range_control: Entity<RangeControl>,
    /// The day whose timeline is shown.
    selected: Option<NaiveDate>,
    /// The accounts the user ticked for a ticket several accounts hold
    /// (`docs/spec/13-multi-account.md`).
    choices: Choices,
    /// Which plan is the current one: a plan started before the range changed
    /// must not put its answer on screen.
    load: u64,
    /// Whether a plan is in flight. The previous one stays on screen while it
    /// is (the window never blocks and never blanks), and the header says the
    /// new one is on its way.
    pending: bool,
    /// What the last export run did, once it finished (spec 11 §3 step 4).
    last_run: Option<String>,
    /// The window's two panes, with the widths the user gave them.
    panes: Panes,
    _subscriptions: Vec<Subscription>,
}

impl ExportWindow {
    /// Build the window and start planning its first range.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tz = timezone(&services.settings());
        let range_control =
            cx.new(|cx| RangeControl::new(RANGE_ID, &PRESETS, services.now(), tz, window, cx));
        let subscriptions = vec![cx.subscribe_in(
            &range_control,
            window,
            |this: &mut Self, _, event: &RangeEvent, _, cx| {
                let RangeEvent::Changed = event;
                this.reload(cx);
            },
        )];

        let panes = Panes::new(&services, Screen::Export, export_panes(), cx);
        let mut window_view = Self {
            services,
            focus_handle: cx.focus_handle(),
            days_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            state: Load::Loading,
            range_control,
            selected: None,
            choices: Choices::new(),
            load: 0,
            pending: false,
            last_run: None,
            panes,
            _subscriptions: subscriptions,
        };
        window_view.reload(cx);
        window_view.watch(cx);
        panes::load(
            &window_view.services,
            Screen::Export,
            window.window_handle(),
            cx,
            |view: &mut Self| &mut view.panes,
        );
        window_view
    }

    /// The loaded plan, once it is there.
    fn data(&self) -> Option<&ExportData> {
        match &self.state {
            Load::Ready(data) => Some(data),
            _ => None,
        }
    }

    /// The plan, once it is there.
    pub fn export_plan(&self) -> Option<&ExportPlan> {
        self.data().map(|data| &data.plan)
    }

    /// Whether a replan is running (the screenshot driver waits for it).
    pub fn is_loaded(&self) -> bool {
        matches!(self.state, Load::Ready(_))
    }

    /// The day the window shows the timeline of, once one is selected.
    pub fn selected_day(&self) -> Option<NaiveDate> {
        self.selected
    }

    /// The first day that will be exported: the screenshot driver selects it to
    /// show a filled timeline; the window itself does not read it.
    pub fn first_exported_day(&self) -> Option<NaiveDate> {
        self.data()?
            .plan
            .days
            .iter()
            .find(|day| day.will_export())
            .map(|day| day.date)
    }

    /// Select the day whose timeline is shown (spec 11 §3b).
    fn select(&mut self, date: NaiveDate, cx: &mut Context<Self>) {
        self.selected = Some(date);
        cx.notify();
    }

    /// The days the window covers.
    ///
    /// A preset is resolved against the clock of the moment, a range picked in
    /// the calendar is the days the user picked (`RangeControl::preset`).
    fn range(&self, cx: &App) -> crate::views::range::DateRange {
        let control = self.range_control.read(cx);
        match control.preset() {
            Some(preset) => preset.dates(self.services.now(), self.tz()),
            None => control.range(),
        }
    }

    /// The time zone the window shows its times in (spec 12 §2: the settings').
    fn tz(&self) -> Tz {
        timezone(&self.services.settings())
    }

    /// Load the plan of the range (spec 11 §3).
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.load = self.load.wrapping_add(1);
        self.pending = true;
        let load = self.load;
        let range = self.range(cx);
        let request = ExportRequest {
            from: range.from,
            to: range.to,
            choices: self.choices.clone(),
        };
        let database = self.services.database().clone();
        let settings = self.services.settings();
        let clients = self.services.clients();
        let secrets = self.services.secrets().clone();
        let now = self.services.now();
        let receiver = self.services.spawn(async move {
            ExportData::load(&database, &settings, &clients, &secrets, now, &request).await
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

    /// Store the result of a plan, when it is still the current one.
    fn apply(&mut self, load: u64, result: Result<ExportData>, cx: &mut Context<Self>) {
        if load != self.load {
            return;
        }
        self.pending = false;
        self.state = match result {
            Ok(data) => {
                // A day the new plan does not hold is not selected.
                if let Some(date) = self.selected
                    && !data.plan.days.iter().any(|day| day.date == date)
                {
                    self.selected = None;
                }
                Load::Ready(Box::new(data))
            }
            Err(error) => Load::Failed(error),
        };
        cx.notify();
    }

    /// Follow what changes the plan: a finished export (the days it posted are
    /// no longer empty), the Everhour accounts, and the settings that move the
    /// day boundary or the time zone.
    fn watch(&self, cx: &mut Context<Self>) {
        let mut runs = self.services.jobs().subscribe();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = runs.recv().await {
                if event.job() != JobId::EverhourExport {
                    continue;
                }
                let summary = match event.outcome() {
                    Outcome::Ok { summary } => summary.clone(),
                    Outcome::Failed { message, .. } => format!("The export failed: {message}"),
                };
                if this
                    .update(cx, |view, cx| {
                        view.last_run = Some(summary);
                        view.reload(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let mut changes = self.services.subscribe();
        cx.spawn(async move |this, cx| {
            while let Ok(change) = changes.recv().await {
                if !matches!(change, DataChanged::Settings | DataChanged::Issues) {
                    continue;
                }
                if this.update(cx, |view, cx| view.reload(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Post the "will export" days through the job runner (spec 11 §3 step 4,
    /// spec 12 §1: a manual run, recorded in Activity).
    fn apply_plan(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.export_plan().cloned() else {
            return;
        };
        self.services.jobs().export(plan);
        cx.notify();
    }

    /// Whether the export run is in flight (the button shows it).
    fn running(&self) -> bool {
        self.services
            .jobs()
            .status()
            .borrow()
            .get(JobId::EverhourExport)
            .is_some_and(|row| row.state().is_running())
    }

    /// Tick or untick an account for a ticket that several accounts hold
    /// (`docs/spec/13-multi-account.md`), and plan again with the choice.
    fn toggle_account(&mut self, ticket: &str, account_id: i32, cx: &mut Context<Self>) {
        let ticked = self.choices.entry(ticket.to_owned()).or_default();
        if !ticked.insert(account_id) {
            ticked.remove(&account_id);
        }
        self.reload(cx);
    }
}

impl Render for ExportWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.panes.refit(window, cx);

        let body = match &self.state {
            Load::Loading => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    v_flex()
                        .id(LOADING_ID)
                        .test_support()
                        .items_center()
                        .gap(rems(space::GROUP_GAP))
                        .child(Spinner::new().color(cx.theme().muted_foreground))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(
                                    "Asking Everhour what the range already holds…",
                                )),
                        ),
                )
                .into_any_element(),
            Load::Failed(error) => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(rems(space::GROUP_GAP))
                .p(rems(space::PAGE_PAD))
                .child(div().text_sm().child(SharedString::from(format!(
                    "The export could not be planned: {error}"
                ))))
                .child(
                    Button::new("export-retry")
                        .small()
                        .label("Try again")
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
                .into_any_element(),
            Load::Ready(data) => self.render_plan(data, window, cx),
        };

        div()
            .id(EXPORT_WINDOW_ID)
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
            .child(body)
            .child(self.render_footer(cx))
    }
}

impl ExportWindow {
    /// The header band: what the window is, and the range it covers.
    fn render_header(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let range = self.range(cx);
        let label = format!(
            "{} – {}",
            range.from.format("%d %b %Y"),
            range.to.format("%d %b %Y")
        );

        h_flex()
            .id("export-header")
            .role(Role::Heading)
            .aria_label(SharedString::from(TITLE))
            .test_support()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(rems(space::PANE_PAD))
            .px(rems(space::PAGE_PAD))
            .py(rems(space::BLOCK_GAP))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_none()
                    .font_medium()
                    .child(SharedString::from("Export to Everhour")),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(rems(space::GROUP_GAP))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from("Range")),
                    )
                    .child(div().w(px(210.)).child(self.range_control.clone())),
            )
            .child(div().flex_1())
            .when(self.pending, |row| {
                row.child(
                    div()
                        .id(PLANNING_ID)
                        .test_support()
                        .aria_label(SharedString::from("Planning…"))
                        .child(Spinner::new().color(cx.theme().muted_foreground)),
                )
            })
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(label)),
            )
    }

    /// The plan: the summary strip, the day list and the selected day.
    fn render_plan(
        &self,
        data: &ExportData,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if data.plan.days.is_empty() {
            return self.render_empty(cx).into_any_element();
        }

        let days: Vec<AnyElement> = data
            .plan
            .days
            .iter()
            .map(|day| self.render_day(&data.plan, day, cx))
            .collect();
        let list = v_flex()
            .id(DAYS_ID)
            .role(Role::List)
            .test_support()
            .size_full()
            .track_scroll(&self.days_scroll)
            .overflow_y_scroll()
            .gap(rems(space::BLOCK_GAP))
            .children(days);

        v_flex()
            .flex_1()
            .min_h_0()
            .gap(rems(space::BLOCK_GAP))
            .p(rems(space::PAGE_PAD))
            .child(self.render_summary(&data.plan, cx))
            .child(
                // The plan's list is the window's content: it takes what the
                // header and the footer leave and is clipped to it, so a day of
                // many lines never paints over them (spec 08 §Layout &
                // balance).
                div().flex_1().min_h_0().min_w_0().overflow_hidden().child(
                    h_resizable("export-panes")
                        .with_state(self.panes.state())
                        .on_resize(self.panes.on_resize())
                        .child(
                            self.panes
                                .panel(0, window)
                                .child(div().size_full().min_w_0().overflow_hidden().child(list)),
                        )
                        .child(
                            self.panes
                                .panel(1, window)
                                .child(self.render_day_detail(data, cx)),
                        ),
                ),
            )
            .into_any_element()
    }

    /// The summary strip: the totals of the range (spec 11 §3b).
    fn render_summary(&self, plan: &ExportPlan, cx: &Context<Self>) -> AnyElement {
        let total = format_minutes(plan.total_minutes());
        let worked = plan.worked_days();
        let average = match worked {
            0 => "0m".to_owned(),
            days => format_minutes((plan.total_minutes() as f64 / days as f64).round() as u32),
        };
        let counts = format!(
            "{} to export · {} skipped",
            days_text(plan.to_export()),
            days_text(plan.skipped())
        );
        // The plan posts pro-rata shares of the time that actually passed, so
        // its totals *are* wall clock: the strip says so instead of leaving the
        // reader to guess why a day of two parallel tickets is not the size of
        // its entries (spec 11 §1, §3b).
        let label = format!(
            "{total} of wall clock over {} · {average} per worked day · {counts}",
            days_text(worked)
        );

        let weeks: Vec<AnyElement> = plan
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
                            .child(SharedString::from(format!("W{}", week.week.1))),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(format_minutes(week.minutes))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(format!(
                                "· {} worked",
                                days_text(week.days)
                            ))),
                    )
                    .into_any_element()
            })
            .collect();

        h_flex()
            .id(SUMMARY_ID)
            .aria_label(SharedString::from(label.clone()))
            .test_support()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(rems(space::BLOCK_GAP))
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_medium()
                    .child(SharedString::from(label)),
            )
            .children(weeks)
            .into_any_element()
    }

    /// One day of the list: its total, what every account does with it, and the
    /// tickets nothing posts (spec 11 §3b, spec 13).
    fn render_day(&self, plan: &ExportPlan, day: &PlanDay, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected == Some(day.date);
        let date = day.date;
        let many_accounts = plan.accounts.len() > 1;

        let accounts: Vec<AnyElement> = day
            .accounts
            .iter()
            .filter_map(|account| {
                let plan_account = plan
                    .accounts
                    .iter()
                    .find(|plan_account| plan_account.account_id == account.account_id)?;
                let group = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(rems(space::LABEL_GAP))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(rems(space::GROUP_GAP))
                            .when(many_accounts, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(SharedString::from(plan_account.account.clone())),
                                )
                            })
                            .child(status_tag(account.status)),
                    )
                    .children(account.entries.iter().map(|entry| {
                        let title = entry.title.clone().unwrap_or_else(|| entry.ticket.clone());
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(rems(space::GROUP_GAP))
                            .child(
                                div()
                                    .flex_none()
                                    .w_20()
                                    .truncate()
                                    .text_xs()
                                    .font_medium()
                                    .child(SharedString::from(entry.ticket.clone())),
                            )
                            .child(
                                div()
                                    .id((
                                        ElementId::from("export-entry-title"),
                                        format!("{date}/{}", entry.ticket),
                                    ))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .tooltip(crate::views::full_text_tooltip(title.clone()))
                                    .child(SharedString::from(title)),
                            )
                            // The minutes are the ticket's share of the day's
                            // wall clock, in the column every row keeps
                            // (spec 11 §1, §3b).
                            .child(
                                div()
                                    .flex_none()
                                    .w(rems(EXPORT_MINUTES_REMS))
                                    .text_right()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(SharedString::from(format_minutes(entry.minutes))),
                            )
                            .into_any_element()
                    }))
                    .into_any_element();
                Some(group.into_any_element())
            })
            .collect();

        // What nothing posts, one line per reason: a day of six unposted
        // tickets is one line that says what it is and counts the rest, not six
        // lines that take the window (spec 11 §3b). The whole list is on hover
        // and in the card's accessible name.
        let dropped: Vec<AnyElement> = dropped_by_reason(&day.dropped)
            .into_iter()
            .map(|(reason, rows)| {
                let mut row = h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(rems(space::GROUP_GAP))
                    .child(
                        div()
                            .id(dropped_id(date, reason))
                            .test_support()
                            // The name a screen reader hears is the whole list:
                            // the line the pane can hold is the shortened one.
                            .aria_label(SharedString::from(dropped_full(reason, &rows)))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .tooltip(crate::views::full_text_tooltip(dropped_full(reason, &rows)))
                            .child(SharedString::from(dropped_summary(reason, &rows))),
                    );
                // A ticket that several accounts hold is exported where the
                // user ticks it, and nowhere by default (spec 13).
                for dropped in &rows {
                    for (account_id, account) in &dropped.accounts {
                        let ticked = self
                            .choices
                            .get(&dropped.ticket)
                            .is_some_and(|ticked| ticked.contains(account_id));
                        let ticket = dropped.ticket.clone();
                        let account_id = *account_id;
                        row = row.child(
                            gpui_kit::component::button::Toggle::new(account_toggle_id(
                                date,
                                &dropped.ticket,
                                account_id,
                            ))
                            .xsmall()
                            .label(account.clone())
                            .checked(ticked)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.toggle_account(&ticket, account_id, cx);
                                },
                            )),
                        );
                    }
                }
                row.into_any_element()
            })
            .collect();

        // The card announces what it holds: the day's totals would hide the
        // tickets and the minutes a screen reader cannot otherwise hear
        // (spec 11 §3b: the preview exists to say what will be posted).
        let entries_text = day
            .accounts
            .iter()
            .flat_map(|account| account.entries.iter())
            .map(|entry| format!("{} {}", entry.ticket, format_minutes(entry.minutes)))
            .collect::<Vec<_>>()
            .join(", ");
        let dropped_text = day
            .dropped
            .iter()
            .map(dropped_line)
            .collect::<Vec<_>>()
            .join(", ");
        let mut accessible = format!(
            "{} · {} · {}",
            day_label(day.date),
            format_minutes(day.wall_minutes),
            status_text(day)
        );
        for part in [entries_text, dropped_text] {
            if !part.is_empty() {
                accessible.push_str(" · ");
                accessible.push_str(&part);
            }
        }
        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(rems(space::GROUP_GAP))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_baseline()
                    .gap(rems(space::BLOCK_GAP))
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(day_label(day.date))),
                    )
                    .child(div().flex_1().min_w_0())
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .child(SharedString::from(format_minutes(day.wall_minutes))),
                    ),
            )
            .children(accounts)
            .when(!dropped.is_empty(), |body| {
                body.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(rems(space::step::PARTS))
                        .children(dropped),
                )
            });

        div()
            .id(day_id(day.date))
            .role(Role::ListItem)
            .aria_label(SharedString::from(accessible))
            .test_support()
            .flex_none()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .p(rems(space::BLOCK_GAP))
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .when(selected, |card| card.bg(cx.theme().list_active))
            .hover(|card| card.bg(cx.theme().list_hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select(date, cx);
            }))
            .child(body)
            .into_any_element()
    }

    /// The selected day's timeline (spec 11 §3b): the continuous segments as
    /// horizontal bars over the day window, one colour per ticket.
    fn render_day_detail(&self, data: &ExportData, cx: &Context<Self>) -> AnyElement {
        let Some(date) = self.selected else {
            return div()
                .flex_none()
                .p(rems(space::PANE_PAD))
                .child(muted("Select a day to see when the work happened.", cx))
                .into_any_element();
        };
        let Some(day) = data.plan.days.iter().find(|day| day.date == date) else {
            return div()
                .flex_none()
                .p(rems(space::PANE_PAD))
                .child(muted("Select a day to see when the work happened.", cx))
                .into_any_element();
        };

        let tickets = data.tickets_of_day(date);
        let colors: BTreeMap<&str, gpui_kit::Hsla> = tickets
            .iter()
            .enumerate()
            .map(|(index, (ticket, _))| (ticket.as_str(), ticket_color(index, tickets.len(), cx)))
            .collect();

        let timeline = match data.timeline(date) {
            Some((start, end, segments)) => {
                let lanes: Vec<TimelineLane> = segments
                    .iter()
                    .enumerate()
                    .map(|(index, segment)| TimelineLane {
                        id: lane_id(date, index),
                        label: SharedString::from(format!(
                            "{} – {}",
                            clock(segment.start, data.tz),
                            clock(segment.end, data.tz)
                        )),
                        color: cx.theme().muted_foreground,
                        bars: segment
                            .pieces
                            .iter()
                            .map(|piece| TimelineBar {
                                ticket: piece.ticket.clone(),
                                start: piece.start,
                                end: piece.end,
                                color: *colors
                                    .get(piece.ticket.as_str())
                                    .unwrap_or(&cx.theme().muted_foreground),
                            })
                            .collect(),
                    })
                    .collect();
                DayTimeline::new(timeline_id(date), start, end, data.tz)
                    .lanes(lanes)
                    .into_any_element()
            }
            None => muted("This day has no window.", cx).into_any_element(),
        };

        let legend: Vec<AnyElement> = tickets
            .iter()
            .enumerate()
            .map(|(index, (ticket, minutes))| {
                h_flex()
                    .id(legend_id(date, ticket))
                    .aria_label(SharedString::from(format!(
                        "{ticket} {}",
                        format_minutes(*minutes)
                    )))
                    .test_support()
                    .items_center()
                    .gap(rems(space::GROUP_GAP))
                    .child(
                        div()
                            .flex_none()
                            .size_2()
                            .rounded_full_style(cx)
                            .bg(ticket_color(index, tickets.len(), cx)),
                    )
                    .child(div().text_xs().child(SharedString::from(ticket.clone())))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(format_minutes(*minutes))),
                    )
                    .into_any_element()
            })
            .collect();

        let body = v_flex()
            .id(DETAIL_ID)
            .test_support()
            .w_full()
            .min_w_0()
            .gap(rems(space::SECTION_GAP))
            .p(rems(space::PANE_PAD))
            .child(
                v_flex()
                    .gap(rems(space::LABEL_GAP))
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(day_label(date))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(format!(
                                "{} of work · {}",
                                format_minutes(day.wall_minutes),
                                status_text(day)
                            ))),
                    ),
            )
            .child(timeline)
            .when(!legend.is_empty(), |body| {
                body.child(v_flex().gap(rems(space::LABEL_GAP)).children(legend))
            });

        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("export-day-scroll")
                    .size_full()
                    .track_scroll(&self.detail_scroll)
                    .overflow_y_scroll()
                    .child(body),
            )
            .into_any_element()
    }

    /// The state of a range that has not started yet (or is inverted): nothing
    /// to export, and a reason the user can act on.
    fn render_empty(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let range = self.range(cx);
        let title = format!(
            "No day of {} – {} can be exported",
            range.from.format("%d %b"),
            range.to.format("%d %b")
        );
        let description =
            "The range has not started yet: a working day is only exported once its window \
             has ended. Pick an earlier range to export what is already done."
                .to_owned();

        v_flex()
            .id(EMPTY_ID)
            .aria_label(SharedString::from(format!("{title}. {description}")))
            .test_support()
            .flex_1()
            .items_center()
            .justify_center()
            .child(
                Empty::new().header(
                    EmptyHeader::new()
                        .media(
                            EmptyMedia::new()
                                .with_variant(EmptyMediaVariant::Icon)
                                .child(gpui_kit::component::Icon::new(
                                    gpui_kit::component::IconName::Calendar,
                                )),
                        )
                        .title(EmptyTitle::new().child(SharedString::from(title)))
                        .description(
                            EmptyDescription::new().child(SharedString::from(description)),
                        ),
                ),
            )
    }

    /// The footer: what the last export did, and the button that posts the plan
    /// (spec 11 §3b).
    fn render_footer(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let (label, can_export) = match self.data() {
            Some(data) => {
                let days = data.plan.to_export();
                (format!("Export {} to Everhour", days_text(days)), days > 0)
            }
            None => ("Export to Everhour".to_owned(), false),
        };
        let running = self.running();

        h_flex()
            .id("export-footer")
            .flex_none()
            .items_center()
            .gap(rems(space::PANE_PAD))
            .px(rems(space::PAGE_PAD))
            .py(rems(space::BLOCK_GAP))
            .border_t_1()
            .border_color(cx.theme().border)
            .when_some(self.last_run.clone(), |footer, summary| {
                footer.child(
                    div()
                        .id(RESULT_ID)
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(summary)),
                )
            })
            .child(div().flex_1())
            // No fake states: the button exists exactly when there is at least
            // one day to export (spec 11 §3b).
            .when(can_export, |footer| {
                footer.child(
                    Button::new(APPLY_ID)
                        .small()
                        .label(label.clone())
                        .loading(running)
                        .disabled(running)
                        .on_click(cx.listener(|this, _, _, cx| this.apply_plan(cx))),
                )
            })
    }
}

/// The tag of what one account does with a day (spec 11 §3b).
fn status_tag(status: DayStatus) -> Tag {
    match status {
        DayStatus::WillExport => Tag::success(),
        DayStatus::AlreadyFilled => Tag::secondary(),
        DayStatus::Today => Tag::warning(),
        DayStatus::NothingHere => Tag::secondary().outline(),
    }
    .xsmall()
    .child(SharedString::from(status_text_of(status)))
}

/// What a status says (spec 11 §3b, spec 13).
fn status_text_of(status: DayStatus) -> &'static str {
    match status {
        DayStatus::WillExport => "Will export",
        DayStatus::AlreadyFilled => "Already in Everhour",
        DayStatus::Today => "Today — not exported",
        DayStatus::NothingHere => "Nothing in Everhour",
    }
}

/// What a whole day says: what its accounts do with it, said once.
fn status_text(day: &PlanDay) -> String {
    let mut seen: HashSet<DayStatus> = HashSet::new();
    let mut parts: Vec<&'static str> = Vec::new();
    for day in &day.accounts {
        if seen.insert(day.status) {
            parts.push(status_text_of(day.status));
        }
    }
    parts.join(" · ")
}

/// One dropped ticket, as the preview writes it — in the day's card and in its
/// accessible name, so a screen reader hears the same line (spec 11 §3 step 3,
/// spec 13).
fn dropped_line(dropped: &Dropped) -> String {
    format!(
        "{}: {} {}",
        reason_text(dropped.reason),
        dropped.ticket,
        format_minutes(dropped.minutes)
    )
}

/// Why nothing posts a ticket, as the preview words it.
fn reason_text(reason: DropReason) -> &'static str {
    match reason {
        DropReason::NotInEverhour => "not in Everhour",
        DropReason::SeveralAccounts => "in several Everhour accounts",
    }
}

/// The dropped tickets of a day, grouped by reason, in the order the plan lists
/// them (spec 11 §3 step 3).
fn dropped_by_reason(dropped: &[Dropped]) -> Vec<(DropReason, Vec<&Dropped>)> {
    let mut groups: Vec<(DropReason, Vec<&Dropped>)> = Vec::new();
    for row in dropped {
        match groups.iter_mut().find(|(reason, _)| *reason == row.reason) {
            Some((_, rows)) => rows.push(row),
            None => groups.push((row.reason, vec![row])),
        }
    }
    groups
}

/// How many dropped tickets a day's line names before it counts the rest.
const DROPPED_INLINE: usize = 2;

/// One line for the tickets of a day nothing posts: `not in Everhour: KFF-272
/// 1h0m, KFF-271 21m, +4 more` — what the card says, with the whole list on
/// hover (spec 11 §3b).
fn dropped_summary(reason: DropReason, rows: &[&Dropped]) -> String {
    let shown: Vec<String> = rows
        .iter()
        .take(DROPPED_INLINE)
        .map(|dropped| format!("{} {}", dropped.ticket, format_minutes(dropped.minutes)))
        .collect();
    let mut list = shown.join(", ");
    let rest = rows.len().saturating_sub(DROPPED_INLINE);
    if rest > 0 {
        list.push_str(&format!(", +{rest} more"));
    }
    format!("{}: {list}", reason_text(reason))
}

/// The whole list the day's line shortens, one ticket a line: what the tooltip
/// shows.
fn dropped_full(reason: DropReason, rows: &[&Dropped]) -> String {
    let list: Vec<String> = rows
        .iter()
        .map(|dropped| format!("{} {}", dropped.ticket, format_minutes(dropped.minutes)))
        .collect();
    format!("{}:\n{}", reason_text(reason), list.join("\n"))
}

/// `1h45m`: the same shape the Work log and the report lines use (spec 05 §6).
fn format_minutes(minutes: u32) -> String {
    autosched_core::worklog::format_minutes(i64::from(minutes))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("a valid date")
    }

    #[test]
    fn every_status_reads_as_the_spec_words_it() {
        assert_eq!(status_text_of(DayStatus::WillExport), "Will export");
        assert_eq!(
            status_text_of(DayStatus::AlreadyFilled),
            "Already in Everhour"
        );
        assert_eq!(status_text_of(DayStatus::Today), "Today — not exported");
        assert_eq!(
            status_text_of(DayStatus::NothingHere),
            "Nothing in Everhour"
        );
    }

    /// A dropped ticket, with the minutes it carries.
    fn dropped(ticket: &str, minutes: u32) -> Dropped {
        Dropped {
            ticket: ticket.to_owned(),
            title: None,
            minutes,
            reason: DropReason::NotInEverhour,
            accounts: Vec::new(),
        }
    }

    /// A day of many unposted tickets is one line that counts them, and the
    /// whole list stays readable on hover and to a screen reader (T29,
    /// spec 11 §3b).
    #[test]
    fn the_unposted_tickets_of_a_day_fold_into_one_line() {
        let rows = [
            dropped("KFF-272", 60),
            dropped("KFF-271", 21),
            dropped("KFF-270", 15),
            dropped("KFF-269", 9),
            dropped("KFF-268", 4),
            dropped("KFF-267", 3),
        ];
        let all: Vec<&Dropped> = rows.iter().collect();
        assert_eq!(
            dropped_summary(DropReason::NotInEverhour, &all),
            "not in Everhour: KFF-272 1h0m, KFF-271 21m, +4 more"
        );
        assert_eq!(
            dropped_full(DropReason::NotInEverhour, &all),
            "not in Everhour:\nKFF-272 1h0m\nKFF-271 21m\nKFF-270 15m\nKFF-269 9m\n\
             KFF-268 4m\nKFF-267 3m"
        );

        // A short list reads whole, with no count.
        assert_eq!(
            dropped_summary(DropReason::NotInEverhour, &all[..1]),
            "not in Everhour: KFF-272 1h0m"
        );
    }

    /// The tickets of a day are grouped by why nothing posts them, in the
    /// order the plan lists them (spec 13).
    #[test]
    fn unposted_tickets_are_grouped_by_reason() {
        let rows = [
            dropped("KFF-272", 60),
            Dropped {
                reason: DropReason::SeveralAccounts,
                ..dropped("KFF-271", 21)
            },
            dropped("KFF-270", 15),
        ];
        let groups = dropped_by_reason(&rows);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, DropReason::NotInEverhour);
        assert_eq!(
            groups[0]
                .1
                .iter()
                .map(|row| row.ticket.as_str())
                .collect::<Vec<_>>(),
            ["KFF-272", "KFF-270"]
        );
        assert_eq!(groups[1].0, DropReason::SeveralAccounts);
        assert_eq!(groups[1].1[0].ticket, "KFF-271");
    }

    #[test]
    fn a_day_lists_every_status_of_its_accounts_once() {
        let day = PlanDay {
            date: date(2026, 10, 20),
            wall_minutes: 90,
            accounts: vec![
                autosched_everhour::AccountDay {
                    account_id: 1,
                    status: DayStatus::WillExport,
                    entries: Vec::new(),
                },
                autosched_everhour::AccountDay {
                    account_id: 2,
                    status: DayStatus::AlreadyFilled,
                    entries: Vec::new(),
                },
            ],
            dropped: Vec::new(),
        };
        assert_eq!(status_text(&day), "Will export · Already in Everhour");
    }
}
