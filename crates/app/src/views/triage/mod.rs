//! The Triage tab (`docs/spec/08` §Triage, `docs/spec/03` §Triage set): every
//! work sequence of mine that is in no bucket yet, with the two commands that
//! resolve one — **Assign to bucket…** and **Discard** — and the details of the
//! selected sequence.
//!
//! The view is an `Entity<TriageView>` that owns its rows, its selection and
//! its picker state. It receives the [`Services`] of the shell through its
//! constructor and never reads global state; database work runs on the tokio
//! runtime through [`Services::spawn`] and comes back on a GPUI task, so no
//! frame waits for the disk (spec 08 §Async & state rules).
//!
//! Mutations follow the same rules: the in-memory snapshot changes first, the
//! rows are re-derived from it, the write is persisted asynchronously, and a
//! failed write puts the snapshot back and reports the error.

mod details;
mod list;
mod model;
mod picker;

pub use list::{
    ASSIGN_BUCKET_ID, CONNECT_LINEAR_ID, DISCARD_ID, EMPTY_ID, LIST_ID, estimate_id, restore_id,
    row_id,
};

use std::future::Future;

use autosched_db::repo;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, WindowExt as _,
    button::Button,
    command::CommandState,
    date_picker::DatePickerState,
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
    notification::Notification,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Render, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    base::TestSupportExt as _, div,
};

use crate::data::{self, RowId};
use crate::issue_state::CloseKind;
use crate::quick_actions::{
    self, CopyIdentifier, CopyStartPrompt, MarkCanceled, MarkDone, QuickCommand, QuickHost,
    QuickIssue, ToggleHardDeadline, ToggleSnooze, ToggleWorking,
};
use crate::services::{DataChanged, Services};
use crate::shell::panes::{self, Opening, Pane, Panes, Screen};
use crate::shell::{Page, PageHeader, undo};

pub use details::{DETAILS_ID, LOCATE_IN_BUCKETS_ID};

use model::{BucketPath, Snapshot, TriageData};

/// Element id of the view root (spec 08).
pub const TRIAGE_VIEW_ID: &str = "triage-view";

/// Key context of the tab; its shortcuts are bound to it.
pub const KEY_CONTEXT: &str = "Triage";

/// Element id of the pane group holding the list and the details.
const PANES_ID: &str = "triage-panes";

/// The two panes of the tab (spec 08 §Layout & balance).
///
/// The list is the tab's primary pane — the tickets are what the page is for —
/// so it takes what is left of the window; the details pane opens at a
/// comfortable reading width and keeps it when the window grows. Both minima
/// are the widths at which their own content still fits: the list has to hold
/// its commands row ("N to triage", *Assign to bucket…*, *Discard*) without
/// wrapping it, and both panes fit beside the shell at the window's minimum
/// size.
pub fn triage_panes() -> Vec<Pane> {
    vec![
        Pane::new("list", Opening::Rest).min(22.).max(60.),
        Pane::new("details", 26.).min(20.).max(34.).keep(),
    ]
}

gpui_kit::actions!(
    autosched_triage,
    [
        SelectPreviousTicket,
        SelectNextTicket,
        AssignToBucket,
        DiscardSelected
    ]
);

/// Bind the tab's shortcuts. The shell calls this where it binds its own, so
/// the key map has one owner.
pub fn bind_keys(cx: &mut App) {
    quick_actions::bind_keys(cx, KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPreviousTicket, Some(KEY_CONTEXT)),
        KeyBinding::new("down", SelectNextTicket, Some(KEY_CONTEXT)),
        KeyBinding::new("a", AssignToBucket, Some(KEY_CONTEXT)),
        KeyBinding::new("d", DiscardSelected, Some(KEY_CONTEXT)),
    ]);
}

/// Marker type of the pending-discard notification, so the view can withdraw
/// the offer when the write that produced it failed (`Notification::id1`).
struct DiscardUndo;

/// Marker type of the pending-placement notification (spec 08: "Undo for add to
/// bucket too").
struct PlaceUndo;

/// What the tab asks the shell for (`docs/spec/12-application.md` §2): the
/// empty state's button opens the Settings window on the Linear section, and a
/// row can ask to be shown in the bucket tree (spec 08: "Locate in buckets").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TriageEvent {
    /// Open Settings › Linear.
    ConnectLinear,
    /// Show the ticket in the Work buckets tree.
    ShowInBuckets {
        /// The ticket's identifier (e.g. `KFF-129`).
        identifier: String,
    },
}

impl EventEmitter<TriageEvent> for TriageView {}

/// What the tab knows about its rows.
enum Load {
    /// The first load is still running; nothing may claim the list is empty.
    Loading,
    /// The rows, over the snapshot they were derived from.
    Ready(Box<Loaded>),
    /// Loading failed; the "Try again" control runs it again.
    Failed(anyhow::Error),
}

/// The rows of the tab and the snapshot they came from.
struct Loaded {
    snapshot: Snapshot,
    data: TriageData,
}

impl Loaded {
    /// Re-derive the rows after an optimistic change to the snapshot.
    fn refresh(&mut self) -> anyhow::Result<()> {
        self.data = self.snapshot.model()?;
        Ok(())
    }
}

/// What to do when a write fails.
struct OnFailure {
    /// What the user is told.
    message: String,
    /// A notification the failed change had already offered, to withdraw.
    withdraw: Option<ElementId>,
}

impl OnFailure {
    /// A failure with nothing to withdraw.
    fn report(message: String) -> Self {
        Self {
            message,
            withdraw: None,
        }
    }
}

/// The Triage tab.
pub struct TriageView {
    services: Services,
    /// The window the view runs in, for the notifications a failed write
    /// raises from a task.
    window: AnyWindowHandle,
    /// The keyboard owner of the tab: ↑/↓ walk the list, `a` and `d` act on
    /// the selected row.
    focus_handle: FocusHandle,
    /// Keeps the selected row in view while the keyboard walks the list.
    list_scroll: ScrollHandle,
    state: Load,
    /// Root id of the selected sequence.
    selected: Option<String>,
    /// Whether "Assign to bucket…" is open.
    picker_open: bool,
    /// The filter the picker's search field held when it was last used, so the
    /// next ticket can be assigned to the same bucket without typing it again
    /// (spec 08 §Triage).
    picker_kept: SharedString,
    /// The picker's search field and keyboard navigation.
    picker: Entity<CommandState>,
    /// The date picker the hard-deadline dialog edits (spec 08 §Quick actions).
    due_date: Entity<DatePickerState>,
    /// Whether the discarded sequences are listed (spec 08 `show-discarded`).
    show_discarded: bool,
    /// The list and details panes, with the widths the user left behind
    /// (spec 08 §Layout & balance).
    panes: Panes,
    /// Whether the shell draws this page. Its list is the page's keyboard
    /// owner, and it takes the keyboard once the rows are there — only while
    /// the page is the one on screen, so a load that lands after the user moved
    /// on cannot steal the keyboard from the page they are using.
    shown: bool,
}

impl TriageView {
    /// Build the tab and start loading its rows.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let picker = cx.new(|cx| CommandState::new(window, cx));
        let due_date = quick_actions::due_date_picker(window, cx);
        let panes = Panes::new(&services, Screen::Triage, triage_panes(), cx);

        let mut view = Self {
            services,
            window: window.window_handle(),
            focus_handle: cx.focus_handle(),
            list_scroll: ScrollHandle::new(),
            state: Load::Loading,
            selected: None,
            picker_open: false,
            picker_kept: SharedString::default(),
            picker,
            due_date,
            show_discarded: false,
            panes,
            shown: false,
        };
        view.reload(cx);
        view.watch_changes(cx);
        // The panes' widths are a preference, not data: the tab draws its
        // declared layout until they arrive.
        panes::load(
            &view.services,
            Screen::Triage,
            view.window,
            cx,
            |view: &mut Self| &mut view.panes,
        );
        view
    }

    /// The quick actions of the selected sequence (spec 08 §Quick actions):
    /// the tab's own model holds them, so the commands act on exactly what the
    /// pane shows.
    pub(super) fn quick_issue(&self) -> Option<QuickIssue> {
        let data = self.data()?;
        let root_id = self.selected.as_deref()?;
        data.sequence(root_id)
            .or_else(|| data.discarded.iter().find(|row| row.root_id == root_id))
            .map(|row| row.quick.clone())
    }

    /// The rows of the tab, once they are loaded.
    fn data(&self) -> Option<&TriageData> {
        match &self.state {
            Load::Ready(loaded) => Some(&loaded.data),
            _ => None,
        }
    }

    /// How many sequences wait in triage, once they are loaded. The shell
    /// shows it as the tab's count (spec 08 §Shell).
    pub fn count(&self) -> Option<usize> {
        self.data().map(|data| data.sequences.len())
    }

    /// Tell the page whether the shell is drawing it (spec 12 §1: the shell
    /// owns the navigation, so it is the one that knows).
    ///
    /// A page that is not on screen owns no keyboard: its list takes the
    /// keyboard when its rows are there *and* the page is the one shown.
    pub fn set_shown(&mut self, shown: bool) {
        self.shown = shown;
    }

    /// Load the rows again, keeping what is on screen until they arrive.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let settings = services.settings();
        let database = services.database().clone();
        let now = services.now();
        let receiver =
            services.spawn(async move { Snapshot::load(&database, &settings, now).await });
        let window = self.window;
        let fresh = self.data().is_none();

        cx.spawn(async move |this, cx| {
            let result = match receiver.await {
                Ok(Ok(snapshot)) => snapshot.model().map(|data| (snapshot, data)),
                Ok(Err(error)) => Err(error),
                Err(_) => Err(anyhow::anyhow!("the database task was cancelled")),
            };
            if this.update(cx, |view, cx| view.apply(result, cx)).is_err() {
                return;
            }

            // The shell focuses its own body while the first load is running;
            // the list is the page's keyboard owner, so it takes the keyboard
            // once the rows are there — and only while the shell draws this
            // page: a load that lands after the user moved on (or into a field
            // of another page) must not take the keyboard from them.
            let keyboard = this
                .read_with(cx, |view, _| view.shown.then(|| view.focus_handle.clone()))
                .ok()
                .flatten();
            if fresh && let Some(handle) = keyboard {
                let _ = cx.update_window(window, |_, window, cx| handle.focus(window, cx));
            }
        })
        .detach();
    }

    /// Store the result of a load.
    fn apply(&mut self, result: anyhow::Result<(Snapshot, TriageData)>, cx: &mut Context<Self>) {
        match result {
            Ok((snapshot, data)) => {
                // A reload keeps the selection when the row is still there.
                self.selected = self
                    .selected
                    .take()
                    .filter(|root_id| data.sequence(root_id).is_some())
                    .or_else(|| data.sequences.first().map(|row| row.root_id.clone()));
                self.state = Load::Ready(Box::new(Loaded { snapshot, data }));
            }
            Err(error) => self.state = Load::Failed(error),
        }
        cx.notify();
    }

    /// Reload whenever the database reports a relevant change (spec 08
    /// §Shell: every view reloads on a relevant `DataChanged`).
    fn watch_changes(&self, cx: &mut Context<Self>) {
        let mut events = self.services.subscribe();
        cx.spawn(async move |this, cx| {
            while let Ok(kind) = events.recv().await {
                // A saved settings section changes the working week, the
                // review states and the deadline label, so the tab reloads
                // (spec 12 §2: applied live). The estimates are part of the
                // rows (spec 08: the estimate of a ticket is shown when it is
                // known), and the estimation job is what produces them
                // (spec 06 §6): without them here, a ticket the job just
                // estimated keeps showing "no estimate" until something else
                // changes.
                if !matches!(
                    kind,
                    DataChanged::Issues
                        | DataChanged::Buckets
                        | DataChanged::Estimates
                        | DataChanged::Snoozes
                        | DataChanged::Settings
                        // The row tag of the work in progress and the estimate
                        // of a ticket just worked on come from the intervals
                        // (spec 08 §Quick actions).
                        | DataChanged::Work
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

    /// Move the selection `offset` rows away, clamped to the list.
    fn select_by(&mut self, offset: isize, cx: &mut Context<Self>) {
        let Some(data) = self.data() else {
            return;
        };
        if data.sequences.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_deref()
            .and_then(|root_id| data.sequences.iter().position(|row| row.root_id == root_id))
            .unwrap_or(0);
        let next = (current as isize + offset).clamp(0, data.sequences.len() as isize - 1);
        self.selected = data
            .sequences
            .get(next as usize)
            .map(|row| row.root_id.clone());
        // The rows are the scroll container's own children, so the selection's
        // index in the list is the index the scroll handle knows.
        self.list_scroll.scroll_to_item(next as usize);
        cx.notify();
    }

    /// Select the sequence `root_id`, when it is in the list.
    fn select(&mut self, root_id: &str, cx: &mut Context<Self>) {
        if self
            .data()
            .and_then(|data| data.sequence(root_id))
            .is_none()
        {
            return;
        }
        self.selected = Some(root_id.to_owned());
        cx.notify();
    }

    /// The target of the selected row: its root id and identifier.
    fn selected_row(&self) -> Option<(String, String)> {
        let root_id = self.selected.clone()?;
        let data = self.data()?;
        let row = data.sequence(&root_id)?;
        Some((root_id, row.identifier.clone()))
    }

    /// Apply an optimistic change to the snapshot and re-derive the rows.
    ///
    /// The same path serves a failed write: reverting is the opposite change.
    fn change(&mut self, change: impl FnOnce(&mut Snapshot), cx: &mut Context<Self>) {
        // Where the selected row sits now: a row that leaves hands the
        // selection to the row that takes its index.
        let index = self.selected.as_deref().and_then(|root_id| {
            self.data()
                .and_then(|data| data.sequences.iter().position(|row| row.root_id == root_id))
        });

        let Load::Ready(loaded) = &mut self.state else {
            return;
        };
        change(&mut loaded.snapshot);
        match loaded.refresh() {
            Ok(()) => {
                let selected = self.selected.clone();
                let still_there = selected
                    .as_deref()
                    .is_some_and(|root_id| loaded.data.sequence(root_id).is_some());
                if !still_there {
                    self.selected = loaded
                        .data
                        .sequences
                        .get(index.unwrap_or(0))
                        .or_else(|| loaded.data.sequences.last())
                        .map(|row| row.root_id.clone());
                }
            }
            // The snapshot derived rows a moment ago; a failure here means the
            // data changed under the tab, which the failed state shows.
            Err(error) => self.state = Load::Failed(error),
        }
        cx.notify();
    }

    /// Run a write and, when it fails, undo the optimistic change and say so.
    fn persist(
        &mut self,
        write: impl Future<Output = anyhow::Result<()>> + Send + 'static,
        revert: impl FnOnce(&mut Snapshot) + 'static,
        failure: OnFailure,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = self.services.spawn(write);
        cx.spawn_in(window, async move |this, cx| {
            let error = match receiver.await {
                Ok(Ok(())) => return,
                Ok(Err(error)) => format!("{error:#}"),
                Err(_) => "the database task was cancelled".to_owned(),
            };
            tracing::error!(error, message = %failure.message, "a triage write failed");

            if let Some(key) = failure.withdraw.clone() {
                let _ = cx.update(|window, cx| {
                    window.remove_notification1::<DiscardUndo>(key, cx);
                });
            }
            let _ = this.update(cx, |view, cx| view.change(revert, cx));
            let _ = cx.update(|window, cx| {
                window.push_notification(Notification::error(failure.message.clone()), cx);
            });
        })
        .detach();
    }

    /// Place the selected sequence in `target` (spec 08 "Assign to bucket…").
    ///
    /// The placement is inserted by priority in the bucket's queue
    /// (spec 04 §Placement order): an Urgent ticket lands near the top, a
    /// no-priority one at the bottom.
    fn assign(&mut self, target: &BucketPath, window: &mut Window, cx: &mut Context<Self>) {
        let Some((root_id, identifier)) = self.selected_row() else {
            return;
        };
        self.picker_kept = self.picker.read(cx).query(cx);
        self.picker_open = false;
        let bucket_id = target.id;
        let label = target.label.clone();

        // The rows are loaded: `selected_row` reads them (spec 08 §Async &
        // state rules).
        let Load::Ready(loaded) = &self.state else {
            return;
        };
        let placement = match loaded.snapshot.placement(&root_id, bucket_id) {
            Ok(placement) => placement,
            Err(error) => {
                tracing::error!(%error, identifier, "cannot tell where the sequence goes");
                window.push_notification(
                    Notification::error(format!("Couldn't place {identifier} in {label}. {error}")),
                    cx,
                );
                return;
            }
        };
        self.change(|snapshot| snapshot.place(&root_id), cx);
        self.focus_handle.focus(window, cx);
        let unplace_root = root_id.clone();
        let unplace_identifier = identifier.clone();
        undo::offer_undo::<Self, PlaceUndo>(
            window,
            cx,
            place_undo_key(&root_id),
            format!("{identifier} placed in {label}"),
            undo_place_button_id(&root_id),
            move |view, window, cx| {
                view.undo_placement(&unplace_root, &unplace_identifier, window, cx)
            },
        );

        let database = self.services.database().clone();
        let placed = RowId::Sequence(root_id.clone());
        let reverted = root_id.clone();
        let now = self.services.now();
        let services = self.services.clone();
        self.persist(
            async move {
                // The one write of a placement: a free position, or the bucket
                // renumbered when its queue leaves no room for one.
                let written = data::write_placement(&database, &placed, &placement, now).await;
                // A placement is a row of the bucket tree, so the tabs that show
                // the tree reload (spec 08 §Shell).
                if written.is_ok() {
                    services.notify(DataChanged::Buckets);
                }
                written
            },
            move |snapshot| snapshot.unplace(&reverted),
            OnFailure {
                message: format!("Couldn't place {identifier} in {label}."),
                withdraw: Some(place_undo_key(&root_id)),
            },
            window,
            cx,
        );
    }

    /// Put a placed sequence back into triage: the placement goes, so the row
    /// is in the list again (spec 08: **Undo** for "add to bucket"; the same
    /// command as the bucket tree's "Move to triage").
    fn undo_placement(
        &mut self,
        root_id: &str,
        identifier: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change(|snapshot| snapshot.unplace(root_id), cx);
        self.focus_handle.focus(window, cx);

        let database = self.services.database().clone();
        let unplaced = root_id.to_owned();
        let reverted = root_id.to_owned();
        let services = self.services.clone();
        self.persist(
            async move {
                repo::placements::remove(&database, &unplaced).await?;
                // The placement was a row of the bucket tree (spec 08 §Shell).
                services.notify(DataChanged::Buckets);
                Ok(())
            },
            move |snapshot| snapshot.place(&reverted),
            OnFailure::report(format!("Couldn't put {identifier} back in triage.")),
            window,
            cx,
        );
    }

    /// Discard the selected sequence (spec 08 `discard`, shortcut `d`).
    fn discard_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((root_id, identifier)) = self.selected_row() else {
            return;
        };
        self.picker_open = false;
        let now = self.services.now();
        self.change(|snapshot| snapshot.discard(&root_id, now), cx);
        let restore_root = root_id.clone();
        undo::offer_undo::<Self, DiscardUndo>(
            window,
            cx,
            undo_key(&root_id),
            format!("{identifier} discarded"),
            undo_button_id(&root_id),
            move |view, window, cx| view.restore_discard(&restore_root, window, cx),
        );
        self.focus_handle.focus(window, cx);

        let database = self.services.database().clone();
        let discarded = root_id.clone();
        let reverted = root_id.clone();
        self.persist(
            async move {
                repo::discards::discard(&database, &discarded, None, now).await?;
                Ok(())
            },
            move |snapshot| snapshot.restore(&reverted),
            OnFailure {
                message: format!("Couldn't discard {identifier}."),
                withdraw: Some(undo_key(&root_id)),
            },
            window,
            cx,
        );
    }

    /// Put a discarded sequence back into triage (spec 08 "Undo" / "Restore").
    fn restore_discard(&mut self, root_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(identifier) = self.identifier_of(root_id) else {
            return;
        };
        let now = self.services.now();
        self.change(|snapshot| snapshot.restore(root_id), cx);
        self.focus_handle.focus(window, cx);

        let database = self.services.database().clone();
        let restored = root_id.to_owned();
        let reverted = root_id.to_owned();
        self.persist(
            async move {
                repo::discards::undo(&database, &restored).await?;
                Ok(())
            },
            move |snapshot| snapshot.discard(&reverted, now),
            OnFailure::report(format!("Couldn't restore {identifier}.")),
            window,
            cx,
        );
    }

    /// An identifier of `root_id`, whether the sequence is in triage or in the
    /// discarded list.
    fn identifier_of(&self, root_id: &str) -> Option<String> {
        let data = self.data()?;
        data.sequence(root_id)
            .or_else(|| data.discarded.iter().find(|row| row.root_id == root_id))
            .map(|row| row.identifier.clone())
    }

    /// Open the "Assign to bucket…" picker (spec 08, shortcut `a`).
    ///
    /// The filter the user last typed stays in the field: assigning several
    /// tickets to the same bucket is one search and one Enter per ticket, not
    /// one search per ticket (spec 08 §Triage).
    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_row().is_none() || self.picker_open {
            return;
        }
        self.picker_open = true;
        let query = self.picker_kept.clone();
        self.picker.update(cx, |state, cx| {
            state.set_query(query, window, cx);
        });
        cx.notify();
    }

    /// The text the picker's search field holds. The UI tests reach for it; the
    /// tab itself does not.
    #[cfg(any(test, feature = "test-support"))]
    pub fn picker_query(&self, cx: &App) -> SharedString {
        self.picker.read(cx).query(cx)
    }

    /// How far the list can scroll and how far it has, in pixels: the UI tests
    /// assert that a list longer than the pane keeps its rows and reaches its
    /// last one (spec 08 §Layout & balance).
    #[cfg(any(test, feature = "test-support"))]
    pub fn list_scroll(&self) -> (f32, f32) {
        (
            self.list_scroll.max_offset().y.into(),
            self.list_scroll.offset().y.into(),
        )
    }

    fn render_loading(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .child(Spinner::new().color(cx.theme().muted_foreground))
    }

    fn render_error(
        &self,
        error: &anyhow::Error,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        v_flex()
            .flex_1()
            .min_h_0()
            .p_6()
            .child(
                Empty::new().header(
                    EmptyHeader::new()
                        .media(
                            EmptyMedia::new()
                                .with_variant(EmptyMediaVariant::Icon)
                                .child(Icon::new(IconName::TriangleAlert)),
                        )
                        .title(EmptyTitle::new().child("Couldn't load triage"))
                        .description(
                            EmptyDescription::new().child(SharedString::from(format!("{error:#}"))),
                        ),
                ),
            )
            .child(
                div().flex().justify_center().child(
                    Button::new("retry-load")
                        .label("Try again")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state = Load::Loading;
                            this.reload(cx);
                        })),
                ),
            )
    }
}

/// Element id of the "Undo" button of a pending discard, exported so the UI
/// tests name the same id the view builds.
pub fn undo_button_id(root_id: &str) -> ElementId {
    (ElementId::from("undo-discard"), root_id.to_owned()).into()
}

/// Element id of the "Undo" button of a pending placement (spec 08: the same
/// affordance for "add to bucket").
pub fn undo_place_button_id(root_id: &str) -> ElementId {
    (ElementId::from("undo-place"), root_id.to_owned()).into()
}

/// Notification key of a pending discard.
fn undo_key(root_id: &str) -> ElementId {
    (ElementId::from("discard-undo"), root_id.to_owned()).into()
}

/// Notification key of a pending placement.
fn place_undo_key(root_id: &str) -> ElementId {
    (ElementId::from("place-undo"), root_id.to_owned()).into()
}

impl Render for TriageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A window that shrank below what the panes hold gives them back the
        // room (spec 08 §Layout & balance).
        self.panes.refit(window, cx);
        let content = match &self.state {
            Load::Loading => self.render_loading(cx).into_any_element(),
            Load::Failed(error) => self.render_error(error, cx).into_any_element(),
            Load::Ready(loaded) => self
                .render_panes(&loaded.data, window, cx)
                .into_any_element(),
        };

        v_flex()
            .id(TRIAGE_VIEW_ID)
            .role(Role::Region)
            .test_support()
            .size_full()
            .min_h_0()
            .on_action(cx.listener(|this, _: &SelectPreviousTicket, _window, cx| {
                this.select_by(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectNextTicket, _window, cx| {
                this.select_by(1, cx);
            }))
            .on_action(cx.listener(|this, _: &AssignToBucket, window, cx| {
                this.open_picker(window, cx);
            }))
            .on_action(cx.listener(|this, _: &DiscardSelected, window, cx| {
                this.discard_selected(window, cx);
            }))
            // The quick actions of spec 08: the same commands as the details
            // pane's buttons and the rows' context menu.
            .on_action(cx.listener(|this, _: &ToggleHardDeadline, window, cx| {
                quick_actions::run(this, QuickCommand::HardDeadline { due: None }, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleWorking, window, cx| {
                quick_actions::run(this, QuickCommand::Working, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSnooze, window, cx| {
                quick_actions::run(this, QuickCommand::Snooze, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MarkDone, window, cx| {
                quick_actions::run(this, QuickCommand::Close(CloseKind::Done), window, cx);
            }))
            .on_action(cx.listener(|this, _: &MarkCanceled, window, cx| {
                quick_actions::run(this, QuickCommand::Close(CloseKind::Canceled), window, cx);
            }))
            .on_action(cx.listener(|this, _: &CopyIdentifier, window, cx| {
                quick_actions::run(this, QuickCommand::CopyIdentifier, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CopyStartPrompt, window, cx| {
                quick_actions::run(this, QuickCommand::CopyStartPrompt, window, cx);
            }))
            // The page's commands — and the discarded toggle — act on the
            // selected row, so they stay with the list they act on; the header
            // carries the page's own actions, and this page has none of its own.
            .child(PageHeader::new(Page::Triage))
            // The panes take what the header leaves ([`Panes::group`]).
            .child(content)
    }
}

impl QuickHost for TriageView {
    fn services(&self) -> &Services {
        &self.services
    }

    fn quick_issue(&self) -> Option<QuickIssue> {
        TriageView::quick_issue(self)
    }

    fn due_date_picker(&self) -> &Entity<DatePickerState> {
        &self.due_date
    }
}
