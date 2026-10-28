//! The **Mark done** / **Mark canceled** commands
//! (`docs/spec/02-linear-sync.md` §Mutations): the one Linear write of the app,
//! and the controls the pages offer it with.
//!
//! The states a command may move a ticket to are the workflow states of its
//! team that the last sync cached ([`StateCatalog`]); the write goes through
//! [`Services`] — the account's endpoint and keyring secret, the runtime and
//! the clock — so a view never builds a client and never blocks on the disk.
//! The cache is updated from Linear's own answer, every page reloads
//! (`DataChanged::Issues`), and the previous state is offered back for the same
//! window as the Triage tab's other undos.
//!
//! The controls are built here rather than in each page: Triage's details pane
//! and the Work buckets inspector offer exactly the same two commands.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use anyhow::Context as _;
use autosched_core::issue::StateType;
use autosched_db::row::{IssueRow, LinearAccountRow};
use autosched_db::{repo, settings};
use autosched_linear::WorkflowState;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, IntoElement as _, SharedString, WeakEntity, Window,
};
use sea_orm::DatabaseConnection;

use crate::services::{DataChanged, Services};

/// How long the previous state can be put back (spec 08: the undo window of the
/// Triage tab's commands).
pub const UNDO_WINDOW: Duration = Duration::from_secs(8);

/// Element id of the **Mark done** control (spec 08 §Triage).
pub const MARK_DONE_ID: &str = "mark-done";

/// Element id of the **Mark canceled** control (spec 08 §Triage).
pub const MARK_CANCELED_ID: &str = "mark-canceled";

/// The two commands of spec 02 §Mutations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseKind {
    /// A state of type `completed`.
    Done,
    /// A state of type `canceled`.
    Canceled,
}

impl CloseKind {
    /// Both commands, in the order the pages offer them.
    pub const ALL: [CloseKind; 2] = [CloseKind::Done, CloseKind::Canceled];

    /// The workflow state kind this command moves an issue to.
    pub fn state_type(self) -> StateType {
        match self {
            CloseKind::Done => StateType::Completed,
            CloseKind::Canceled => StateType::Canceled,
        }
    }

    /// The command's label, and its wording in a notification.
    pub fn label(self) -> &'static str {
        match self {
            CloseKind::Done => "Mark done",
            CloseKind::Canceled => "Mark canceled",
        }
    }

    /// The element id of the command's control (spec 08).
    pub fn id(self) -> &'static str {
        match self {
            CloseKind::Done => MARK_DONE_ID,
            CloseKind::Canceled => MARK_CANCELED_ID,
        }
    }
}

/// The workflow states the last sync cached, by Linear account and team key.
pub struct StateCatalog {
    by_team: HashMap<(i32, String), Vec<WorkflowState>>,
}

impl StateCatalog {
    /// Read the workflow states of every connected account (spec 02
    /// §Mutations): one setting per account, written by the sync.
    pub async fn load(
        db: &DatabaseConnection,
        accounts: &[LinearAccountRow],
    ) -> anyhow::Result<Self> {
        let mut by_team = HashMap::new();
        for account in accounts {
            for team in autosched_linear::team_states(db, account.id).await? {
                by_team.insert((account.id, team.key), team.states);
            }
        }
        Ok(Self { by_team })
    }

    /// The state `state_id` is, when the cache holds it.
    pub fn state(
        &self,
        account_id: i32,
        team_key: &str,
        state_id: Option<&str>,
    ) -> Option<WorkflowState> {
        let state_id = state_id?;
        self.by_team
            .get(&(account_id, team_key.to_owned()))?
            .iter()
            .find(|state| state.id == state_id)
            .cloned()
    }

    /// Everything the two commands of one issue need (spec 02 §Mutations), or
    /// `None` when there is nothing to offer: a ticket that belongs to no
    /// account, or a team whose states the sync never cached. The pages draw no
    /// command then (spec 08: nothing appears in the UI unless it works).
    ///
    /// `state_id` is the workflow state the cache says the issue is in: the
    /// states of that kind are left out (a ticket already in `Done` is not
    /// offered `Done` again) and the state itself is what an undo puts back.
    pub fn commands(
        &self,
        issue_id: &str,
        identifier: &str,
        account_id: Option<i32>,
        team_key: &str,
        state_id: Option<&str>,
    ) -> Option<CloseCommands> {
        let account_id = account_id?;
        let states = self.by_team.get(&(account_id, team_key.to_owned()))?;
        let current = self.state(account_id, team_key, state_id);

        let targets = |kind: CloseKind| -> Vec<WorkflowState> {
            states
                .iter()
                .filter(|state| {
                    state.state_type == kind.state_type().type_name()
                        && Some(state.id.as_str()) != state_id
                })
                .cloned()
                .collect()
        };
        let commands = CloseCommands {
            issue_id: issue_id.to_owned(),
            identifier: identifier.to_owned(),
            account_id,
            done: targets(CloseKind::Done),
            canceled: targets(CloseKind::Canceled),
            current,
        };
        commands.any().then_some(commands)
    }
}

/// One issue's close commands: what each of the two moves it to, in Linear's
/// own state order.
#[derive(Clone, Debug, PartialEq)]
pub struct CloseCommands {
    /// Linear UUID of the issue.
    pub issue_id: String,
    /// e.g. `KFF-129`.
    pub identifier: String,
    /// The Linear account the issue belongs to.
    pub account_id: i32,
    /// The `completed` states a "Mark done" may pick.
    pub done: Vec<WorkflowState>,
    /// The `canceled` states a "Mark canceled" may pick.
    pub canceled: Vec<WorkflowState>,
    /// The state the issue is in now, when the cache knows it: what an undo
    /// puts back.
    pub current: Option<WorkflowState>,
}

impl CloseCommands {
    /// The states of `kind`.
    pub fn targets(&self, kind: CloseKind) -> &[WorkflowState] {
        match kind {
            CloseKind::Done => &self.done,
            CloseKind::Canceled => &self.canceled,
        }
    }

    /// Whether there is anything to offer: a team whose states the sync never
    /// cached has no command (nothing fake is drawn for it).
    pub fn any(&self) -> bool {
        !self.done.is_empty() || !self.canceled.is_empty()
    }

    /// The states both commands offer, for a page that needs to know whether
    /// the ticket is already in one of them.
    pub fn state(&self, state_id: &str) -> Option<&WorkflowState> {
        self.done
            .iter()
            .chain(&self.canceled)
            .find(|state| state.id == state_id)
    }
}

/// What choosing a state does, in the page that owns the issue.
type CloseRun<V> = Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>, WorkflowState)>;

/// The controls of spec 08: one button per command, or a menu of its states
/// when the team has several of that kind.
///
/// `run` is what choosing a state does, in the page that owns the issue: the
/// two pages that offer these commands share the controls, not the command.
pub fn close_controls<V: 'static>(
    commands: &CloseCommands,
    view: WeakEntity<V>,
    run: impl Fn(&mut V, &mut Window, &mut Context<V>, WorkflowState) + 'static,
) -> Vec<AnyElement> {
    let run: CloseRun<V> = Rc::new(run);

    CloseKind::ALL
        .into_iter()
        .filter_map(|kind| {
            let targets = commands.targets(kind);
            if targets.is_empty() {
                return None;
            }
            let button = |state: &WorkflowState| {
                let weak = view.clone();
                let run = Rc::clone(&run);
                let state = state.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let run = Rc::clone(&run);
                    let _ = weak.update(cx, |this, cx| run(this, window, cx, state.clone()));
                }
            };

            // One state of that kind: the command itself says what it does.
            // Several (`Done`, `In Production`, `Merged`…): the command opens
            // the list, because "done" is not one state in every team.
            let element: AnyElement = match targets {
                [only] => Button::new(kind.id())
                    .label(kind.label())
                    .on_click(button(only))
                    .into_any_element(),
                several => {
                    let items: Vec<(WorkflowState, _)> = several
                        .iter()
                        .map(|state| (state.clone(), button(state)))
                        .collect();
                    Button::new(kind.id())
                        .label(kind.label())
                        // The caret is the affordance: the command opens a list
                        // rather than doing one thing (Design Guides
                        // §Interaction states).
                        .dropdown_caret(true)
                        .dropdown_menu(move |menu, _, _| {
                            items.iter().fold(menu, |menu, (state, run)| {
                                menu.item(
                                    PopupMenuItem::new(SharedString::from(state.name.clone()))
                                        .on_click(run.clone()),
                                )
                            })
                        })
                        .into_any_element()
                }
            };
            Some(element)
        })
        .collect()
}

/// Move an issue to `state` on the Linear account it belongs to
/// (spec 02 §Mutations).
///
/// The write runs on the app's runtime; the caller awaits the answer inside a
/// GPUI task, exactly like a database write ([`Services::spawn`]).
pub fn set_issue_state(
    services: &Services,
    account_id: i32,
    issue_id: &str,
    state_id: &str,
) -> futures::channel::oneshot::Receiver<anyhow::Result<IssueRow>> {
    let database = services.database().clone();
    let clients = services.clients();
    let secrets = services.secrets().clone();
    let now = services.now();
    let issue_id = issue_id.to_owned();
    let state_id = state_id.to_owned();

    services.spawn(async move {
        let account = repo::accounts::linear_by_id(&database, account_id)
            .await
            .with_context(|| format!("the Linear account {account_id} of this change"))?;
        let key = secrets
            .get(&settings::secret::linear(account_id))
            .await
            .with_context(|| format!("reading the API key of {}", account.name))?
            .ok_or_else(|| anyhow::anyhow!("no API key is stored for {}", account.name))?;
        let client = clients.linear(&account.base_url, &key)?;

        let row = autosched_linear::set_issue_state(
            &database, &client, account_id, &issue_id, &state_id, now,
        )
        .await
        .with_context(|| format!("moving {issue_id} to the state {state_id}"))?;
        Ok(row)
    })
}

/// Run one **Mark done** / **Mark canceled** and offer the previous state back.
///
/// The page is told to reload when the write lands, so the ticket leaves the
/// list it was in (Triage) or the sequence head advances (spec 03); a failure
/// is reported, never swallowed, and offers nothing.
pub fn close_issue<T: 'static>(
    services: &Services,
    window: &mut Window,
    cx: &mut Context<T>,
    commands: CloseCommands,
    state: WorkflowState,
) {
    let receiver = set_issue_state(services, commands.account_id, &commands.issue_id, &state.id);
    let services = services.clone();
    let identifier = commands.identifier.clone();
    let issue_id = commands.issue_id.clone();
    // The undo is offered only when the page knows the state to go back to: the
    // cache holds the issue's `state_id` only when a sync cached it.
    let previous = commands.current.clone();
    let label = state.name.clone();

    cx.spawn_in(window, async move |this, cx| {
        let failure = match receiver.await {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(format!("{error:#}")),
            Err(_) => Some("the change task was cancelled".to_owned()),
        };
        let _ = cx.update(|window, cx| match &failure {
            None => {
                // The cached row changed: every page that shows it reloads
                // (spec 08 §Shell).
                services.notify(DataChanged::Issues);
            }
            Some(error) => {
                tracing::error!(error, identifier, "a Linear state change failed");
                window.push_notification(
                    Notification::error(format!("Couldn't mark {identifier} as {label}. {error}")),
                    cx,
                );
            }
        });
        if failure.is_some() {
            return;
        }

        let Some(previous) = previous else {
            return;
        };
        let key = undo_key(&issue_id);
        // The undo puts the previous state back; a second undo would only offer
        // the state we just left.
        let mut commands = commands.clone();
        commands.current = None;

        let _ = cx.update(|window, cx| {
            window.push_notification(
                Notification::new()
                    .id1::<StateUndo>(key.clone())
                    .message(format!("{identifier} marked as {label}"))
                    .action({
                        let this = this.clone();
                        let services = services.clone();
                        let commands = commands.clone();
                        let previous = previous.clone();
                        let key = key.clone();
                        move |_: &mut Notification, _: &mut Window, _| {
                            let this = this.clone();
                            let services = services.clone();
                            let commands = commands.clone();
                            let previous = previous.clone();
                            let key = key.clone();
                            Button::new(undo_button_id(&issue_id))
                                .label("Undo")
                                .on_click(move |_, window, cx| {
                                    window.remove_notification1::<StateUndo>(key.clone(), cx);
                                    let _ = this.update(cx, |_, cx| {
                                        close_issue(
                                            &services,
                                            window,
                                            cx,
                                            commands.clone(),
                                            previous.clone(),
                                        );
                                    });
                                })
                        }
                    }),
                cx,
            );
        });

        // The offer is a window of opportunity, not a standing action: after
        // eight seconds the change simply stands (spec 08).
        cx.spawn(async move |cx| {
            cx.background_executor().timer(UNDO_WINDOW).await;
            let _ = cx.update(|window, cx| {
                window.remove_notification1::<StateUndo>(key, cx);
            });
        })
        .detach();
    })
    .detach();
}

/// Marker type of the pending close notifications (`Notification::id1`).
struct StateUndo;

/// Element id of the "Undo" button of a pending close.
pub fn undo_button_id(issue_id: &str) -> gpui_kit::ElementId {
    (
        gpui_kit::ElementId::from("undo-mark-state"),
        issue_id.to_owned(),
    )
        .into()
}

/// Notification key of a pending close.
fn undo_key(issue_id: &str) -> gpui_kit::ElementId {
    (
        gpui_kit::ElementId::from("mark-state-undo"),
        issue_id.to_owned(),
    )
        .into()
}
