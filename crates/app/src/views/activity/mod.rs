//! The Activity & diagnostics page (`docs/spec/12-application.md` §3).
//!
//! Everything the application did, and why: the job runs with their status,
//! duration and summary; the selected run's error chain, its hint and the log
//! lines it emitted; the whole log with a level filter and a search; and the
//! four health cards.
//!
//! The page is a [`Services`]-driven `Entity` like the other pages: it loads
//! on the runtime, reloads on every `DataChanged` (it reports on all of them),
//! and takes its clock and its settings from the services it was given. The
//! shell opens it filtered on a job (a click on the status panel) or on one
//! run (the **Details** action of a failure notification).

mod model;

use autosched_db::repo::jobs::RunFilter;
use autosched_db::repo::logs::{Level, LogFilter};
use autosched_db::row::JobRunRow;
use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use gpui_kit::base::StyledExt as _;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, Toggle},
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, rems,
};

use crate::services::Services;
use crate::shell::{self, DotColor, Page, PageHeader, space};
use crate::text::file_size;
use crate::views::timezone;

use model::{ActivityData, Health, LOG_LIMIT, RUN_LIMIT};

/// Element id of the page root (spec 12 §3).
pub const ACTIVITY_VIEW_ID: &str = "activity-view";

/// Element id of the "Job runs" list.
pub const RUNS_ID: &str = "activity-runs";

/// Element id of the detail pane of the selected run.
pub const DETAIL_ID: &str = "activity-detail";

/// Element id of the log list.
pub const LOG_ID: &str = "activity-log";

/// Element id of the log search field.
pub const SEARCH_ID: &str = "activity-search";

/// Element id of the error chain of the selected run.
pub const CHAIN_ID: &str = "activity-run-chain";

/// Element id of the row of a run.
pub fn run_id(id: i32) -> ElementId {
    (ElementId::from("activity-run"), id.to_string()).into()
}

/// Element id of the status word of the row of a run (spec 12 §3).
pub fn run_status_id(id: i32) -> ElementId {
    (ElementId::from("activity-run-status"), id.to_string()).into()
}

/// Element id of a log line.
pub fn log_line_id(id: i32) -> ElementId {
    (ElementId::from("activity-log-line"), id.to_string()).into()
}

/// Element id of a job filter chip.
pub fn job_chip_id(key: &str) -> ElementId {
    (ElementId::from("activity-job-filter"), key.to_owned()).into()
}

/// Element id of a status filter chip.
pub fn status_chip_id(status: &str) -> ElementId {
    (ElementId::from("activity-status-filter"), status.to_owned()).into()
}

/// Element id of a level filter chip.
pub fn level_chip_id(level: Level) -> ElementId {
    (ElementId::from("activity-level-filter"), level.key()).into()
}

/// Element id of a health card.
fn health_card_id(name: &'static str) -> ElementId {
    (ElementId::from("activity-health"), name).into()
}

/// The width the run table needs at the smallest window the shell allows, in
/// rem: the dot, the five lanes of spec 12 §3 and the one gap between them, with
/// what is left going to the summary.
///
/// A lane narrower than this does not fit its own word ("Succeeded" is not a
/// colour a reader can guess), and the summary is the column that gives way: the
/// whole of it is in the detail pane of the run the user selects.
const RUNS_MIN_REMS: f32 = 24.;

/// The filters of the job-run list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RunSelection {
    /// The job key the list is filtered on.
    job: Option<String>,
    /// The status the list is filtered on.
    status: Option<String>,
}

impl RunSelection {
    /// The repository filter the list is loaded with.
    fn filter(&self) -> RunFilter {
        let mut filter = RunFilter::new().limit(RUN_LIMIT);
        if let Some(job) = &self.job {
            filter = filter.job(job.clone());
        }
        if let Some(status) = &self.status {
            filter = filter.status(status.clone());
        }
        filter
    }
}

/// What the page knows about its data.
enum Load {
    /// The first load is still running: nothing may claim there is nothing.
    Loading,
    /// The rows, the log and the health facts.
    Ready(Box<ActivityData>),
    /// Loading failed; the "Try again" control runs it again.
    Failed(anyhow::Error),
}

/// The Activity page.
pub struct ActivityView {
    services: Services,
    focus_handle: FocusHandle,
    runs_scroll: ScrollHandle,
    log_scroll: ScrollHandle,
    state: Load,
    /// The run whose details are shown.
    selected: Option<i32>,
    runs: RunSelection,
    /// The least severe level the log shows.
    min_level: Level,
    /// What the user typed in the log search.
    search: String,
    /// Which load is the current one: a load started before a filter or a
    /// selection changed must not put its answer on screen (it would clear
    /// the selection it did not know about).
    load: u64,
    search_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl ActivityView {
    /// Build the page and start loading it.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search the log…")
                .clean_on_escape()
        });
        let subscriptions = vec![cx.subscribe_in(
            &search_input,
            window,
            |this: &mut Self, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.search = input.read(cx).value().to_string();
                    this.reload(cx);
                }
            },
        )];

        let mut view = Self {
            services,
            focus_handle: cx.focus_handle().tab_stop(true),
            runs_scroll: ScrollHandle::new(),
            log_scroll: ScrollHandle::new(),
            state: Load::Loading,
            selected: None,
            runs: RunSelection::default(),
            min_level: Level::Info,
            search: String::new(),
            load: 0,
            search_input,
            _subscriptions: subscriptions,
        };
        view.reload(cx);
        view.watch_changes(cx);
        view
    }

    /// The loaded data, once it is there.
    fn data(&self) -> Option<&ActivityData> {
        match &self.state {
            Load::Ready(data) => Some(data),
            _ => None,
        }
    }

    /// Show the details of `run` of `job`: the list is filtered on the job,
    /// so the run the shell was told about is on screen with its siblings.
    pub fn show_run_of(&mut self, job: String, run: i32, cx: &mut Context<Self>) {
        self.runs = RunSelection {
            job: Some(job),
            status: None,
        };
        self.selected = Some(run);
        self.reload(cx);
    }

    /// Filter the list on `job` (a click on the status panel), without a
    /// selected run.
    pub fn filter_job(&mut self, job: Option<String>, cx: &mut Context<Self>) {
        self.runs.job = job;
        self.selected = None;
        self.reload(cx);
    }

    /// Load the page again, keeping what is on screen until the answer
    /// arrives.
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.load = self.load.wrapping_add(1);
        let load = self.load;
        let database = self.services.database().clone();
        let runs = self.runs.filter();
        let mut logs = LogFilter::new().min_level(self.min_level).limit(LOG_LIMIT);
        if !self.search.trim().is_empty() {
            logs = logs.search(self.search.clone());
        }
        let selected = self.selected;
        let path = self
            .services
            .database_path()
            .map(std::path::Path::to_path_buf);
        let receiver = self.services.spawn(async move {
            ActivityData::load(&database, &runs, &logs, selected, path.as_deref()).await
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
    fn apply(&mut self, load: u64, result: anyhow::Result<ActivityData>, cx: &mut Context<Self>) {
        if load != self.load {
            return;
        }
        self.state = match result {
            Ok(data) => {
                // A run that the filter does not hold any more is not
                // selected: the page never claims to show one it does not.
                if let Some(selected) = self.selected
                    && data.run(selected).is_none()
                {
                    self.selected = None;
                }
                Load::Ready(Box::new(data))
            }
            Err(error) => Load::Failed(error),
        };
        cx.notify();
    }

    /// Reload on every change: this page reports on all of them.
    ///
    /// The data changes ([`DataChanged`]) and the runs ([`JobEvent`]) both
    /// change what the page shows: a run that finished — successfully or not —
    /// is a row, its log lines and, on failure, the error chain. A failed run
    /// announces no `DataChanged` (it changed nothing in the database), so
    /// following the runs too is what keeps the page current while the user
    /// watches it.
    fn watch_changes(&self, cx: &mut Context<Self>) {
        let mut changes = self.services.subscribe();
        let mut runs = self.services.jobs().subscribe();
        cx.spawn(async move |this, cx| {
            loop {
                // Both receivers are cancel safe, so the one that is not ready
                // keeps its place.
                let alive = tokio::select! {
                    change = changes.recv() => received(change),
                    run = runs.recv() => received(run),
                };
                if !alive {
                    break;
                }
                if this.update(cx, |view, cx| view.reload(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Select the row of a run.
    fn select(&mut self, run: i32, cx: &mut Context<Self>) {
        self.selected = Some(run);
        self.reload(cx);
    }

    /// The header of the page: the title band of the shell.
    fn render_header(&self, cx: &Context<Self>) -> impl IntoElement {
        let trailing = match self.data() {
            Some(data) => {
                let failures = data
                    .runs
                    .iter()
                    .filter(|run| run.status == autosched_db::repo::jobs::ERROR)
                    .count();
                format!("{} runs · {failures} failed", data.runs.len())
            }
            None => String::new(),
        };
        PageHeader::new(Page::Activity).trailing(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(SharedString::from(trailing)),
        )
    }
}

impl Render for ActivityView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(cx);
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
                    "The activity could not be read: {error}"
                ))))
                .child(
                    Button::new("activity-retry")
                        .small()
                        .label("Try again")
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
                .into_any_element(),
            Load::Ready(data) => {
                let health = self.render_health(&data.health, cx);
                let runs = self.render_runs(data, cx);
                let detail = self.render_detail(data, cx);
                let logs = self.render_logs(data, cx);
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap(rems(space::PANE_PAD))
                    .p(rems(space::PANE_PAD))
                    .child(health)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .gap(rems(space::PANE_PAD))
                            .child(runs)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .gap(rems(space::BLOCK_GAP))
                                    .child(detail)
                                    .child(logs),
                            ),
                    )
                    .into_any_element()
            }
        };

        div()
            .id(ACTIVITY_VIEW_ID)
            .role(Role::Main)
            .test_support()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(header)
            .child(body)
    }
}

impl ActivityView {
    /// The four health cards of spec 12 §3.
    fn render_health(&self, health: &Health, cx: &App) -> impl IntoElement {
        let tz = timezone(&self.services.settings());
        let now = self.services.now();
        let linear = match health.last_sync {
            Some(at) => format!("last sync {}", clock_time(at, now, tz)),
            None if health.has_account => "never synced".to_owned(),
            None => "no account connected".to_owned(),
        };
        let linear = if health.rate_limited {
            format!("{linear} · rate limited")
        } else {
            linear
        };

        let machines = match health.machines.len() {
            0 => "no machine has reported yet".to_owned(),
            1 => format!(
                "1 machine · last {}",
                clock_time(health.machines[0].last, now, tz)
            ),
            count => format!("{count} machines"),
        };

        // The generation id is `<UTC stamp>-<8 hex random>`: the stamp is what
        // identifies it in a card this narrow (the whole id is in the run's
        // summary, in Activity).
        let backup = match (&health.generation, health.wal_bytes) {
            (Some(generation), Some(size)) => format!(
                "{} · WAL {}",
                generation.split('-').next().unwrap_or(generation),
                file_size(size)
            ),
            (Some(generation), None) => format!(
                "generation {}",
                generation.split('-').next().unwrap_or(generation)
            ),
            (None, Some(size)) => format!("WAL {}", file_size(size)),
            (None, None) => "not configured".to_owned(),
        };

        let estimates = match &health.estimates {
            Some(estimates) => {
                let method = estimates.method.as_deref().unwrap_or("unknown");
                let samples = estimates
                    .samples
                    .map(|samples| format!(" · {samples} samples"))
                    .unwrap_or_default();
                let mae = estimates
                    .mae_ln
                    .map(|mae| format!(" · MAE {mae:.2}"))
                    .unwrap_or_default();
                format!("{method}{samples}{mae}")
            }
            None => "no run yet".to_owned(),
        };

        div()
            .flex_none()
            .flex()
            .gap(rems(space::BLOCK_GAP))
            .children([
                health_card(cx, "linear", "Linear", &linear),
                health_card(cx, "reports", "Work reports", &machines),
                health_card(cx, "backup", "Backup", &backup),
                health_card(cx, "estimates", "Estimates", &estimates),
            ])
    }

    /// The job-run list of spec 12 §3, with its filters.
    fn render_runs(&self, data: &ActivityData, cx: &Context<Self>) -> impl IntoElement {
        let jobs: Vec<AnyElement> =
            std::iter::once(job_chip("all", "All jobs", self.runs.job.is_none(), {
                let view = cx.entity();
                move |_checked, _, cx| {
                    let view = view.clone();
                    view.update(cx, |view, cx| view.filter_job(None, cx));
                }
            }))
            .chain(data.jobs.iter().map(|(key, label)| {
                job_chip(key, label, Some(key) == self.runs.job.as_ref(), {
                    let view = cx.entity();
                    let key = key.clone();
                    move |_checked, _, cx| {
                        let key = key.clone();
                        let view = view.clone();
                        view.update(cx, |view, cx| view.filter_job(Some(key), cx));
                    }
                })
            }))
            .collect();

        let statuses: Vec<AnyElement> = [
            ("all", "Any status", None),
            (
                autosched_db::repo::jobs::OK,
                status_label(autosched_db::repo::jobs::OK),
                Some(autosched_db::repo::jobs::OK),
            ),
            (
                autosched_db::repo::jobs::ERROR,
                status_label(autosched_db::repo::jobs::ERROR),
                Some(autosched_db::repo::jobs::ERROR),
            ),
            (
                autosched_db::repo::jobs::RUNNING,
                status_label(autosched_db::repo::jobs::RUNNING),
                Some(autosched_db::repo::jobs::RUNNING),
            ),
        ]
        .into_iter()
        .map(|(key, label, value)| {
            let active = self.runs.status.as_deref() == value;
            status_chip(key, label, active, {
                let view = cx.entity();
                let value = value.map(str::to_owned);
                move |_checked, _, cx| {
                    let value = value.clone();
                    let view = view.clone();
                    view.update(cx, |view, cx| {
                        view.runs.status = value.clone();
                        view.selected = None;
                        view.reload(cx);
                    });
                }
            })
        })
        .collect();

        let rows: Vec<AnyElement> = data
            .runs
            .iter()
            .map(|run| self.run_row(run, data, cx))
            .collect();
        let empty = rows.is_empty();

        v_flex()
            .flex_1()
            // The pane holds a six-column table (spec 12 §3): at the smallest
            // window the shell allows it declares the width those columns need,
            // and the detail column beside it takes what is left — a table
            // squeezed past this paints its trailing column outside the pane
            // (spec 08 §Layout & balance: "content never clipped or overlapped
            // at the minimum").
            .min_w(rems(RUNS_MIN_REMS))
            .min_h_0()
            .gap(rems(space::GROUP_GAP))
            .child(section_title("Job runs", cx))
            .child(h_wrap(jobs))
            .child(h_wrap(statuses))
            .child(
                div()
                    .id(RUNS_ID)
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .track_scroll(&self.runs_scroll)
                    .overflow_y_scrollbar()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded_lg()
                    .children(match empty {
                        true => {
                            vec![empty_note("No run matches this filter.", cx).into_any_element()]
                        }
                        false => rows,
                    }),
            )
    }

    /// One run of the list.
    fn run_row(&self, run: &JobRunRow, data: &ActivityData, cx: &Context<Self>) -> AnyElement {
        let selected = self.selected == Some(run.id);
        let tz = timezone(&self.services.settings());
        let now = self.services.now();
        let label = data
            .jobs
            .iter()
            .find(|(key, _)| *key == run.job)
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| run.job.clone());
        let id = run.id;

        div()
            .id(run_id(run.id))
            .test_support()
            .role(Role::Button)
            .aria_label(SharedString::from(format!(
                "{label} {} {}",
                status_label(&run.status),
                run.summary().unwrap_or_default()
            )))
            .flex()
            .items_center()
            // The columns of a dense table: one gap between them, narrow enough
            // that the six lanes and the summary fit the pane they are in (spec
            // 12 §3 lists them all; spec 08 §Layout & balance: the summary keeps
            // its room in a pane dragged narrow).
            .gap(rems(space::LABEL_GAP))
            .px(rems(space::ROW_PAD_X))
            .py(rems(space::ROW_PAD_Y))
            .border_b_1()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .when(selected, |row| row.bg(cx.theme().list_active))
            .hover(|row| row.bg(cx.theme().list_hover))
            .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
            .child(run_dot(&run.status, cx))
            .child(
                div()
                    .w(rems(6.))
                    .flex_none()
                    // A lane keeps its column and gives its width back to a
                    // pane narrower than the table: `min_w_0` is what lets it
                    // truncate instead of being painted outside the pane.
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(SharedString::from(label)),
            )
            .child(
                div()
                    .w(rems(3.))
                    .flex_none()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(run.trigger.clone())),
            )
            .child(
                div()
                    .w(rems(4.))
                    .flex_none()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(clock_time(run.started_at, now, tz))),
            )
            .child(
                div()
                    .w(rems(3.5))
                    .flex_none()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(match run.duration() {
                        Some(duration) => duration_text(duration),
                        None => "running…".to_owned(),
                    })),
            )
            // The status in words, beside the dot that colours it: the state of
            // a run is never only a colour (spec 12 §3; Design Guides
            // §Accessibility).
            .child(
                div()
                    .id(run_status_id(run.id))
                    .test_support()
                    .aria_label(SharedString::from(status_label(&run.status)))
                    .w(rems(4.5))
                    .flex_none()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .when(run.status == autosched_db::repo::jobs::ERROR, |word| {
                        word.text_color(cx.theme().danger)
                    })
                    .when(run.status != autosched_db::repo::jobs::ERROR, |word| {
                        word.text_color(cx.theme().muted_foreground)
                    })
                    .child(SharedString::from(status_label(&run.status))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(SharedString::from(match run.summary() {
                        Some(summary) => summary,
                        None => run
                            .error_chain
                            .as_deref()
                            .map(crate::jobs::one_line)
                            .unwrap_or_default(),
                    })),
            )
            .into_any_element()
    }

    /// The details of the selected run: its summary, its error chain, the hint
    /// of spec 12 §4 and the log lines it emitted.
    fn render_detail(&self, data: &ActivityData, cx: &Context<Self>) -> AnyElement {
        let tz = timezone(&self.services.settings());
        let now = self.services.now();
        let Some(selected) = self.selected else {
            return div()
                .flex_none()
                .child(empty_note("Select a run to see what it did.", cx))
                .into_any_element();
        };
        let Some(run) = data.run(selected) else {
            return div()
                .flex_none()
                .child(empty_note("Select a run to see what it did.", cx))
                .into_any_element();
        };

        let mut body = v_flex()
            .id(DETAIL_ID)
            .test_support()
            .gap(rems(space::GROUP_GAP))
            .child(
                div()
                    .text_sm()
                    .font_medium()
                    .child(SharedString::from(format!(
                        "Run {} · {}",
                        run.id,
                        data.jobs
                            .iter()
                            .find(|(key, _)| *key == run.job)
                            .map(|(_, label)| label.clone())
                            .unwrap_or_else(|| run.job.clone()),
                    ))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!(
                        "{} · {} · {}{}",
                        run.trigger,
                        run.status,
                        clock_time(run.started_at, now, tz),
                        run.duration()
                            .map(|duration| format!(" · {}", duration_text(duration)))
                            .unwrap_or_default(),
                    ))),
            );
        if let Some(summary) = run.summary() {
            body = body.child(div().text_sm().child(SharedString::from(summary)));
        }
        if let Some(chain) = &run.error_chain {
            body = body.child(
                div()
                    .id(CHAIN_ID)
                    .test_support()
                    // The chain is one block for a screen reader, not a
                    // paragraph of English (spec 12 §3).
                    .aria_label(SharedString::from(chain.clone()))
                    .p(rems(space::BLOCK_GAP))
                    .rounded_md()
                    .bg(cx.theme().group_box)
                    .font_family("monospace")
                    .text_xs()
                    .child(SharedString::from(chain.clone())),
            );
        }
        if let Some(hint) = run.hint() {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().warning)
                    .child(SharedString::from(hint)),
            );
        }
        if !data.run_logs.is_empty() {
            let lines: Vec<AnyElement> = data
                .run_logs
                .iter()
                .map(|line| {
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(format!(
                            "{} {}{}",
                            line.level,
                            line.target,
                            if line.message.is_empty() {
                                String::new()
                            } else {
                                format!(" · {}", line.message)
                            }
                        )))
                        .into_any_element()
                })
                .collect();
            body = body.child(section_title("Log of this run", cx)).child(
                v_flex()
                    .max_h(rems(7.5))
                    .overflow_y_scrollbar()
                    .gap(rems(space::step::PARTS))
                    .children(lines),
            );
        }
        body.into_any_element()
    }

    /// The log viewer of spec 12 §3, with its level filter and search.
    fn render_logs(&self, data: &ActivityData, cx: &Context<Self>) -> impl IntoElement {
        let tz = timezone(&self.services.settings());
        let levels: Vec<AnyElement> = Level::ALL
            .into_iter()
            .map(|level| {
                let active = self.min_level == level;
                level_chip(level, active, {
                    let view = cx.entity();
                    move |_checked, _, cx| {
                        view.update(cx, |view, cx| {
                            view.min_level = level;
                            view.reload(cx);
                        });
                    }
                })
            })
            .collect();

        let lines: Vec<AnyElement> = data
            .logs
            .iter()
            .map(|line| {
                div()
                    .id(log_line_id(line.id))
                    .test_support()
                    .flex()
                    .gap(rems(space::GROUP_GAP))
                    .px(rems(space::ROW_PAD_X))
                    .py(rems(space::step::PARTS))
                    .text_xs()
                    .child(
                        div()
                            .flex_none()
                            .w(rems(3.5))
                            .min_w_0()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(clock_time_fine(line.ts, tz))),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(rems(2.5))
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(line.level.clone())),
                    )
                    .child(
                        // The module name shares the row's spare width with the
                        // message and stops at its declared lane: it is a path
                        // that truncates at every window size anyway, and the
                        // message beside it is what the line is read for.
                        div()
                            .flex_1()
                            .min_w(rems(2.5))
                            .max_w(rems(6.))
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(line.target.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(line.message.clone())),
                    )
                    .into_any_element()
            })
            .collect();
        let empty = lines.is_empty();

        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(rems(space::GROUP_GAP))
            .child(section_title("Log", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(rems(space::BLOCK_GAP))
                    .child(h_wrap(levels))
                    .child(
                        // The field shares the row with the chips and gives its
                        // width back with the pane (spec 08 §Layout & balance):
                        // a fixed one is painted past the pane at the smallest
                        // window.
                        div()
                            .flex_1()
                            .min_w(rems(8.))
                            .max_w(rems(15.))
                            .child(Input::new(&self.search_input).id(SEARCH_ID).small()),
                    ),
            )
            .child(
                div()
                    .id(LOG_ID)
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded_lg()
                    .child(
                        div()
                            .id("activity-log-scroll")
                            .flex_1()
                            .min_h_0()
                            .track_scroll(&self.log_scroll)
                            .overflow_y_scrollbar()
                            .children(match empty {
                                true => {
                                    vec![empty_note("No log line matches.", cx).into_any_element()]
                                }
                                false => lines,
                            }),
                    ),
            )
    }
}

/// A card of the health row.
fn health_card(cx: &App, name: &'static str, title: &str, value: &str) -> impl IntoElement {
    v_flex()
        .id(health_card_id(name))
        .test_support()
        .flex_1()
        .min_w_0()
        .gap(rems(space::LABEL_GAP))
        .p(rems(space::BLOCK_GAP))
        .border_1()
        .border_color(cx.theme().border)
        .rounded_lg()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(SharedString::from(title.to_owned())),
        )
        .child(
            div()
                .truncate()
                .text_sm()
                .child(SharedString::from(value.to_owned())),
        )
}

/// A section title, in the page's own hierarchy.
fn section_title(title: &str, cx: &App) -> impl IntoElement {
    div()
        .text_sm()
        .font_medium()
        .text_color(cx.theme().muted_foreground)
        .child(SharedString::from(title.to_owned()))
}

/// What a section says when it has nothing to show.
fn empty_note(note: &str, cx: &App) -> impl IntoElement {
    div()
        .p(rems(space::BLOCK_GAP))
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(SharedString::from(note.to_owned()))
}

/// A wrapping row of filter chips.
fn h_wrap(children: Vec<AnyElement>) -> impl IntoElement {
    div()
        .flex()
        .flex_wrap()
        .gap(rems(space::LABEL_GAP))
        .children(children)
}

/// The status dot of a run: a spinner while it runs, red when it failed.
fn run_dot(status: &str, cx: &App) -> AnyElement {
    let colour = match status {
        autosched_db::repo::jobs::ERROR => DotColor::Error,
        _ => DotColor::Ok,
    };
    shell::dot(status == autosched_db::repo::jobs::RUNNING, colour, cx).into_any_element()
}

/// The status of a run in words (spec 12 §3: the row's status is a column, and
/// a colour is never the only signal). The filter chips and the row name a
/// state the same way.
pub fn status_label(status: &str) -> &str {
    match status {
        autosched_db::repo::jobs::OK => "Succeeded",
        autosched_db::repo::jobs::ERROR => "Failed",
        autosched_db::repo::jobs::RUNNING => "Running",
        other => other,
    }
}

/// A job filter chip.
fn job_chip(
    key: &str,
    label: &str,
    active: bool,
    on_click: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Toggle::new(job_chip_id(key))
        .label(label.to_owned())
        .xsmall()
        .checked(active)
        .on_click(on_click)
        .into_any_element()
}

/// A status filter chip.
fn status_chip(
    key: &str,
    label: &str,
    active: bool,
    on_click: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Toggle::new(status_chip_id(key))
        .label(label.to_owned())
        .xsmall()
        .checked(active)
        .on_click(on_click)
        .into_any_element()
}

/// A level filter chip.
fn level_chip(
    level: Level,
    active: bool,
    on_click: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Toggle::new(level_chip_id(level))
        .label(level.key().to_owned())
        .xsmall()
        .checked(active)
        .on_click(on_click)
        .into_any_element()
}

/// Whether a broadcast receiver is still alive: a lagging one missed values
/// but must still reload, a closed one is the end of its sender.
fn received<T>(result: Result<T, tokio::sync::broadcast::error::RecvError>) -> bool {
    match result {
        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
        Err(tokio::sync::broadcast::error::RecvError::Closed) => false,
    }
}

/// `09:12` in the settings' time zone, with the day when it is not today's.
///
/// `now` is the application's clock: whether a timestamp is today's is a
/// question about the clock the app runs on, not about the wall clock of the
/// machine (`--demo` freezes it, and the page must show the same times then).
pub fn clock_time(at: DateTime<Utc>, now: DateTime<Utc>, tz: Tz) -> String {
    let local = at.with_timezone(&tz);
    let today = now.with_timezone(&tz).date_naive();
    match local.date_naive() == today {
        true => local.format("%H:%M").to_string(),
        false => local.format("%d %b %H:%M").to_string(),
    }
}

/// `09:12:04`, the log's own granularity.
pub fn clock_time_fine(at: DateTime<Utc>, tz: Tz) -> String {
    at.with_timezone(&tz).format("%H:%M:%S").to_string()
}

/// A run's duration: milliseconds under a second, then seconds, then minutes.
pub fn duration_text(duration: TimeDelta) -> String {
    let millis = duration.num_milliseconds();
    match millis {
        millis if millis < 1000 => format!("{millis} ms"),
        millis if millis < 60_000 => format!("{:.1} s", millis as f64 / 1000.0),
        _ => format!(
            "{} min {} s",
            duration.num_minutes(),
            duration.num_seconds() % 60
        ),
    }
}
