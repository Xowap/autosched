//! The Scheduling tab: the ordered work suggestions of `docs/spec/04` and the
//! explanation of the selected one (spec 08, "Scheduling tab").
//!
//! The tab owns the strategy parameters (`setting["schedule.params"]`: the
//! preset the user picked or the copy they tuned), the strategy control, the
//! Tune panel and the suggestion list. Scheduling is pure and fast, so a
//! parameter edit is persisted immediately and recomputes the list after a
//! short debounce (spec 08) instead of leaving a stale order on screen.

mod explain;
mod picks;
mod tune;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context as _, Result};
use autosched_core::schedule::{StrategyParams, StrategyPreset, Suggestion};
use autosched_core::worklog::ManualWork;
use autosched_db::Settings;
use autosched_db::repo;
use chrono::{DateTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IndexPath, Sizable as _, StyledExt as _, WindowExt as _, alert::Alert,
    button::Button, button::ButtonVariants as _, date_picker::DatePickerState, input::InputEvent,
    menu::ContextMenuExt as _, notification::Notification, scroll::Scrollbar,
    searchable_list::SearchableVec, select::Select, select::SelectEvent, select::SelectState,
    slider::SliderEvent, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    Window, base::TestSupportExt as _, div, prelude::FluentBuilder as _, rems,
};
use sea_orm::DatabaseConnection;

use crate::data::{self, Scheduling, Unschedulable, WorkingNow};
use crate::issue_state::CloseKind;
use crate::quick_actions::{self, QuickCommand, QuickHost, QuickIssue};
use crate::services::{DataChanged, Services};
use crate::shell::panes::{self, Opening, Pane, Panes, Screen};
use crate::shell::space;
use crate::shell::{Page, PageHeader};

pub use explain::{EXPLAIN_EMPTY_ID, REASON_ID};
pub use picks::{RAIL_ID, TOP_PICKS_ID, pick_id};
pub use tune::Param;

use explain::{ReasonTag, hours, start};
use picks::PickCard;
use tune::TuneRow;

/// Element id of the view root.
pub const SCHEDULE_VIEW_ID: &str = "schedule-view";

/// Element id of the pane group holding the top picks, the list and the
/// explanation (spec 08 §Layout & balance).
const PANES_ID: &str = "schedule-panes";

/// Element id of the button that collapses the top picks to their rail.
pub const HIDE_PICKS_ID: &str = "hide-picks";

/// Element id of the button that opens the top picks from their rail.
pub const SHOW_PICKS_ID: &str = "show-picks";

/// Element id of the strategy select (spec 08).
pub const STRATEGY_ID: &str = "strategy";

/// Element id of the Tune toggle (spec 08).
pub const TUNE_ID: &str = "tune";

/// Element id of the Tune panel the toggle reveals.
pub const TUNE_PANEL_ID: &str = "tune-panel";

/// Element id of the explanation panel (spec 08).
pub const EXPLAIN_ID: &str = "schedule-explain";

/// Element id of the **Locate in buckets** button of the explanation panel
/// (spec 08 §Scheduling).
pub const LOCATE_IN_BUCKETS_ID: &str = "show-in-buckets";

/// Element id of the suggestion list's scroll container (spec 08
/// §Layout & balance: its last row is reachable).
pub const LIST_ID: &str = "schedule-list";

/// Element id of the loading hint.
pub const LOADING_ID: &str = "schedule-loading";

/// Element id of the empty state.
pub const EMPTY_ID: &str = "schedule-empty";

/// Element id of the "Working now" banner.
pub const WORKING_NOW_ID: &str = "working-now";

/// The setting holding the strategy parameters (spec 08).
pub const PARAMS_SETTING: &str = "schedule.params";

/// Label of the strategy entry shown when the parameters match no preset.
const CUSTOM_STRATEGY: &str = "Custom";

/// How long a parameter edit waits before the list is recomputed (spec 08).
pub const RECOMPUTE_DEBOUNCE: Duration = Duration::from_millis(200);

/// What the Scheduling tab asks the shell to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleEvent {
    /// Switch to the Work buckets tab and reveal this ticket (spec 08, the
    /// explanation panel's "Locate in buckets").
    ShowInBuckets {
        /// Identifier of the suggested ticket, e.g. `KFF-129` (spec 08
        /// §Scheduling: "Locate in buckets").
        identifier: String,
    },
}

/// One rendered suggestion.
struct Row {
    /// The scheduler's slice.
    suggestion: Suggestion,
    /// An earlier row already suggests this ticket: a repeated slice, shown as
    /// "(cont.)" (spec 08).
    continuation: bool,
    /// The reason tags of spec 08.
    tags: Vec<ReasonTag>,
}

/// The suggestion the explanation panel describes.
///
/// The list is rebuilt on every recompute, so the selection carries domain
/// identity — the head issue and its sequence — next to the rank that makes it
/// one row: a ticket can be suggested several times, and selecting a
/// continuation must not highlight (or explain) the first slice of the same
/// ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Selection {
    rank: usize,
    issue_id: String,
    sequence_root_id: String,
}

impl Selection {
    /// The selection of a row.
    fn of(row: &Row) -> Self {
        Self {
            rank: row.suggestion.rank,
            issue_id: row.suggestion.issue_id.clone(),
            sequence_root_id: row.suggestion.sequence_root_id.clone(),
        }
    }

    /// Whether `row` still shows this selection.
    fn matches(&self, row: &Row) -> bool {
        self.rank == row.suggestion.rank
            && self.issue_id == row.suggestion.issue_id
            && self.sequence_root_id == row.suggestion.sequence_root_id
    }
}

/// Whether two suggestions are the same ticket: the same head issue of the same
/// work sequence, which is what one suggestion row is about (spec 08).
fn same_ticket(left: &Suggestion, right: &Suggestion) -> bool {
    left.issue_id == right.issue_id && left.sequence_root_id == right.sequence_root_id
}

/// Which control the user just used.
///
/// The value is written back to the *other* control only: rewriting the control
/// under the pointer would fight the drag or the caret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    /// The slider of a Tune row.
    Slider,
    /// The number input of a Tune row.
    Number,
}

/// The Scheduling tab.
pub struct ScheduleView {
    /// Injected by the shell (spec 00, "Runtime model").
    services: Services,
    focus_handle: FocusHandle,
    /// The parameters the list is computed with.
    params: StrategyParams,
    /// The parameters the database holds: a failed save falls back to them.
    saved: StrategyParams,
    /// The strategy control: the presets of `docs/spec/04`; "Custom" is its
    /// placeholder, shown when the parameters match none of them.
    strategies: Entity<SelectState<SearchableVec<&'static str>>>,
    /// One row per tunable parameter.
    tune: Vec<TuneRow>,
    /// Whether the Tune panel is revealed.
    tune_open: bool,
    /// The suggestion list, in rank order.
    rows: Vec<Row>,
    /// The cards of the top-picks column: the strategies that agree, grouped
    /// (spec 08, "Top pick per strategy").
    picks: Vec<PickCard>,
    /// Linear url per issue id, for "Open in Linear".
    urls: HashMap<String, String>,
    /// The Linear project of every ticket that has one, by issue id
    /// (spec 08: the rows and the explanation name it).
    projects: HashMap<String, String>,

    /// The work interval that just ended, for the "Working now" banner.
    working_now: Option<WorkingNow>,
    /// What this machine declared it is working on now (spec 08 §Quick
    /// actions): it is the banner's first source, an interval is the fallback.
    declared: Option<ManualWork>,
    /// The quick actions of every cached ticket, by issue id (spec 08 §Quick
    /// actions).
    quick: HashMap<String, quick_actions::QuickIssue>,
    /// The date picker the hard-deadline dialog edits.
    due_date: Entity<DatePickerState>,
    /// Why the list is empty, when it is.
    unschedulable: Option<Unschedulable>,
    /// The selected suggestion.
    selected: Option<Selection>,
    /// The ticket a card click asked for, which the list on screen did not
    /// hold: the strategy switch it made is what brings its row in, and the
    /// selection follows it when the recomputed list arrives.
    pending_pick: Option<Suggestion>,
    /// Whether a load or recompute is in flight.
    loading: bool,
    /// The last load failure, shown instead of a stale list.
    error: Option<String>,
    /// The debounced recompute; replacing it cancels the pending one.
    recompute: Option<Task<()>>,
    /// The top picks, the list and the explanation panes, with the widths the
    /// user left behind (spec 08 §Layout & balance).
    panes: Panes,
    /// Keeps the suggestion list's scrollbar on the rows it scrolls.
    list_scroll: ScrollHandle,
    /// Keeps the control subscriptions alive for as long as the view lives.
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ScheduleEvent> for ScheduleView {}

impl ScheduleView {
    /// Build the view: its controls, its subscriptions and its first load.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let params = StrategyParams::default();
        let strategies = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(strategy_items()),
                strategy_index(&params),
                window,
                cx,
            )
        });

        let mut tune = Vec::with_capacity(Param::ALL.len());
        let mut subscriptions = Vec::new();
        for param in Param::ALL {
            let row = TuneRow::new(param, param.get(&params), window, cx);
            subscriptions.push(cx.subscribe_in(
                &row.slider,
                window,
                move |this: &mut Self, _, event: &SliderEvent, window, cx| {
                    if let SliderEvent::Change(value) = event {
                        this.set_parameter(
                            param,
                            f64::from(value.start()),
                            Edit::Slider,
                            window,
                            cx,
                        );
                    }
                },
            ));
            subscriptions.push(cx.subscribe_in(
                &row.number,
                window,
                move |this: &mut Self, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        // Intermediate states while typing ("", "1.") are left
                        // to the next keystroke instead of becoming a value.
                        if let Ok(value) = input.read(cx).value().parse::<f64>() {
                            this.set_parameter(param, value, Edit::Number, window, cx);
                        }
                    }
                },
            ));
            tune.push(row);
        }

        subscriptions.push(cx.subscribe_in(
            &strategies,
            window,
            |this: &mut Self, _, event: &SelectEvent<SearchableVec<&'static str>>, window, cx| {
                let SelectEvent::Confirm(Some(label)) = event else {
                    return;
                };
                if let Some(preset) = preset_of(label) {
                    this.apply_params(preset.params(), window, cx);
                }
            },
        ));

        let panes = Panes::new(&services, Screen::Schedule, schedule_panes(), cx);
        let mut view = Self {
            services,
            focus_handle: cx.focus_handle(),
            params,
            saved: StrategyParams::default(),
            strategies,
            tune,
            tune_open: false,
            rows: Vec::new(),
            picks: Vec::new(),
            projects: HashMap::new(),
            urls: HashMap::new(),
            working_now: None,
            declared: None,
            quick: HashMap::new(),
            due_date: quick_actions::due_date_picker(window, cx),
            unschedulable: None,
            selected: None,
            pending_pick: None,
            loading: true,
            error: None,
            recompute: None,
            panes,
            list_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        view.observe_changes(window, cx);
        // The panes' widths are a preference, not data: the page draws its
        // declared layout until they arrive.
        panes::load(
            &view.services,
            Screen::Schedule,
            window.window_handle(),
            cx,
            |view: &mut Self| &mut view.panes,
        );
        view.load_now(None, window, cx);
        view
    }

    /// Show or hide the top picks (spec 08: they are collapsible).
    ///
    /// A pane narrower than [`PICKS_CARDS_FROM`] *is* the rail, so the one
    /// button means both things: a rail opens the pane at its own width, and a
    /// pane showing its cards collapses back to the rail.
    fn toggle_picks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panes.toggle(PICKS_PANE, window, cx);
    }

    // ----- selection -----------------------------------------------------

    /// The row the explanation panel describes.
    fn selected_row(&self) -> Option<&Row> {
        let selection = self.selected.as_ref()?;
        self.rows.iter().find(|row| selection.matches(row))
    }

    /// How far the suggestion list can scroll and how far it has, in pixels:
    /// the UI tests assert that a list longer than the pane reaches its last
    /// row (spec 08 §Layout & balance). The view itself does not read it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn list_scroll(&self) -> (f32, f32) {
        (
            self.list_scroll.max_offset().y.into(),
            self.list_scroll.offset().y.into(),
        )
    }

    /// Select the row at `index` of the list.
    ///
    /// The list follows the selection: the explanation panel describes the row
    /// on screen, and a row the keyboard walks to is brought into view
    /// (spec 08 §Layout & balance).
    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.list_scroll.scroll_to_item(index);
        let selected = self.rows.get(index).map(Selection::of);
        if self.selected != selected {
            self.selected = selected;
            cx.notify();
        }
    }

    /// Move the selection by `delta` rows.
    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|selection| self.rows.iter().position(|row| selection.matches(row)))
            .map_or(if delta > 0 { -1 } else { 0 }, |index| index as isize);
        let last = self.rows.len() as isize - 1;
        let next = (current + delta).clamp(0, last) as usize;
        self.select(next, cx);
    }

    /// Clear the selection, closing the explanation panel.
    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.selected.take().is_some() {
            cx.notify();
        }
    }

    /// Select the row a top-pick card stands for (spec 08, "Top pick per
    /// strategy").
    ///
    /// The list on screen is the current strategy's; when it holds the ticket,
    /// clicking the card is a selection like clicking the row. When it does
    /// not, the strategy switches to the card's first preset — the one that
    /// makes this ticket its rank 1 — and the row is selected once that
    /// recompute lands.
    fn select_pick(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.picks.get(index) else {
            return;
        };
        if let Some(position) = card.row_in(&self.rows) {
            self.select(position, cx);
            return;
        }

        // A card whose strategies are all tuned parameters is the strategy on
        // screen, and its rank 1 is the first row of the list it was computed
        // for: it is never the one the list does not hold.
        let Some(preset) = card.first_preset() else {
            tracing::error!(
                ticket = %card.ticket().identifier,
                "the card of the current strategy holds a ticket that is not in its list"
            );
            return;
        };

        self.pending_pick = Some(card.ticket().clone());
        self.apply_params(preset.params(), window, cx);
    }

    // ----- parameters ----------------------------------------------------

    /// Reveal or hide the Tune panel.
    fn toggle_tune(&mut self, cx: &mut Context<Self>) {
        self.tune_open = !self.tune_open;
        cx.notify();
    }

    /// Apply a parameter the user edited.
    ///
    /// The value is clamped to the parameter's range and rounded to its step,
    /// the change is persisted, and the list is recomputed after the debounce.
    /// Editing a value that lands exactly on a preset keeps that preset.
    fn set_parameter(
        &mut self,
        param: Param,
        value: f64,
        edit: Edit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = param.clamp(value);
        if param.get(&self.params) == value {
            return;
        }
        param.set(&mut self.params, value);

        let row = &self.tune[param.index()];
        match edit {
            Edit::Slider => row.sync_input(value, window, cx),
            Edit::Number => row.sync_slider(value, window, cx),
        }
        self.sync_strategy(window, cx);
        self.persist(window, cx);
        self.recompute_after_debounce(window, cx);
    }

    /// Use the parameters of a preset the user picked.
    fn apply_params(
        &mut self,
        params: StrategyParams,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.params == params {
            return;
        }
        self.params = params;
        self.sync_controls(window, cx);
        self.persist(window, cx);
        self.recompute_after_debounce(window, cx);
    }

    /// Show the current parameters in the strategy control.
    fn sync_strategy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = strategy_index(&self.params);
        self.strategies
            .update(cx, |state, cx| state.set_selected_index(index, window, cx));
    }

    /// Show the current parameters in the strategy control and the Tune panel.
    fn sync_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_strategy(window, cx);
        for row in &self.tune {
            let value = row.param.get(&self.params);
            row.sync_slider(value, window, cx);
            row.sync_input(value, window, cx);
        }
    }

    /// Write the parameters to `setting["schedule.params"]`.
    ///
    /// The write is asynchronous; a failure falls back to the parameters the
    /// database still holds and says so (spec 08, "Async & state rules").
    fn persist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let db = self.services.database().clone();
        let params = self.params.clone();
        let written = params.clone();
        let receiver = self
            .services
            .spawn(async move { repo::settings::set(&db, PARAMS_SETTING, &params).await });

        cx.spawn_in(window, async move |this, cx| {
            let outcome = match receiver.await {
                Ok(result) => result.map_err(|error| format!("{error:#}")),
                Err(_) => Err("the settings task stopped".to_owned()),
            };
            this.update_in(cx, |view, window, cx| match outcome {
                Ok(()) => view.params_saved(written),
                Err(error) => view.params_not_saved(&error, window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// The database now holds `params`.
    fn params_saved(&mut self, params: StrategyParams) {
        self.saved = params;
    }

    /// A failed save: show the parameters the database still holds.
    fn params_not_saved(&mut self, error: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.params = self.saved.clone();
        self.sync_controls(window, cx);
        window.push_notification(
            Notification::error(format!("Could not save the strategy parameters: {error}")),
            cx,
        );
        self.recompute_now(window, cx);
    }

    // ----- loading -------------------------------------------------------

    /// Recompute the list after the debounce, cancelling a pending recompute.
    fn recompute_after_debounce(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let params = self.params.clone();
        self.loading = true;
        self.recompute = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(RECOMPUTE_DEBOUNCE).await;
            let loaded = load(&services, Some(params)).await;
            this.update_in(cx, |view, window, cx| view.apply(loaded, window, cx))
                .ok();
        }));
        cx.notify();
    }

    /// Recompute the list now, cancelling a pending recompute.
    fn recompute_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_now(Some(self.params.clone()), window, cx);
    }

    /// Load the suggestions for `params`, or for the persisted parameters when
    /// `params` is `None` (the first load).
    fn load_now(
        &mut self,
        params: Option<StrategyParams>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let services = self.services.clone();
        self.loading = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let loaded = load(&services, params).await;
            this.update_in(cx, |view, window, cx| view.apply(loaded, window, cx))
                .ok();
        })
        .detach();
    }

    /// Take the result of a load.
    fn apply(
        &mut self,
        loaded: Result<(StrategyParams, Scheduling)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        match loaded {
            Ok((params, scheduling)) => {
                self.params = params.clone();
                self.saved = params;
                self.rows = rows_of(scheduling.suggestions);
                self.picks = picks::cards(&scheduling.top_picks);
                self.urls = scheduling.urls;
                self.projects = scheduling.projects;
                self.working_now = scheduling.working_now;
                self.declared = scheduling.working;
                self.quick = scheduling.quick;
                self.unschedulable = scheduling.unschedulable;
                self.error = None;
                self.sync_controls(window, cx);

                // A card click switched the strategy for a ticket this reload
                // was meant to bring in; the selection follows it. A ticket
                // that is still not there selects nothing, like a selection
                // whose row went away.
                if let Some(pending) = self.pending_pick.take() {
                    self.selected = self
                        .rows
                        .iter()
                        .find(|row| same_ticket(&pending, &row.suggestion))
                        .map(Selection::of);
                }
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|selection| !self.rows.iter().any(|row| selection.matches(row)))
                {
                    self.selected = None;
                }
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                self.rows.clear();
                self.picks.clear();
                self.urls.clear();
                self.projects.clear();
                self.working_now = None;
                self.declared = None;
                self.quick.clear();
                self.unschedulable = None;
                self.selected = None;
                // A card click waits for a list that never arrived: nothing may
                // select a row of it later, behind the user's back.
                self.pending_pick = None;
            }
        }
        cx.notify();
    }

    /// Reload the list when something it is made of changed (spec 08, "Shell").
    ///
    /// The notifications arrive on the tokio runtime, so they are forwarded to
    /// the GPUI thread first: the view is an *Observer* of the database.
    fn observe_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (sender, mut changes) = futures::channel::mpsc::unbounded();
        let mut events = self.services.subscribe();
        // The receiver is only read by the forwarding task; the notification
        // itself is fire-and-forget.
        drop(self.services.spawn(async move {
            while let Ok(changed) = events.recv().await {
                if sender.unbounded_send(changed).is_err() {
                    break;
                }
            }
        }));

        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(changed) = changes.next().await {
                if !matches!(
                    changed,
                    DataChanged::Issues
                        | DataChanged::Buckets
                        | DataChanged::Work
                        | DataChanged::Estimates
                        | DataChanged::Snoozes
                        // A saved settings section changes the working week
                        // (spec 12 §2: applied live).
                        | DataChanged::Settings
                ) {
                    continue;
                }
                let reloaded = this.update_in(cx, |view, window, cx| {
                    view.recompute_now(window, cx);
                });
                if reloaded.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    // ----- rendering -----------------------------------------------------

    /// The page header: the title, the strategy control, the Tune toggle and
    /// the summary of what the list holds.
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let header = PageHeader::new(Page::Schedule)
            .action(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Strategy"),
            )
            .action(
                Select::new(&self.strategies)
                    .id(STRATEGY_ID)
                    .placeholder(CUSTOM_STRATEGY)
                    .accessibility_label("Strategy")
                    .w_48(),
            )
            .action(
                Button::new(TUNE_ID)
                    .ghost()
                    .label("Tune")
                    .icon(Icon::new(match self.tune_open {
                        true => IconName::ChevronDown,
                        false => IconName::ChevronRight,
                    }))
                    .toggled(self.tune_open)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_tune(cx))),
            );

        // What the list holds is quiet information at the trailing edge of the
        // band, and it is absent until there is something to count.
        match self.rows.is_empty() {
            true => header,
            false => {
                let planned: f64 = self.rows.iter().map(|row| row.suggestion.slice_hours).sum();
                let summary = format!(
                    "{} suggestions · {} planned",
                    self.rows.len(),
                    hours(planned)
                );
                header.trailing(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(summary),
                )
            }
        }
    }

    /// The banner of the work the user declared himself
    /// (spec 08 §Quick actions): **Start working** on a ticket, and the Stop
    /// not yet given.
    ///
    /// The same row as the interval banner: one banner, one fact — what is
    /// being worked on now.
    fn render_declared(
        working: &ManualWork,
        now: DateTime<Utc>,
        cx: &Context<ScheduleView>,
    ) -> AnyElement {
        let ago = crate::shell::ago(working.started, now);
        div()
            .id(WORKING_NOW_ID)
            .role(Role::Status)
            .aria_label(format!(
                "Working on {} now, started {}",
                working.ticket, ago
            ))
            .test_support()
            .h_flex()
            .items_center()
            .gap(rems(space::GROUP_GAP))
            .px(rems(space::ROW_PAD_X))
            .py(rems(space::ROW_PAD_Y))
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().group_box)
            .child(
                Icon::new(IconName::Timer)
                    .xsmall()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child("Working now"),
            )
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size)
                    .child(working.ticket.clone()),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!("started {ago}"))),
            )
            .into_any_element()
    }

    /// The "Working now" banner: a real work interval of a ticket ended less
    /// than ten minutes ago (spec 08).
    ///
    /// One line, one fact: the ticket and when the interval ended. What was
    /// logged is in the accessible name, where it costs the title no room
    /// (Design Guides §Interface language: "let context carry context").
    fn render_working_now(
        &self,
        working: &WorkingNow,
        now: DateTime<Utc>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let minutes = (now - working.end).num_minutes().max(0);
        let worked = (working.end - working.start).num_minutes().max(0);
        div()
            .id(WORKING_NOW_ID)
            .role(Role::Status)
            .aria_label(format!(
                "Working now: {}, interval ended {} ago, {} logged",
                working.ticket,
                minutes_ago(minutes),
                logged(worked),
            ))
            .test_support()
            .h_flex()
            .items_center()
            .gap(rems(space::GROUP_GAP))
            .px(rems(space::ROW_PAD_X))
            .py(rems(space::ROW_PAD_Y))
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().group_box)
            .child(
                Icon::new(IconName::Timer)
                    .xsmall()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child("Working now"),
            )
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size)
                    .child(working.ticket.clone()),
            )
            .when_some(working.title.clone(), |this, title| {
                this.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(title),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(ended_ago(minutes)),
            )
            .into_any_element()
    }

    /// One suggestion row (id `("suggestion", rank)`).
    fn render_row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let suggestion = &row.suggestion;
        let selected = self
            .selected
            .as_ref()
            .is_some_and(|selection| selection.matches(row));
        let bucket = SharedString::from(bucket_path(suggestion));
        let label = format!(
            "{} {} — {} at +{}, from {}",
            suggestion.identifier,
            suggestion.title,
            hours(suggestion.slice_hours),
            hours(suggestion.cumulative_hours),
            bucket,
        );

        div()
            .id(("suggestion", suggestion.rank))
            .test_support()
            .role(Role::ListItem)
            .aria_label(label)
            .aria_selected(selected)
            .cursor_pointer()
            // A row keeps its own height: a list longer than the window
            // scrolls, it does not squash its rows and cut the last ones off
            // (spec 08 §Layout & balance).
            .flex_none()
            .px(rems(space::ROW_PAD_X))
            .py(rems(space::ROW_PAD_Y))
            .rounded(cx.theme().radius)
            .when(selected, |this| this.bg(cx.theme().list_active))
            .when(!selected, |this| {
                this.hover(|this| this.bg(cx.theme().list_hover))
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.focus_handle.focus(window, cx);
                this.select(index, cx);
            }))
            // The quick actions of the ticket, without leaving the list
            // (spec 08 §Quick actions): the same commands as the explanation
            // panel's buttons.
            .context_menu({
                let issue = self.quick.get(&suggestion.issue_id).cloned();
                move |menu, _, _| match &issue {
                    Some(issue) => quick_actions::menu(menu, issue),
                    None => menu,
                }
            })
            .h_flex()
            .items_start()
            .gap(rems(space::BLOCK_GAP))
            .child(
                div()
                    .w_6()
                    .flex_none()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(suggestion.rank.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .v_flex()
                    .gap_1()
                    // The identity, and the numbers: `(cont.)` and the slice
                    // before the accumulated start, all in one trailing lane so
                    // their right edges line up down the whole list.
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .h_flex()
                            .items_center()
                            .gap(rems(space::GROUP_GAP))
                            .child(
                                div()
                                    .w_16()
                                    .flex_none()
                                    .text_sm()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size)
                                    .child(suggestion.identifier.clone()),
                            )
                            .child(
                                div()
                                    .id(("suggestion-title", suggestion.rank))
                                    .test_support()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .child(suggestion.title.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .h_flex()
                                    .items_center()
                                    .justify_end()
                                    .gap(rems(space::GROUP_GAP))
                                    // The lane the `(cont.)` marker needs exists
                                    // only for the rows that carry one: an
                                    // empty lane on every ordinary row would
                                    // take its width from the title for
                                    // nothing. The two numbers after it stay
                                    // right-aligned either way, so the columns
                                    // still line up down the list.
                                    .when(row.continuation, |this| {
                                        this.child(
                                            div()
                                                .w(rems(2.75))
                                                .flex_none()
                                                .text_right()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("(cont.)"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .w(rems(2.5))
                                            .flex_none()
                                            .text_right()
                                            .text_sm()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(cx.theme().mono_font_size)
                                            .child(hours(suggestion.slice_hours)),
                                    )
                                    .child(
                                        div()
                                            .w(rems(3.5))
                                            .flex_none()
                                            .text_right()
                                            .text_sm()
                                            .text_color(cx.theme().muted_foreground)
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(cx.theme().mono_font_size)
                                            .child(start(suggestion.cumulative_hours)),
                                    ),
                            ),
                    )
                    // Where the ticket lives, and the weight: this line spans
                    // the whole row, so the bucket and the tags keep their room
                    // in a pane dragged narrow — the tags wrap onto their own
                    // line there instead of painting over the numbers
                    // (spec 08 §Layout & balance: "content never clipped ...
                    // at the minimum").
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap(rems(space::GROUP_GAP))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w_64()
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(bucket),
                            )
                            .when_some(
                                self.projects.get(&suggestion.issue_id).cloned(),
                                |this, project| {
                                    this.child(crate::views::project_tag(
                                        "suggestion-project",
                                        &suggestion.identifier,
                                        &project,
                                    ))
                                },
                            )
                            .children(row.tags.iter().map(|tag| tag.element().into_any_element()))
                            // The weight sits at the row's trailing edge, under
                            // the start it adds up into. Its lane is as wide as
                            // the figure, so the tags beside it never run under
                            // it; when the pane is at its minimum it is the lane
                            // that wraps onto a line of its own.
                            .child(
                                div().flex_1().min_w(rems(5.)).h_flex().justify_end().child(
                                    div()
                                        .w_20()
                                        .flex_none()
                                        .text_right()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .child(format!("w {:.1}", suggestion.weight)),
                                ),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The empty state of spec 08: why nothing is schedulable.
    fn render_empty(&self, unschedulable: Unschedulable, cx: &Context<Self>) -> AnyElement {
        let detail = match unschedulable {
            Unschedulable::NothingPlaced => {
                "No work sequence is placed in a bucket yet. Place a sequence in a bucket to see what to work on next.".to_owned()
            }
            Unschedulable::AllIdle => {
                "Every placed sequence is idle: none of them has an open issue to work on. A sequence becomes schedulable again when one of its issues is actionable.".to_owned()
            }
            Unschedulable::AllKilled => {
                "Every placed sequence sits in a killed bucket (weight 0). Raise the weight of a bucket to bring its work back into the schedule.".to_owned()
            }
            Unschedulable::AllSnoozed => {
                "Every placed sequence is snoozed until the next working morning. Its tickets come back to the schedule on their own when the snooze ends.".to_owned()
            }
            Unschedulable::Mixed {
                idle,
                killed,
                snoozed,
            } => format!(
                "{} idle, {} in killed buckets (weight 0) and {} snoozed until the next working morning.",
                sequences(idle),
                sequences(killed),
                sequences(snoozed),
            ),
        };

        div()
            .id(EMPTY_ID)
            .test_support()
            .role(Role::Status)
            .aria_label(detail.clone())
            .v_flex()
            .items_center()
            .gap_2()
            .px_8()
            .py_12()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child("Nothing to schedule"),
            )
            .child(
                div()
                    .max_w_96()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(detail),
            )
            .into_any_element()
    }

    /// The suggestion list, with what surrounds it.
    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(error) = &self.error {
            return div()
                .p_4()
                .child(Alert::error("schedule-error", error.clone()))
                .into_any_element();
        }
        if self.rows.is_empty() {
            if self.loading {
                return div()
                    .id(LOADING_ID)
                    .test_support()
                    .p_4()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Loading suggestions…")
                    .into_any_element();
            }
            return match self.unschedulable {
                Some(unschedulable) => self.render_empty(unschedulable, cx),
                None => div().into_any_element(),
            };
        }

        let now = self.services.now();
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .v_flex()
            .gap(rems(space::BLOCK_GAP))
            .p(rems(space::BLOCK_GAP))
            // The banner describes "now": it stays while the list scrolls. The
            // work the user declared himself comes first — it is exact and
            // immediate — and the interval that just ended is the fallback
            // (spec 08 §Quick actions).
            .when_some(self.declared.clone(), |this, working| {
                this.child(Self::render_declared(&working, now, cx))
            })
            .when(self.declared.is_none(), |this| {
                this.when_some(self.working_now.clone(), |this, working| {
                    this.child(self.render_working_now(&working, now, cx))
                })
            })
            .child(
                // The rows are the scrolled element's own children, so its
                // scroll handle indexes exactly them; the themed bar is an
                // overlay beside it rather than a child of it (which would
                // shift every index by one).
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        v_flex()
                            .id(LIST_ID)
                            .role(Role::List)
                            .test_support()
                            .size_full()
                            .track_scroll(&self.list_scroll)
                            .overflow_y_scroll()
                            .children(
                                self.rows
                                    .iter()
                                    .enumerate()
                                    .map(|(index, row)| self.render_row(index, row, cx)),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .child(Scrollbar::vertical(&self.list_scroll).viewport_from_layout()),
                    ),
            )
            .into_any_element()
    }
}

impl Render for ScheduleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A window that shrank below what the panes hold gives them back the
        // room (spec 08: the top picks are collapsed in a narrow window).
        self.panes.refit(window, cx);
        let header = self.render_header(cx);
        let tune = self.render_tune(cx);
        let list = self.render_list(cx);
        let explanation = self.render_explanation(cx);
        let picks = self.render_picks_pane(window, cx);

        div()
            .id(SCHEDULE_VIEW_ID)
            .role(Role::Region)
            .test_support()
            .key_context(KEY_CONTEXT)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "up" => this.move_selection(-1, cx),
                    "down" => this.move_selection(1, cx),
                    "escape" => this.clear_selection(cx),
                    _ => {}
                }
            }))
            // The quick actions of spec 08: the same commands as the
            // explanation panel's buttons.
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
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
            .v_flex()
            .child(div().flex_none().v_flex().child(header).child(tune))
            .child(
                // The page's three panes: the top picks, the suggestion list
                // and the explanation of the selected one (spec 08 §Layout &
                // balance). The list is the primary pane, so it takes what is
                // left of the window.
                self.panes.group(
                    PANES_ID,
                    vec![
                        self.panes.panel(0, window).child(picks),
                        self.panes.panel(1, window).child(list),
                        self.panes.panel(2, window).child(explanation),
                    ],
                ),
            )
    }
}

/// Key context of the Scheduling tab.
const KEY_CONTEXT: &str = "Schedule";

/// Bind the tab's shortcuts: the quick actions every page shares
/// (`docs/spec/08-ui.md` §Quick actions).
pub fn bind_keys(cx: &mut gpui_kit::App) {
    quick_actions::bind_keys(cx, KEY_CONTEXT);
}

/// The three panes of the page (spec 08 §Layout & balance).
///
/// The suggestion list is the primary pane: it is what the page is read for, so
/// it takes what is left of the window. The top picks open at [`PICKS_WIDTH`]
/// and the explanation at 22 rem — a comfortable reading width for the weight
/// breakdown — and both keep it when the window grows.
///
/// The top picks are collapsible (spec 08): below [`PICKS_COLUMN_FROM`] they
/// open as their rail, and a rail keeps the button that opens them where the
/// window can hold the three panes.
///
/// The list's own minimum is the width one of its rows needs to still name its
/// ticket ([`LIST_MIN_REMS`]): at the smallest window the shell allows the
/// three panes do not all fit at a comfortable width, and it is the explanation
/// that gives its room to the list rather than the other way round — a row
/// reading `…` instead of a title is not a suggestion anyone can act on.
pub fn schedule_panes() -> Vec<Pane> {
    vec![
        Pane::new(
            "picks",
            Opening::Collapsible {
                from: PICKS_COLUMN_FROM,
                collapsed: PICKS_RAIL,
                cards: PICKS_CARDS_FROM,
                open: PICKS_WIDTH,
            },
        )
        .min(PICKS_RAIL)
        .max(20.)
        .keep(),
        Pane::new("list", Opening::Rest).min(LIST_MIN_REMS).max(70.),
        Pane::new("explain", 22.)
            .min(EXPLAIN_MIN_REMS)
            .max(34.)
            .keep(),
    ]
}

/// The narrowest the suggestion list may be dragged to, in rem: the rank, the
/// identifier, the slice and the accumulated start of a row take ~15 rem, and
/// its title needs the rest to be a title at all. Together with
/// [`PICKS_RAIL`] and [`EXPLAIN_MIN_REMS`] it is what the three panes need at
/// the smallest window the shell allows (960 px less the sidebar).
const LIST_MIN_REMS: f32 = 26.;

/// The narrowest the explanation may be dragged to, in rem: its terms are
/// label-and-value rows, which wrap long before they overflow.
const EXPLAIN_MIN_REMS: f32 = 15.5;

/// The window width from which the top picks open as a column instead of their
/// rail (spec 08: "collapsed by default below ~1240 px instead of
/// disappearing").
///
/// The column takes its width from rows that already spend ~350px on their
/// rank, identifier and numbers; below this the rows would lose more of their
/// titles than the picks are worth, and at the window's minimum size they would
/// be cut off outright.
const PICKS_COLUMN_FROM: f32 = 1240.;

/// The width of the top picks as a rail, in rem: the collapsed pane
/// (spec 08: "a collapsed pane keeps a slim rail to reopen it").
const PICKS_RAIL: f32 = 2.5;

/// The index of the top picks among the page's panes ([`schedule_panes`]): the
/// pane the rail's button collapses and opens.
pub(super) const PICKS_PANE: usize = 0;

/// The width the top picks open with, in rem.
const PICKS_WIDTH: f32 = 12.5;

/// The width from which the top picks show their cards instead of the rail, in
/// rem: below it a card has no room for a strategy name and a ticket title, so
/// the pane stays the rail a drag can pull open.
const PICKS_CARDS_FROM: f32 = 10.;

/// The items of the strategy control: the presets of `docs/spec/04` §Strategies.
fn strategy_items() -> Vec<&'static str> {
    StrategyPreset::ALL
        .iter()
        .map(|preset| preset.label())
        .collect()
}

/// The index of the preset `params` match, or `None` for "Custom".
fn strategy_index(params: &StrategyParams) -> Option<IndexPath> {
    StrategyPreset::detect(params).map(|preset| IndexPath::new(preset_index(preset)))
}

/// The position of `preset` in the strategy control.
fn preset_index(preset: StrategyPreset) -> usize {
    StrategyPreset::ALL
        .iter()
        .position(|candidate| *candidate == preset)
        .expect("StrategyPreset::ALL lists every preset")
}

/// The preset a strategy control label names.
fn preset_of(label: &str) -> Option<StrategyPreset> {
    StrategyPreset::ALL
        .into_iter()
        .find(|preset| preset.label() == label)
}

/// The display rows of a suggestion list.
fn rows_of(suggestions: Vec<Suggestion>) -> Vec<Row> {
    let mut seen: HashSet<String> = HashSet::new();
    suggestions
        .into_iter()
        .map(|suggestion| {
            let continuation = !seen.insert(suggestion.issue_id.clone());
            let tags = tags_of(&suggestion.reasons);
            Row {
                suggestion,
                continuation,
                tags,
            }
        })
        .collect()
}

/// The reason tags of a row, without the redundant one: a ticket served from the
/// *Hard deadlines* super bucket carries that tag *instead of* its own hard
/// deadline's (spec 08, spec 04 §Hard deadlines are guarantees) — the second
/// says nothing the first does not.
fn tags_of(reasons: &[String]) -> Vec<ReasonTag> {
    let tags: Vec<ReasonTag> = reasons
        .iter()
        .filter_map(|reason| ReasonTag::of(reason))
        .collect();
    match tags.contains(&ReasonTag::HardDeadlines) {
        true => tags
            .into_iter()
            .filter(|tag| *tag != ReasonTag::HardDeadline)
            .collect(),
        false => tags,
    }
}

/// The bucket breadcrumb of a suggestion, with the implicit root named.
fn bucket_path(suggestion: &Suggestion) -> String {
    match suggestion.bucket_path.is_empty() {
        true => "Root".to_owned(),
        false => suggestion.bucket_path.join(" / "),
    }
}

/// `3 min ago`, `1 min ago`, `just now`.
fn ended_ago(minutes: i64) -> String {
    match minutes {
        0 => "just now".to_owned(),
        1 => "1 min ago".to_owned(),
        minutes => format!("{minutes} min ago"),
    }
}

/// `3 min`, `1 min`, `just now`: the same span inside a sentence.
fn minutes_ago(minutes: i64) -> String {
    match minutes {
        0 => "just now".to_owned(),
        1 => "1 min".to_owned(),
        minutes => format!("{minutes} min"),
    }
}

/// A logged duration: minutes below an hour, hours above (`45 min`, `2.5h`).
fn logged(minutes: i64) -> String {
    match minutes < 60 {
        true => format!("{minutes} min"),
        false => hours(minutes as f64 / 60.0),
    }
}

/// `1 sequence` / `3 sequences`.
fn sequences(count: usize) -> String {
    match count {
        1 => "1 sequence is".to_owned(),
        count => format!("{count} sequences are"),
    }
}

/// Load the persisted parameters and the suggestions they produce.
///
/// `params` is `None` on the first load, where the tab starts from what the
/// database holds.
async fn load(
    services: &Services,
    params: Option<StrategyParams>,
) -> Result<(StrategyParams, Scheduling)> {
    let db = services.database().clone();
    let settings = services.settings();
    let now = services.now();

    services
        .spawn(async move {
            let params = match params {
                Some(params) => params,
                None => persisted_params(&db, &settings).await?,
            };
            let scheduling = data::scheduling(&db, &settings, &params, now).await?;
            Ok((params, scheduling))
        })
        .await
        .context("the scheduling load task stopped")?
}

/// The parameters the tab opens on: what this page last tuned
/// (`setting["schedule.params"]`), or the default strategy of the settings
/// (spec 12 §2: "the strategy a page opens on").
async fn persisted_params(db: &DatabaseConnection, settings: &Settings) -> Result<StrategyParams> {
    let tuned = repo::settings::get::<StrategyParams>(db, PARAMS_SETTING)
        .await
        .with_context(|| format!("setting {PARAMS_SETTING} is not readable"))?;
    Ok(match tuned {
        Some(params) => params,
        None => settings.default_strategy()?.params(),
    })
}

impl QuickHost for ScheduleView {
    fn services(&self) -> &Services {
        &self.services
    }

    fn quick_issue(&self) -> Option<QuickIssue> {
        let row = self.selected_row()?;
        self.quick.get(&row.suggestion.issue_id).cloned()
    }

    fn due_date_picker(&self) -> &Entity<DatePickerState> {
        &self.due_date
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// A suggestion of the demo shape, for the display-row rules.
    fn suggestion(rank: usize, identifier: &str) -> Suggestion {
        Suggestion {
            rank,
            issue_id: identifier.to_owned(),
            identifier: identifier.to_owned(),
            title: "title".to_owned(),
            sequence_root_id: identifier.to_owned(),
            bucket_path: Vec::new(),
            bucket_weights: Vec::new(),
            slice_hours: 1.0,
            cumulative_hours: 0.0,
            weight: 1.0,
            priority_factor: 1.0,
            urgency: 1.0,
            size_factor: 1.0,
            deadline_math: Vec::new(),
            initial_surplus: 0.0,
            reasons: vec!["Priority: Urgent".to_owned()],
        }
    }

    #[test]
    fn the_strategy_control_round_trips_every_preset() {
        assert_eq!(strategy_items().len(), StrategyPreset::ALL.len());
        for preset in StrategyPreset::ALL {
            assert_eq!(preset_of(preset.label()), Some(preset));
        }
        assert_eq!(preset_of(CUSTOM_STRATEGY), None);
    }

    #[test]
    fn the_strategy_control_shows_the_preset_the_parameters_are() {
        for preset in StrategyPreset::ALL {
            let index = strategy_index(&preset.params()).expect("a preset index");
            assert_eq!(preset_index(preset), index.row);
        }
        let custom = StrategyParams {
            alpha: 1.23,
            ..StrategyParams::default()
        };
        assert_eq!(strategy_index(&custom), None, "a tuned copy reads Custom");
    }

    /// A row served from the super bucket is not tagged with its own hard
    /// deadline on top of the bucket's tag.
    #[test]
    fn the_super_bucket_tag_replaces_the_hard_deadline_one() {
        let promoted = tags_of(&[
            "In Hard deadlines: needs 2.9h (p90) of 12.8 focus hours left — the normal plan completes it at +14.9h"
                .to_owned(),
            "Hard deadline in 12.8 focus hours (needs 3h)".to_owned(),
            "Priority: High".to_owned(),
        ]);
        assert_eq!(
            promoted,
            [ReasonTag::HardDeadlines, ReasonTag::Priority("High")]
        );

        // On track: the deadline's own tag stays.
        let on_track = tags_of(&[
            "Hard deadline in 40.0 focus hours (needs 2h)".to_owned(),
            "Priority: High".to_owned(),
        ]);
        assert_eq!(
            on_track,
            [ReasonTag::HardDeadline, ReasonTag::Priority("High")]
        );
    }

    #[test]
    fn a_repeated_ticket_is_marked_as_a_continuation() {
        let rows = rows_of(vec![
            suggestion(1, "LOG-22"),
            suggestion(2, "LOG-23"),
            suggestion(3, "LOG-22"),
        ]);

        assert_eq!(
            rows.iter().map(|row| row.continuation).collect::<Vec<_>>(),
            [false, false, true]
        );
        assert_eq!(rows[0].tags, [ReasonTag::Priority("Urgent")]);

        // The selection identifies one row: the continuation of the same
        // ticket is neither highlighted nor explained with it.
        let selected = Selection::of(&rows[0]);
        assert!(selected.matches(&rows[0]), "the row keeps its selection");
        assert!(!selected.matches(&rows[2]), "a continuation is its own row");
        assert!(!selected.matches(&rows[1]), "another ticket does not match");
        assert!(Selection::of(&rows[2]).matches(&rows[2]));
    }

    #[test]
    fn minutes_and_counts_read_naturally() {
        assert_eq!(minutes_ago(0), "just now");
        assert_eq!(minutes_ago(1), "1 min");
        assert_eq!(minutes_ago(9), "9 min");
        assert_eq!(sequences(1), "1 sequence is");
        assert_eq!(sequences(3), "3 sequences are");
        assert_eq!(logged(45), "45 min");
        assert_eq!(logged(150), "2.5h");
    }

    /// The page opens on the strategy the settings name, until the page itself
    /// has parameters to show (spec 12 §2: `default_strategy` is "the strategy
    /// a page opens on").
    #[tokio::test]
    async fn the_default_strategy_is_what_the_page_opens_on() {
        let db = autosched_db::testing::memory_db().await;
        let mut settings = Settings::default();

        assert_eq!(
            persisted_params(&db, &settings).await.unwrap(),
            autosched_core::schedule::StrategyPreset::Balanced.params()
        );

        settings.scheduling.default_strategy = autosched_core::schedule::StrategyPreset::QuickWins
            .label()
            .to_owned();
        assert_eq!(
            persisted_params(&db, &settings).await.unwrap(),
            autosched_core::schedule::StrategyPreset::QuickWins.params()
        );

        // What this page tuned is what it shows again.
        let tuned = StrategyParams {
            alpha: 1.234,
            ..StrategyParams::default()
        };
        repo::settings::set(&db, PARAMS_SETTING, &tuned)
            .await
            .expect("the parameters are stored");
        assert_eq!(persisted_params(&db, &settings).await.unwrap(), tuned);
    }

    /// The parameters a database saved before the hard-deadline rules exist
    /// load with the defaults of those rules (spec 04 §Strategies): the new
    /// keys are simply missing from the stored JSON.
    #[tokio::test]
    async fn saved_parameters_without_the_new_keys_load_with_their_defaults() {
        let db = autosched_db::testing::memory_db().await;
        let settings = Settings::default();
        repo::settings::set_raw(
            &db,
            PARAMS_SETTING,
            r#"{"alpha":0.5,"beta":2.0,"gamma":0.3,"rho":1.0,"delta":0.0,
                "max_slice_hours":3.0,"half_life_days":7.0,"lookback_days":28.0,
                "k_soft":2.0,"k_hard":3.0,"quantum_hours":2.0,"max_suggestions":25,
                "horizon_hours":40.0,"default_estimate_hours":2.0}"#,
        )
        .await
        .expect("the old parameters are stored");

        let params = persisted_params(&db, &settings).await.unwrap();
        assert_eq!(params.alpha, 0.5, "what the user had tuned is kept");
        assert_eq!(params.beta, 2.0);
        let defaults = StrategyParams::default();
        assert_eq!(params.safety, defaults.safety);
        assert_eq!(params.hard_floor_days, defaults.hard_floor_days);
        assert_eq!(params.hard_floor_urgency, defaults.hard_floor_urgency);
    }
}
