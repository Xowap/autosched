//! The **quick actions** every page offers on the selected issue
//! (`docs/spec/08-ui.md` §Quick actions):
//!
//! 1. **Hard deadline** — adds or removes the configured `hard_deadline_label`
//!    in Linear, asking for a due date when the ticket has none
//!    (`docs/spec/02-linear-sync.md` §Mutations), undoable;
//! 2. **Start / Stop working** — a `manual` marker (confidence 1.0) or an `end`
//!    event appended to *this* machine's own work-report file, which the
//!    ordinary ingestion turns into the interval the user declared
//!    ([`autosched_worklog::ManualEvent`], spec 05 §1, §5);
//! 3. **Mark done** / **Mark canceled** — the commands of
//!    [`crate::issue_state`], offered by every page (spec 02 §Mutations);
//! 4. **Copy** — the identifier on `secondary-c`, a start prompt the detector
//!    recognizes on `secondary-shift-c`, both confirmed by a toast.
//!
//! All four are drawn the same way everywhere: **buttons** in the details /
//! inspector / explanation panel, the same commands in the **context menu** of
//! the page's rows, and **keyboard shortcuts** listed in the UI (a menu item
//! carries its key beside its label, a button its shortcut in its tooltip). A
//! page implements [`QuickHost`] and draws [`action_row`] and [`menu`];
//! everything under that — the writes, the undo offers, the notifications, the
//! clipboard — is shared, so the three pages cannot drift apart.

use std::rc::Rc;

use anyhow::Context as _;
use autosched_core::issue::{GraphConfig, IssueNode};
use autosched_core::worklog::ManualWork;
use autosched_core::{Snoozes, next_workday_start};
use autosched_db::row::IssueRow;
use autosched_db::{repo, settings};
use autosched_linear::WorkflowState;
use autosched_worklog::ManualEvent;
use chrono::{DateTime, NaiveDate, Utc};
use gpui_kit::base::Date as PickerDate;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::date_picker::{DatePicker, DatePickerState, DateRangePreset};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
    v_flex,
};
use gpui_kit::{
    Action, AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, ElementId,
    Entity, InteractiveElement as _, IntoElement, KeyBinding, KeyBindingContextPredicate,
    ParentElement as _, SharedString, Styled as _, WeakEntity, Window, div, rems,
};
use sea_orm::DatabaseConnection;

use crate::data::TicketFacts;
use crate::issue_state::{self, CloseCommands, CloseKind};
use crate::services::{DataChanged, Services};
use crate::shell::{space, undo::offer_undo};

/// Element id of the **Hard deadline** control.
pub const HARD_DEADLINE_ID: &str = "quick-hard-deadline";

/// Element id of the **Start working** / **Stop working** control.
pub const WORKING_ID: &str = "quick-working";

/// Element id of the **Snooze** / **Unsnooze** control.
pub const SNOOZE_ID: &str = "quick-snooze";

/// Element id of the **Copy identifier** control.
pub const COPY_IDENTIFIER_ID: &str = "quick-copy-identifier";

/// Element id of the **Copy start prompt** control.
pub const COPY_PROMPT_ID: &str = "quick-copy-prompt";

/// Element id of the date picker of the due-date dialog.
pub const DUE_DATE_ID: &str = "quick-due-date";

/// Element id of the row tag that says a ticket is being worked on now.
pub fn working_tag_id(identifier: &str) -> ElementId {
    (ElementId::from("working-tag"), identifier.to_owned()).into()
}

/// Element id of the row tag that says a ticket is snoozed.
pub fn snoozed_tag_id(identifier: &str) -> ElementId {
    (ElementId::from("snoozed-tag"), identifier.to_owned()).into()
}

gpui_kit::actions!(
    autosched_quick_actions,
    [
        CopyIdentifier,
        CopyStartPrompt,
        ToggleHardDeadline,
        ToggleWorking,
        ToggleSnooze,
        MarkDone,
        MarkCanceled
    ]
);

/// Every quick action of spec 08, in the order the pages offer them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickAction {
    /// Add or remove the hard-deadline label (spec 02 §Mutations).
    HardDeadline,
    /// Start or stop the manual work marker (spec 05 §1).
    Working,
    /// Snooze the ticket until the next working morning, or end its snooze
    /// (spec 03 §Snoozed tickets).
    Snooze,
    /// **Mark done** (spec 02 §Mutations).
    Done,
    /// **Mark canceled** (spec 02 §Mutations).
    Canceled,
    /// Copy the identifier.
    CopyIdentifier,
    /// Copy the start prompt.
    CopyStartPrompt,
}

impl QuickAction {
    /// Every action, in the order the pages offer them.
    pub const ALL: [QuickAction; 7] = [
        QuickAction::HardDeadline,
        QuickAction::Working,
        QuickAction::Snooze,
        QuickAction::Done,
        QuickAction::Canceled,
        QuickAction::CopyIdentifier,
        QuickAction::CopyStartPrompt,
    ];

    /// The action a button click or a menu item dispatches. The handlers on each
    /// page run the same [`QuickCommand`], so a click and its shortcut cannot
    /// behave differently.
    pub fn action(self) -> Box<dyn Action> {
        match self {
            QuickAction::HardDeadline => Box::new(ToggleHardDeadline),
            QuickAction::Working => Box::new(ToggleWorking),
            QuickAction::Snooze => Box::new(ToggleSnooze),
            QuickAction::Done => Box::new(MarkDone),
            QuickAction::Canceled => Box::new(MarkCanceled),
            QuickAction::CopyIdentifier => Box::new(CopyIdentifier),
            QuickAction::CopyStartPrompt => Box::new(CopyStartPrompt),
        }
    }

    /// The keystroke that dispatches it (spec 08: the shortcuts are listed in
    /// the UI, so they are defined once, next to the commands).
    pub fn shortcut(self) -> &'static str {
        match self {
            QuickAction::HardDeadline => "h",
            QuickAction::Working => "s",
            QuickAction::Snooze => "z",
            QuickAction::Done => "e",
            QuickAction::Canceled => "x",
            QuickAction::CopyIdentifier => "secondary-c",
            QuickAction::CopyStartPrompt => "secondary-shift-c",
        }
    }
}

impl From<CloseKind> for QuickAction {
    fn from(kind: CloseKind) -> Self {
        match kind {
            CloseKind::Done => QuickAction::Done,
            CloseKind::Canceled => QuickAction::Canceled,
        }
    }
}

/// Bind the quick actions' shortcuts to a page's key context.
///
/// The single-letter keys do not fire while a text field of the page holds the
/// keyboard (`Triage && !(Input || NumberInput)`): typing a bucket's name must
/// not start work on a ticket or close one. `secondary-c` carries the same
/// exclusion, because copying out of a field is that field's business.
pub fn bind_keys(cx: &mut App, context: &str) {
    let predicate =
        KeyBindingContextPredicate::parse(&format!("{context} && !(Input || NumberInput)"))
            .expect("the quick-action key predicate parses");

    let bindings = QuickAction::ALL
        .into_iter()
        .map(|action| {
            KeyBinding::load(
                action.shortcut(),
                action.action(),
                Some(Rc::new(predicate.clone())),
                false,
                None,
                cx,
            )
            .expect("the quick-action shortcuts are valid keystrokes")
        })
        .collect::<Vec<_>>();

    cx.bind_keys(bindings);
}

/// What `machine` is working on now, read from its stored manual events.
///
/// The manual session holds a handful of rows — one marker per Start, one `end`
/// per Stop — so this asks for those and nothing else, however large the
/// history is. A machine the Settings never named has no manual session at all:
/// the **Start working** command says so instead of writing into somebody
/// else's tree.
pub async fn working_now(
    db: &DatabaseConnection,
    machine: &str,
) -> anyhow::Result<Option<ManualWork>> {
    let machine = machine.trim();
    if machine.is_empty() {
        return Ok(None);
    }
    let events = repo::worklog::manual_events(db, machine).await?;
    Ok(autosched_core::worklog::current_manual(&events, machine))
}

/// The issue the quick actions act on: everything the four commands need.
#[derive(Clone, Debug, PartialEq)]
pub struct QuickIssue {
    /// Linear UUID.
    pub issue_id: String,
    /// Human readable identifier, e.g. `KFF-129`.
    pub identifier: String,
    /// Title, for the start prompt.
    pub title: String,
    /// Linear URL, for the start prompt.
    pub url: String,
    /// The Linear account the ticket belongs to (spec 13); `None` for a row
    /// cached before accounts existed, which no command can write to.
    pub account_id: Option<i32>,
    /// Team key, for the hard-deadline label lookup (spec 02 §Mutations).
    pub team_key: String,
    /// Linear UUID of the workflow state the ticket is in.
    pub state_id: Option<String>,
    /// Its due date, when it has one.
    pub due_date: Option<NaiveDate>,
    /// Whether it carries the configured hard-deadline label right now.
    pub hard_deadline: bool,
    /// The work this machine declared on it and has not stopped, when there is
    /// one (spec 08 §Quick actions: the row tag and the status panel).
    pub working: Option<ManualWork>,
    /// When its snooze ends, while it is snoozed (spec 03 §Snoozed tickets);
    /// `None` when it is work today.
    pub snoozed_until: Option<DateTime<Utc>>,
    /// **Mark done** / **Mark canceled** (spec 02 §Mutations); `None` when the
    /// sync never cached the ticket's team states, and the commands are not
    /// drawn then.
    pub close: Option<CloseCommands>,
}

impl QuickIssue {
    /// The quick actions of one cached issue, from the page's own model.
    pub fn new(node: &IssueNode, facts: &TicketFacts, config: &GraphConfig) -> Self {
        Self {
            issue_id: node.id.clone(),
            identifier: node.identifier.clone(),
            title: node.title.clone(),
            url: node.url.clone(),
            account_id: Some(facts.account_id),
            team_key: facts.team_key.clone(),
            state_id: facts.state_id.clone(),
            due_date: node.due_date,
            hard_deadline: has_hard_deadline(node, config),
            working: None,
            snoozed_until: None,
            close: None,
        }
    }

    /// The quick actions of a cached row, for the callers that hold rows rather
    /// than the issue graph.
    pub fn of_row(row: &IssueRow, config: &GraphConfig) -> Self {
        Self {
            issue_id: row.id.clone(),
            identifier: row.identifier.clone(),
            title: row.title.clone(),
            url: row.url.clone(),
            account_id: row.account_id,
            team_key: row.team_key.clone(),
            state_id: row.state_id.clone(),
            due_date: row.due_date,
            hard_deadline: labels_of(row)
                .iter()
                .any(|label| config.is_hard_deadline_label(label)),
            working: None,
            snoozed_until: None,
            close: None,
        }
    }

    /// The same issue, with the close commands the page's catalogue offers.
    pub fn with_close(mut self, close: Option<CloseCommands>) -> Self {
        self.close = close;
        self
    }

    /// The same issue, carrying the work this machine declared on it.
    pub fn with_working(mut self, working: Option<&ManualWork>) -> Self {
        self.working = working
            .filter(|work| work.ticket == self.identifier)
            .cloned();
        self
    }

    /// The same issue, carrying the snooze that is in force on it (spec 03
    /// §Snoozed tickets): the end the tag shows and the button ends.
    pub fn with_snooze(mut self, snoozed: &Snoozes) -> Self {
        self.snoozed_until = snoozed.until(&self.issue_id);
        self
    }

    /// Whether the ticket is snoozed right now.
    pub fn is_snoozed(&self) -> bool {
        self.snoozed_until.is_some()
    }

    /// The state a **Mark done** / **Mark canceled** shortcut moves the ticket
    /// to: the first of the team's states of that kind, in Linear's own order.
    ///
    /// A team with several states of a kind (Done, In Production, Merged…) makes
    /// the button a menu (spec 02 §Mutations); the shortcut has no way to ask
    /// which, so it takes Linear's first one, which is "Done" for every team
    /// that has one.
    pub fn first_target(&self, kind: CloseKind) -> Option<WorkflowState> {
        let commands = self.close.as_ref()?;
        match kind {
            CloseKind::Done => commands.done.first(),
            CloseKind::Canceled => commands.canceled.first(),
        }
        .cloned()
    }
}

/// Whether `node` carries the configured hard-deadline label
/// (`docs/spec/00-overview.md` §Glossary: case-insensitive).
fn has_hard_deadline(node: &IssueNode, config: &GraphConfig) -> bool {
    node.labels
        .iter()
        .any(|label| config.is_hard_deadline_label(label))
}

/// The label names of a cached row (`labels_json`, spec 01).
///
/// A row whose column does not parse is a bug in the cache, not a ticket
/// without labels: the commands must not guess whether it carries the deadline
/// label.
fn labels_of(row: &IssueRow) -> Vec<String> {
    serde_json::from_str(&row.labels_json).unwrap_or_else(|error| {
        panic!(
            "issue {}: labels_json is not a JSON array: {error}",
            row.identifier
        )
    })
}

/// One quick-action command, with what the page had to resolve before it can
/// run (the due date its picker returned).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickCommand {
    /// Toggle the hard-deadline label; `due` is the date the page's picker
    /// returned, `None` while the ticket already has one (it keeps it).
    HardDeadline {
        /// The due date to send with the label, when the user picked one.
        due: Option<NaiveDate>,
    },
    /// Start or stop the manual work marker (spec 05 §1).
    Working,
    /// Snooze until the next working morning, or end the snooze.
    Snooze,
    /// **Mark done** / **Mark canceled** (spec 02 §Mutations).
    Close(CloseKind),
    /// Copy the identifier on the clipboard.
    CopyIdentifier,
    /// Copy the start prompt on the clipboard.
    CopyStartPrompt,
}

/// What a page must provide for the shared commands to run on its selection.
pub trait QuickHost: Sized + 'static {
    /// The services the commands run on (the injected ones, never a global).
    fn services(&self) -> &Services;

    /// The issue the commands act on, or `None` when nothing is selected.
    fn quick_issue(&self) -> Option<QuickIssue>;

    /// The component state the due-date dialog edits: the view owns it, like
    /// every other state (spec 08 §Async & state rules).
    fn due_date_picker(&self) -> &Entity<DatePickerState>;

    /// Ask for the due date a hard deadline needs (spec 08 §Quick actions).
    fn ask_due_date(&mut self, issue: QuickIssue, window: &mut Window, cx: &mut Context<Self>) {
        let services = self.services().clone();
        let picker = self.due_date_picker().clone();
        // The picker is the page's own and outlives one dialog, so it is
        // emptied first: the date of a previous hard deadline must not be
        // offered back as a plausible answer (spec 08 §Quick actions: the user
        // picks the day).
        picker.update(cx, |picker, cx| {
            picker.set_date(PickerDate::Single(None), window, cx);
        });
        ask_due_date(cx.weak_entity(), picker, services, issue, window, cx);
    }
}

/// The component state of the due-date dialog: a picker that starts empty, so
/// the date is the user's choice and never a guess.
pub fn due_date_picker(window: &mut Window, cx: &mut App) -> Entity<DatePickerState> {
    cx.new(|cx| DatePickerState::new(window, cx).date_format("%d %b %Y"))
}

/// What the picker holds, as the `YYYY-MM-DD` Linear takes.
fn picked_date(picker: &Entity<DatePickerState>, cx: &App) -> Option<NaiveDate> {
    match picker.read(cx).date() {
        PickerDate::Single(date) => date,
        PickerDate::Range(date, _) => date,
    }
}

/// Today, in the time zone the settings configure (the day a due date means to
/// the user).
fn today(services: &Services) -> NaiveDate {
    let settings = services.settings();
    let tz = crate::views::timezone(&settings);
    services.now().with_timezone(&tz).date_naive()
}

/// The dialog that asks for the due date of a hard deadline.
///
/// Linear makes `dueDate` a strict constraint for a ticket carrying the label
/// (spec 00 §Glossary): setting the label without a date would create a hard
/// deadline nothing can be measured against, so the toggle asks for one.
fn ask_due_date<H: QuickHost>(
    view: WeakEntity<H>,
    picker: Entity<DatePickerState>,
    services: Services,
    issue: QuickIssue,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let presets = due_date_presets(today(&services));
    let for_ok = (view, picker, issue.clone());
    let title = format!("Hard deadline for {}", issue.identifier);

    window.open_dialog(cx, move |dialog, _, cx| {
        let picker = for_ok.1.clone();
        let ok_picker = for_ok.1.clone();
        let ok_view = for_ok.0.clone();
        dialog
            .title(SharedString::from(title.clone()))
            .child(
                v_flex()
                    .gap(rems(space::GROUP_GAP))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("This ticket has no due date: pick the day it is due."),
                    )
                    .child(
                        div()
                            .id(DUE_DATE_ID)
                            .test_support()
                            .child(DatePicker::new(&picker).presets(presets.clone())),
                    ),
            )
            // The footer is this dialog's own: the confirm button is what runs
            // the command, and it refuses to when no date is picked — a hard
            // deadline without one is not a deadline (spec 00 §Glossary).
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(rems(space::GROUP_GAP))
                    .child(
                        Button::new("quick-due-date-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("quick-due-date-ok")
                            .primary()
                            .label("Set deadline")
                            .on_click(move |_, window, cx| {
                                let Some(due) = picked_date(&ok_picker, cx) else {
                                    window.push_notification(
                                        Notification::warning("Pick a due date, or cancel."),
                                        cx,
                                    );
                                    return;
                                };
                                let _ = ok_view.update(cx, |host, cx| {
                                    run(
                                        host,
                                        QuickCommand::HardDeadline { due: Some(due) },
                                        window,
                                        cx,
                                    );
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

/// The presets the due-date dialog offers: a click and the date is set.
fn due_date_presets(today: NaiveDate) -> Vec<DateRangePreset> {
    vec![
        DateRangePreset::single("Today", today),
        DateRangePreset::single("In a week", today + chrono::Duration::days(7)),
    ]
}

/// Run one quick action on the host's selected issue.
///
/// The one entry point of every path: the button, the context-menu item and the
/// keyboard shortcut all end here, so a page cannot make a command mean
/// something else.
pub fn run<H: QuickHost>(
    host: &mut H,
    command: QuickCommand,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let Some(issue) = host.quick_issue() else {
        return;
    };
    let services = host.services().clone();

    match command {
        QuickCommand::HardDeadline { due } => {
            if !issue.hard_deadline && issue.due_date.is_none() && due.is_none() {
                host.ask_due_date(issue, window, cx);
                return;
            }
            write_hard_deadline::<H>(&services, &issue, due, window, cx);
        }
        QuickCommand::Working => set_working::<H>(&services, &issue, window, cx),
        QuickCommand::Snooze => toggle_snooze::<H>(&services, &issue, window, cx),
        QuickCommand::Close(kind) => {
            let Some(commands) = issue.close.clone() else {
                return;
            };
            let Some(state) = issue.first_target(kind) else {
                return;
            };
            issue_state::close_issue(&services, window, cx, commands, state);
        }
        QuickCommand::CopyIdentifier => copy_identifier(&issue, window, cx),
        QuickCommand::CopyStartPrompt => copy_start_prompt(&issue, window, cx),
    }
}

/// The row of quick-action buttons a page draws in its details / inspector /
/// explanation panel (spec 08 §Quick actions).
///
/// `hard_deadline_label` is the label the Settings configure: the toggle names
/// it in its tooltip, so the user sees which label a click will write.
pub fn action_row<H: QuickHost>(
    issue: &QuickIssue,
    hard_deadline_label: &str,
    view: WeakEntity<H>,
) -> AnyElement {
    h_flex()
        .id("quick-actions")
        .w_full()
        .flex_wrap()
        .gap(rems(space::GROUP_GAP))
        .children(controls(issue, hard_deadline_label, view))
        .into_any_element()
}

/// The controls themselves, in reading order.
fn controls<H: QuickHost>(
    issue: &QuickIssue,
    hard_deadline_label: &str,
    view: WeakEntity<H>,
) -> Vec<AnyElement> {
    let mut out: Vec<AnyElement> = Vec::new();

    // The Hard deadline toggle shows its state (`toggled`) rather than changing
    // its label: the label names the setting, the state says whether the ticket
    // carries it (Design Guides §Interaction states).
    out.push(
        action_button(
            HARD_DEADLINE_ID,
            "Hard deadline",
            shortcut_hint(hard_deadline_label, QuickAction::HardDeadline),
            issue.hard_deadline,
            QuickCommand::HardDeadline { due: None },
            view.clone(),
        )
        .into_any_element(),
    );

    // **Start working** / **Stop working** says what the click will do
    // (spec 08 §Quick actions), which is the state the ticket is in.
    let working = if issue.working.is_some() {
        "Stop working"
    } else {
        "Start working"
    };
    out.push(
        action_button(
            WORKING_ID,
            working,
            shortcut_hint(working, QuickAction::Working),
            issue.working.is_some(),
            QuickCommand::Working,
            view.clone(),
        )
        .into_any_element(),
    );

    // **Snooze** / **Unsnooze** (spec 03 §Snoozed tickets): the label says
    // what the click will do, like Start / Stop working.
    let snooze = if issue.is_snoozed() {
        "Unsnooze"
    } else {
        "Snooze"
    };
    out.push(
        action_button(
            SNOOZE_ID,
            snooze,
            shortcut_hint(snooze, QuickAction::Snooze),
            issue.is_snoozed(),
            QuickCommand::Snooze,
            view.clone(),
        )
        .into_any_element(),
    );

    // The close commands are the ones of spec 02 §Mutations, drawn by
    // `issue_state` itself: a plain command when the team has one state of that
    // kind, a menu of them when it has several.
    if let Some(commands) = issue.close.clone() {
        out.extend(issue_state::close_controls(
            &commands,
            view.clone(),
            |host: &mut H, window, cx, state: WorkflowState| {
                let services = host.services().clone();
                let Some(commands) = host.quick_issue().and_then(|issue| issue.close) else {
                    return;
                };
                issue_state::close_issue(&services, window, cx, commands, state);
            },
        ));
    }

    for (id, text, action, command) in [
        (
            COPY_IDENTIFIER_ID,
            "Copy id",
            QuickAction::CopyIdentifier,
            QuickCommand::CopyIdentifier,
        ),
        (
            COPY_PROMPT_ID,
            "Copy prompt",
            QuickAction::CopyStartPrompt,
            QuickCommand::CopyStartPrompt,
        ),
    ] {
        out.push(
            action_button(
                id,
                text,
                shortcut_hint(text, action),
                false,
                command,
                view.clone(),
            )
            .ghost()
            .into_any_element(),
        );
    }

    out
}

/// The tooltip of a quick-action control: what it does and the key that runs it
/// (spec 08 §Quick actions: the shortcuts are listed in the UI, so they are
/// defined once, next to the commands).
fn shortcut_hint(text: &str, action: QuickAction) -> SharedString {
    SharedString::from(format!("{text} ({})", action.shortcut()))
}

/// One quick-action button: its click runs the shared command on the host.
///
/// A page installs the same commands as [`QuickAction`]s for its shortcuts, so
/// the keyboard and the mouse run one command (spec 08).
fn action_button<H: QuickHost>(
    id: &'static str,
    text: &str,
    tooltip: SharedString,
    toggled: bool,
    command: QuickCommand,
    view: WeakEntity<H>,
) -> Button {
    Button::new(id)
        .small()
        .toggled(toggled)
        .label(SharedString::from(text.to_owned()))
        .tooltip(tooltip)
        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let view = view.clone();
            let _ = view.update(cx, |host, cx| run(host, command, window, cx));
        })
}

/// The context menu of a row or a panel (spec 08 §Quick actions): the same
/// commands, with their keyboard shortcuts listed beside them (GPUI paints the
/// key of an action next to its menu item).
pub fn menu(menu: PopupMenu, issue: &QuickIssue) -> PopupMenu {
    let hard = if issue.hard_deadline {
        "Remove hard deadline"
    } else {
        "Hard deadline"
    };
    let working = if issue.working.is_some() {
        "Stop working"
    } else {
        "Start working"
    };
    let snooze = if issue.is_snoozed() {
        "Unsnooze"
    } else {
        "Snooze until next morning"
    };

    let mut menu = menu
        .item(
            PopupMenuItem::new(hard)
                .icon(Icon::new(IconName::Calendar))
                .checked(issue.hard_deadline)
                .action(QuickAction::HardDeadline.action()),
        )
        .item(
            PopupMenuItem::new(working)
                .icon(Icon::new(IconName::Play))
                .checked(issue.working.is_some())
                .action(QuickAction::Working.action()),
        )
        .item(
            PopupMenuItem::new(snooze)
                .icon(Icon::new(IconName::Moon))
                .checked(issue.is_snoozed())
                .action(QuickAction::Snooze.action()),
        )
        .separator();

    if issue.close.is_some() {
        for kind in CloseKind::ALL {
            if issue.first_target(kind).is_none() {
                continue;
            }
            menu = menu.item(
                PopupMenuItem::new(kind.label())
                    .icon(Icon::new(match kind {
                        CloseKind::Done => IconName::CircleCheck,
                        CloseKind::Canceled => IconName::CircleX,
                    }))
                    .action(QuickAction::from(kind).action()),
            );
        }
        menu = menu.separator();
    }

    menu.item(
        PopupMenuItem::new("Copy identifier")
            .icon(Icon::new(IconName::Copy))
            .action(QuickAction::CopyIdentifier.action()),
    )
    .item(
        PopupMenuItem::new("Copy start prompt")
            .icon(Icon::new(IconName::FileText))
            .action(QuickAction::CopyStartPrompt.action()),
    )
}

/// The hard-deadline label the settings configure (`config.scheduling`,
/// spec 12 §2) — what the toggle adds and removes.
pub fn hard_deadline_label(services: &Services) -> String {
    services.settings().graph_config().hard_deadline_label
}

/// The row tag that says a ticket is being worked on now (spec 08 §Quick
/// actions: "visible … row tag").
///
/// The identifier is not decoration: it is the tag's own [`ElementId`], so the
/// UI tests (and a screen reader) name the ticket the tag belongs to.
pub fn working_tag(identifier: &str, started: DateTime<Utc>, now: DateTime<Utc>) -> AnyElement {
    let ago = crate::shell::ago(started, now);
    // The tag itself carries no `ElementId` (a kit `Tag` is a styled chip), so
    // the ticket is named by a node of its own, like every other tag of a row
    // (`crate::views::tag_text`, spec 10 §Harness).
    Tag::success()
        .outline()
        .xsmall()
        .child(crate::views::tag_text(
            working_tag_id(identifier),
            format!("working · {ago}"),
            format!("{identifier} is being worked on now, started {ago}"),
        ))
        .into_any_element()
}

/// The local time a snooze ends, e.g. `Thu 09:00` (spec 03 §Snoozed tickets).
pub fn snooze_time(until: DateTime<Utc>, tz: chrono_tz::Tz) -> String {
    until.with_timezone(&tz).format("%a %H:%M").to_string()
}

/// The row tag that says a ticket is snoozed until a working morning
/// (spec 08 §Quick actions: "visible snoozed label").
///
/// `id` is the caller's: the same ticket's Triage row and details pane both
/// carry the label, and a screen reader (and the UI tests) must be able to name
/// which one it is.
pub fn snoozed_tag(
    id: impl Into<ElementId>,
    identifier: &str,
    until: DateTime<Utc>,
    tz: chrono_tz::Tz,
) -> AnyElement {
    let time = snooze_time(until, tz);
    Tag::info()
        .outline()
        .xsmall()
        .child(crate::views::tag_text(
            id,
            format!("snoozed until {time}"),
            format!("{identifier} is snoozed until {time}"),
        ))
        .into_any_element()
}

/// Put the identifier of `issue` on the clipboard (spec 08 §Quick actions).
fn copy_identifier<T: 'static>(issue: &QuickIssue, window: &mut Window, cx: &mut Context<T>) {
    cx.write_to_clipboard(ClipboardItem::new_string(issue.identifier.clone()));
    window.push_notification(
        Notification::success(format!("Copied {}", issue.identifier)),
        cx,
    );
}

/// The prompt **Copy start prompt** copies (spec 08 §Quick actions):
/// `Work on REMY-454 — <title>` and the Linear URL on the second line.
///
/// The shape is the detector's own R2 input — an intent verb right before the
/// identifier, the ticket named once, well under the 400 characters of R1 — so
/// pasting it into OpenCode starts work on that ticket at confidence 0.85
/// (`plugins/work-report/test/start-prompt.test.ts` holds it against the real
/// detector).
pub fn start_prompt(issue: &QuickIssue) -> String {
    format!(
        "Work on {} — {}\n{}",
        issue.identifier, issue.title, issue.url
    )
}

/// Put the start prompt of `issue` on the clipboard.
fn copy_start_prompt<T: 'static>(issue: &QuickIssue, window: &mut Window, cx: &mut Context<T>) {
    cx.write_to_clipboard(ClipboardItem::new_string(start_prompt(issue)));
    window.push_notification(
        Notification::success(format!(
            "Copied a start prompt for {}: paste it into OpenCode.",
            issue.identifier
        )),
        cx,
    );
}

/// Marker type of a pending hard-deadline notification (`Notification::id1`).
struct HardDeadlineUndo;

/// Element id of the "Undo" button of a pending hard-deadline change.
pub fn undo_button_id(issue_id: &str) -> ElementId {
    (ElementId::from("undo-hard-deadline"), issue_id.to_owned()).into()
}

/// The notification key of a pending hard-deadline change.
fn undo_key(issue_id: &str) -> ElementId {
    (ElementId::from("hard-deadline-undo"), issue_id.to_owned()).into()
}

/// Add or remove the hard-deadline label in Linear, and offer the reverse back
/// (spec 02 §Mutations, spec 08 §Quick actions).
fn write_hard_deadline<T: 'static>(
    services: &Services,
    issue: &QuickIssue,
    due: Option<NaiveDate>,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let Some(account_id) = issue.account_id else {
        window.push_notification(
            Notification::warning(format!(
                "{} belongs to no Linear account, so its label cannot be changed.",
                issue.identifier
            )),
            cx,
        );
        return;
    };

    // Turning the label on uses the date the picker returned, or the ticket's
    // own; turning it off leaves the due date alone — a soft deadline is still
    // one (spec 02 §Mutations).
    let hard = !issue.hard_deadline;
    let due = if hard { due.or(issue.due_date) } else { None };
    let label = hard_deadline_label(services);
    let identifier = issue.identifier.clone();
    let issue_id = issue.issue_id.clone();
    let team_key = issue.team_key.clone();
    let previous = issue.clone();

    let database = services.database().clone();
    let clients = services.clients();
    let secrets = services.secrets().clone();
    let now = services.now();
    let id = issue_id.clone();

    let receiver = services.spawn(async move {
        let account = repo::accounts::linear_by_id(&database, account_id)
            .await
            .with_context(|| format!("the Linear account {account_id} of this change"))?;
        let key = secrets
            .get(&settings::secret::linear(account_id))
            .await
            .with_context(|| format!("reading the API key of {}", account.name))?
            .ok_or_else(|| anyhow::anyhow!("no API key is stored for {}", account.name))?;
        let client = clients.linear(&account.base_url, &key)?;

        autosched_linear::set_hard_deadline(
            &database,
            &client,
            &autosched_linear::HardDeadline {
                account_id,
                issue_id: &id,
                team_key: &team_key,
                label_name: &label,
                hard,
                due,
            },
            now,
        )
        .await
        .with_context(|| format!("writing the hard deadline of {id}"))
    });

    let services = services.clone();
    cx.spawn_in(window, async move |this, cx| {
        let failure = match receiver.await {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(format!("{error:#}")),
            Err(_) => Some("the change task was cancelled".to_owned()),
        };
        if cx
            .update(|window, cx| match &failure {
                None => {
                    services.notify(DataChanged::Issues);
                    window.push_notification(
                        Notification::success(hard_deadline_message(&identifier, hard, due)),
                        cx,
                    );
                }
                Some(error) => {
                    tracing::error!(error, identifier, "a hard-deadline write failed");
                    window.push_notification(
                        Notification::error(format!(
                            "Couldn't change the hard deadline of {identifier}. {error}"
                        )),
                        cx,
                    );
                }
            })
            .is_err()
            || failure.is_some()
        {
            return;
        }

        // The undo puts the state the ticket was in back: the label again (with
        // the date it had) when it was removed, off when it was added.
        let mut reverted = previous.clone();
        reverted.hard_deadline = !previous.hard_deadline;
        let date = reverted.due_date;
        let message = hard_deadline_message(&identifier, hard, due);
        let _ = cx.update(|window, cx| {
            let _ = this.update(cx, |_, cx| {
                offer_undo::<T, HardDeadlineUndo>(
                    window,
                    cx,
                    undo_key(&issue_id),
                    message,
                    undo_button_id(&issue_id),
                    move |_, window, cx| {
                        write_hard_deadline(&services, &reverted, date, window, cx)
                    },
                );
            });
        });
    })
    .detach();
}

/// What a hard-deadline change says in its toast.
fn hard_deadline_message(identifier: &str, hard: bool, due: Option<NaiveDate>) -> String {
    match (hard, due) {
        (true, Some(due)) => format!("{identifier}: hard deadline set for {due}"),
        (true, None) => format!("{identifier}: hard deadline set"),
        (false, _) => format!("{identifier}: hard deadline removed"),
    }
}

/// **Snooze** / **Unsnooze** (spec 03 §Snoozed tickets, spec 08 §Quick
/// actions).
///
/// Snoozing defers the ticket until the next working morning of the settings'
/// work hours; unsnoozing ends it now. The next morning is computed here, from
/// the injected clock and the current settings, and written with the snooze so
/// the end is the same for every page.
fn toggle_snooze<T: 'static>(
    services: &Services,
    issue: &QuickIssue,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let previous = issue.snoozed_until;
    let until = if previous.is_some() {
        None
    } else {
        let schedule = match services.settings().work_schedule() {
            Ok(schedule) => schedule,
            Err(error) => {
                window.push_notification(
                    Notification::error(format!(
                        "Couldn't snooze {}: the working week in Settings is not usable. {error}",
                        issue.identifier
                    )),
                    cx,
                );
                return;
            }
        };
        match next_workday_start(services.now(), &schedule) {
            Some(until) => Some(until),
            None => {
                window.push_notification(
                    Notification::warning(
                        "Set at least one working day in Settings › Work hours to snooze a ticket: a snooze ends on the next working morning.",
                    ),
                    cx,
                );
                return;
            }
        }
    };

    write_snooze(
        services,
        &issue.issue_id,
        &issue.identifier,
        until,
        previous,
        window,
        cx,
    );
}

/// Write one snooze state and offer the other back (spec 08 §Quick actions:
/// undoable).
///
/// `desired` is the end to write (`None` = no snooze). `undo` is the state the
/// user came from; its **Undo** writes it back, and that write in turn offers
/// the state it replaced, so mixed clicks cannot leave the wrong snooze behind.
fn write_snooze<T: 'static>(
    services: &Services,
    issue_id: &str,
    identifier: &str,
    desired: Option<DateTime<Utc>>,
    undo: Option<DateTime<Utc>>,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let services = services.clone();
    let database = services.database().clone();
    let now = services.now();
    let tz = crate::views::timezone(&services.settings());
    let issue_id = issue_id.to_owned();
    let identifier = identifier.to_owned();
    let id = issue_id.clone();

    let receiver = services.spawn(async move {
        match desired {
            Some(until) => {
                repo::snoozes::snooze(&database, &id, until, now).await?;
            }
            None => {
                repo::snoozes::unsnooze(&database, &id).await?;
            }
        }
        Ok::<_, anyhow::Error>(())
    });

    let message = match desired {
        Some(until) => format!("{identifier} snoozed until {}", snooze_time(until, tz)),
        None => format!("{identifier}: snooze removed"),
    };
    let identifier_for_error = identifier.clone();
    let toast = message.clone();

    cx.spawn_in(window, async move |this, cx| {
        let failure = match receiver.await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(format!("{error:#}")),
            Err(_) => Some("the change task was cancelled".to_owned()),
        };
        if cx
            .update(|window, cx| match &failure {
                None => {
                    services.notify(DataChanged::Snoozes);
                    window.push_notification(Notification::success(toast.clone()), cx);
                }
                Some(error) => {
                    tracing::error!(
                        error,
                        identifier = identifier_for_error,
                        "a snooze write failed"
                    );
                    window.push_notification(
                        Notification::error(format!(
                            "Couldn't change the snooze of {identifier_for_error}. {error}"
                        )),
                        cx,
                    );
                }
            })
            .is_err()
            || failure.is_some()
        {
            return;
        }

        let services = services.clone();
        let view_id = issue_id.clone();
        let undo_identifier = identifier.clone();
        let undo_button = (ElementId::from("undo-snooze"), issue_id.clone()).into();
        let key = (ElementId::from("snooze-undo"), issue_id.clone()).into();
        let _ = cx.update(|window, cx| {
            let _ = this.update(cx, |_, cx| {
                offer_undo::<T, SnoozeUndo>(
                    window,
                    cx,
                    key,
                    message,
                    undo_button,
                    move |_, window, cx| {
                        write_snooze(
                            &services,
                            &view_id,
                            &undo_identifier,
                            undo,
                            desired,
                            window,
                            cx,
                        )
                    },
                );
            });
        });
    })
    .detach();
}

/// Marker type of a pending snooze notification (`Notification::id1`).
struct SnoozeUndo;

/// **Start working** / **Stop working** (spec 05 §1, spec 08 §Quick actions).
///
/// The event is appended to this machine's own live report file — the file is
/// the durable record, and the ordinary ingestion reads it back — and inserted
/// into `work_event` in the same breath, so the pages show the work in progress
/// immediately instead of waiting for the next ingestion tick. Inserting again
/// from the file writes nothing: the repository keys an event by
/// `<machine>:<id>` (spec 05 §5).
///
/// Starting on another ticket is not a second command: the new marker closes
/// the previous span of the manual session, which is how "switching issues ends
/// the previous" works in the derivation (spec 05 §6).
fn set_working<T: 'static>(
    services: &Services,
    issue: &QuickIssue,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let starting = issue.working.is_none();
    let identifier = issue.identifier.clone();
    let machine = services
        .settings()
        .work_reports
        .machine_name
        .trim()
        .to_owned();
    let data_dir = services.data_dir().to_path_buf();
    let now = services.now();
    let database = services.database().clone();
    let ticket = identifier.clone();

    let receiver = services.spawn(async move {
        if machine.is_empty() {
            anyhow::bail!("name this machine in Settings › Work reports first");
        }
        let directory = autosched_worklog::work_reports_root(&data_dir, &machine);
        let event = if starting {
            ManualEvent::start(&machine, &ticket, now)
        } else {
            ManualEvent::stop(&machine, now)
        };
        let file = event
            .append(&directory)
            .await
            .with_context(|| format!("appending a manual event to {}", directory.display()))?;
        repo::worklog::insert_events(&database, std::slice::from_ref(event.event())).await?;
        Ok::<_, anyhow::Error>(file)
    });

    let services = services.clone();
    cx.spawn_in(window, async move |_, cx| {
        let failure = match receiver.await {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(format!("{error:#}")),
            Err(_) => Some("the change task was cancelled".to_owned()),
        };
        let _ = cx.update(|window, cx| match failure {
            None => {
                // The interval and the "working now" tags come from the work
                // events: every page that shows them reloads (spec 08 §Shell).
                services.notify(DataChanged::Work);
                window.push_notification(
                    Notification::success(if starting {
                        format!("Working on {identifier}")
                    } else {
                        format!("Stopped working on {identifier}")
                    }),
                    cx,
                );
            }
            Some(error) => {
                tracing::error!(error, identifier, "a manual work marker failed");
                window.push_notification(
                    Notification::error(format!(
                        "Couldn't record the work on {identifier}. {error}"
                    )),
                    cx,
                );
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use chrono::TimeZone as _;

    fn node(identifier: &str, labels: &[&str], due: Option<NaiveDate>) -> IssueNode {
        IssueNode {
            id: format!("uuid-{identifier}"),
            identifier: identifier.to_owned(),
            title: format!("Ticket {identifier}"),
            url: format!("https://linear.app/offworld/issue/{identifier}/slug"),
            state_type: autosched_core::issue::StateType::Started,
            state_name: "In Progress".to_owned(),
            priority: 2,
            due_date: due,
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            parent_id: None,
            sub_issue_sort_order: None,
            sort_order: 1.0,
            assignee_id: None,
            creator_id: None,
            is_mine: true,
            archived: false,
            closed_at: None,
            created_at: Utc.with_ymd_and_hms(2026, 10, 1, 8, 0, 0).single().unwrap(),
        }
    }

    fn facts() -> TicketFacts {
        TicketFacts {
            account_id: 1,
            team_key: "REMY".to_owned(),
            state_id: Some("state-in-progress".to_owned()),
        }
    }

    fn quick(identifier: &str, labels: &[&str]) -> QuickIssue {
        QuickIssue::new(
            &node(identifier, labels, None),
            &facts(),
            &GraphConfig::default(),
        )
    }

    #[test]
    fn a_quick_issue_reads_the_hard_deadline_label_case_insensitively() {
        let hard = quick("REMY-454", &["hard deadline", "Bug"]);
        assert!(hard.hard_deadline);
        assert_eq!(hard.team_key, "REMY");
        assert_eq!(hard.account_id, Some(1));
        assert_eq!(hard.state_id.as_deref(), Some("state-in-progress"));

        assert!(!quick("REMY-455", &["Urgent"]).hard_deadline);
    }

    #[test]
    fn a_quick_issue_carries_the_close_commands_of_its_team() {
        let mut commands = QuickCommands::for_test();
        commands.done.clear();
        let issue = quick("REMY-454", &[]).with_close(Some(commands));
        assert!(
            issue.first_target(CloseKind::Done).is_none(),
            "a command with no state of that kind is not offered"
        );
        assert_eq!(
            issue
                .first_target(CloseKind::Canceled)
                .map(|state| state.name),
            Some("Canceled".to_owned()),
            "the shortcut takes Linear's first state of the kind"
        );
    }

    #[test]
    fn the_start_prompt_names_the_ticket_and_its_url_once() {
        assert_eq!(
            start_prompt(&quick("REMY-454", &[])),
            "Work on REMY-454 — Ticket REMY-454\nhttps://linear.app/offworld/issue/REMY-454/slug"
        );
    }

    #[test]
    fn every_action_has_a_distinct_shortcut() {
        let shortcuts: std::collections::HashSet<&str> = QuickAction::ALL
            .iter()
            .map(|action| action.shortcut())
            .collect();
        assert_eq!(shortcuts.len(), QuickAction::ALL.len());
        assert_eq!(QuickAction::CopyIdentifier.shortcut(), "secondary-c");
        assert_eq!(QuickAction::CopyStartPrompt.shortcut(), "secondary-shift-c");
    }

    #[test]
    fn the_key_predicates_of_the_pages_parse() {
        for context in ["Triage", "Buckets", "Schedule"] {
            let source = format!("{context} && !(Input || NumberInput)");
            let predicate = KeyBindingContextPredicate::parse(&source);
            assert!(predicate.is_ok(), "{source}: {predicate:?}");
        }
    }

    #[test]
    fn the_toast_of_a_hard_deadline_names_the_date_it_set() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 3).unwrap();
        assert_eq!(
            hard_deadline_message("REMY-454", true, Some(day)),
            "REMY-454: hard deadline set for 2026-11-03"
        );
        assert_eq!(
            hard_deadline_message("REMY-454", false, Some(day)),
            "REMY-454: hard deadline removed"
        );
    }

    /// The close commands of the tests: one completed and one canceled state.
    struct QuickCommands;

    impl QuickCommands {
        fn for_test() -> CloseCommands {
            CloseCommands {
                issue_id: "uuid-REMY-454".to_owned(),
                identifier: "REMY-454".to_owned(),
                account_id: 1,
                done: vec![WorkflowState {
                    id: "state-done".to_owned(),
                    name: "Done".to_owned(),
                    state_type: "completed".to_owned(),
                    position: 3.0,
                }],
                canceled: vec![WorkflowState {
                    id: "state-canceled".to_owned(),
                    name: "Canceled".to_owned(),
                    state_type: "canceled".to_owned(),
                    position: 5.0,
                }],
                current: None,
            }
        }
    }
}
