//! The Work buckets tab: the bucket tree and its inspector
//! (`docs/spec/08-ui.md` §Work buckets).
//!
//! The view owns the tab's retained state — the loaded [`BucketModel`], the
//! selection, the expansion, the inline editors and the drag in progress — and
//! every command that changes a bucket or a placement. A command applies the
//! change to the model first, then persists it on the tokio runtime and puts
//! the previous rows back with a notification when the write fails
//! (spec 08 §Async & state rules).
//!
//! Boundaries: [`model`] holds the derived tree and the pure part of every
//! change, [`tree`] renders the rows and owns drag & drop, [`inspector`]
//! renders the two inspectors. Writes go through the repositories of
//! `autosched_db` and nowhere else.

mod inspector;
mod model;
mod tree;

pub use model::{BucketModel, BucketStats, DropTarget, PlacedSequence, SequenceMember};
#[cfg(any(test, feature = "test-support"))]
pub use tree::quarter_point;
pub use tree::{ROOT_ROW_ID, RowDrag, RowZone, row_zone};

use std::collections::HashSet;

use futures::StreamExt as _;
use futures::channel::oneshot;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant};
use gpui_kit::component::date_picker::DatePickerState;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, IconName};
use gpui_kit::{
    AnyElement, AppContext as _, Context, ElementId, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use tokio::sync::broadcast;

use autosched_db::repo;
use autosched_db::repo::buckets::{MAX_WEIGHT, MIN_WEIGHT};

use crate::data::{self, Placement, RowId};
use crate::issue_state::CloseKind;
use crate::quick_actions;
use crate::services::{DataChanged, Services};
use crate::shell::panes::{self, Opening, Pane, Panes, Screen};
use crate::shell::{Page, PageHeader};
use crate::views::buckets::model::RowsSnapshot;

/// Element id of the view root.
pub const BUCKETS_VIEW_ID: &str = "buckets-view";

/// Element id of the **New bucket** button (spec 08 §Work buckets).
pub const NEW_BUCKET_ID: &str = "new-bucket";

/// Element id of the tree's scrolling region, which is also the drop target
/// for "the tree background" (spec 08 §Work buckets).
pub const TREE_ID: &str = "buckets-tree";

/// Element id of the empty state: a database without a single bucket.
pub const EMPTY_ID: &str = "buckets-empty";

/// Element id of the inspector's name field (spec 08 §Work buckets).
pub const BUCKET_NAME_ID: &str = "bucket-name";

/// Element id of the inspector's weight field (spec 08 §Work buckets).
pub const BUCKET_WEIGHT_ID: &str = "bucket-weight";

/// Element id of the inspector's **Delete bucket** button: the same command as
/// the context menu's *Delete*, reachable with the keyboard (Design Guides,
/// "a context menu must not be the only way").
pub const BUCKET_DELETE_ID: &str = "bucket-delete";

/// Element id of the sequence inspector's **Move to triage** button.
pub const SEQ_TO_TRIAGE_ID: &str = "seq-to-triage";

/// Element id of the **Retry** button of a failed load.
pub const RETRY_ID: &str = "buckets-retry";

/// Element id of the bucket inspector.
pub const BUCKET_INSPECTOR_ID: &str = "bucket-inspector";

/// Element id of the sequence inspector.
pub const SEQ_INSPECTOR_ID: &str = "seq-inspector";

/// Element id of the inspector's scrolling region.
pub const INSPECTOR_SCROLL_ID: &str = "buckets-inspector-scroll";

/// Element id of the resizable tree/inspector split.
pub const SPLIT_ID: &str = "buckets-split";

/// The two panes of the tab (spec 08 §Layout & balance).
///
/// The tree is the tab's primary pane: it is the page's content, so it takes
/// what is left of the window. The inspector opens at a comfortable reading
/// width — it carries label/value rows and one line per sequence member — and
/// keeps it when the window grows.
///
/// The tree's minimum is the width at which a row still reads: its indent, the
/// identifier, a title and the head it continues with. Narrower than that a
/// bucket list is a column of ellipses.
pub fn buckets_panes() -> Vec<Pane> {
    vec![
        Pane::new("tree", Opening::Rest).min(22.).max(50.),
        Pane::new("inspector", 30.).min(20.).max(34.).keep(),
    ]
}

/// Setting that holds the expanded buckets (spec 08 §Work buckets).
const EXPANDED_KEY: &str = "ui.expanded_buckets";

/// The name a bucket created by the toolbar gets (spec 08 §Work buckets).
const NEW_BUCKET_NAME: &str = "New bucket";

/// What one load brought back: the rows and the remembered expansion, or why
/// they could not be read.
type Loaded = Result<(data::BucketData, Option<Vec<i32>>), anyhow::Error>;

/// What [`BucketsView::reveal`] did with a "Locate in buckets" (spec 08): the
/// caller offers the command from another page, so it is the tree that says
/// where the ticket actually is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reveal {
    /// The tree holds the ticket's row: it is selected, its ancestor buckets
    /// are open and it is scrolled into view.
    Row,
    /// The tree is still loading: it shows the row as soon as its rows arrive.
    Waiting,
    /// The ticket is in no bucket, so the tree has no row for it.
    Nowhere,
}

/// Key context of the tab: the quick actions it shares with the other pages
/// (`docs/spec/08-ui.md` §Quick actions) are bound to it.
pub const KEY_CONTEXT: &str = "Buckets";

/// Bind the tab's shortcuts: the quick actions it shares with the other pages
/// (`docs/spec/08-ui.md` §Quick actions).
pub fn bind_keys(cx: &mut gpui_kit::App) {
    quick_actions::bind_keys(cx, KEY_CONTEXT);
}

/// What the tab knows about its rows: loading, loaded, or failed
/// (Coding Guides, "represent async operations with explicit states").
enum LoadState {
    /// The first load is in flight.
    Loading,
    /// The rows are shown.
    Loaded(Box<BucketModel>),
    /// The load failed: nothing is shown but the reason and a retry.
    Failed(String),
}

/// The Work buckets tab.
pub struct BucketsView {
    /// Injected by the shell (spec 00, "Runtime model").
    services: Services,
    /// Focus handle of the tree: the rows' keyboard model hangs off it.
    focus_handle: FocusHandle,
    /// The loaded rows, or the reason there are none.
    state: LoadState,
    /// The selected row.
    selection: Option<RowId>,
    /// The buckets the user expanded (spec 08: persisted in
    /// `setting["ui.expanded_buckets"]`).
    expanded: HashSet<i32>,
    /// Whether the expansion was read from the settings; until then the first
    /// load decides (everything expanded).
    expanded_loaded: bool,
    /// A "Locate in buckets" the tree could not answer yet because its own
    /// load was still running: it runs as soon as the rows are there, so the
    /// command is never lost (spec 08 §Triage).
    pending_reveal: Option<String>,
    /// The row a command asked to show, until the page draws it: the scroll
    /// handle only knows the children of a tree it has laid out, so a reveal
    /// that arrives while the page is elsewhere is applied by the first frame
    /// the tree is drawn in (spec 08: "Locate in buckets" scrolls to the row).
    pending_scroll: Option<RowId>,
    /// Where a drag in progress would land (spec 08 §Work buckets).
    drop_target: Option<DropTarget>,
    /// The tree's scroll position.
    scroll_handle: ScrollHandle,
    /// Name of the selected bucket.
    name_input: Entity<InputState>,
    /// The name the tab last put in the field: a value the user typed is
    /// anything the field holds that this is not (`docs/spec/08` §Async &
    /// state rules — a load never overwrites what they are typing).
    name_written: SharedString,
    /// The weight the tab last put in the field, for the same reason.
    weight_written: SharedString,
    /// Weight of the selected bucket.
    weight_input: Entity<InputState>,
    /// Whether a load is in flight.
    loading: bool,
    /// Whether a change asked for a load while one was in flight.
    reload_queued: bool,
    /// How many writes have changed the rows in memory: a load that started
    /// before one of them answers with the rows as they were, and publishing
    /// them would undo it (see [`Self::apply_load`]).
    writes: u64,
    /// The date picker the hard-deadline dialog edits (spec 08 §Quick actions).
    due_date: Entity<DatePickerState>,
    /// The tree and inspector panes, with the widths the user left behind
    /// (spec 08 §Layout & balance).
    panes: Panes,
    /// The editors' events.
    _subscriptions: Vec<Subscription>,
}

impl BucketsView {
    /// Build the view and start loading its rows.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Bucket name")
                .clean_on_escape()
        });
        let weight_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Weight")
                .clean_on_escape()
        });

        let subscriptions = vec![
            cx.subscribe_in(
                &name_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        this.commit_name(window, cx)
                    }
                    InputEvent::Change | InputEvent::Focus => {}
                },
            ),
            cx.subscribe_in(
                &weight_input,
                window,
                |this: &mut Self, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        let text = input.read(cx).value();
                        this.commit_weight(&text, window, cx);
                    }
                    InputEvent::Blur => this.restore_weight(window, cx),
                    InputEvent::PressEnter { .. } | InputEvent::Focus => {}
                },
            ),
        ];

        let watch = services.clone();
        let panes = Panes::new(&services, Screen::Buckets, buckets_panes(), cx);
        let mut view = Self {
            services,
            focus_handle: cx.focus_handle().tab_stop(true),
            state: LoadState::Loading,
            selection: None,
            expanded: HashSet::new(),
            expanded_loaded: false,
            pending_reveal: None,
            pending_scroll: None,
            drop_target: None,
            scroll_handle: ScrollHandle::new(),
            name_input,
            name_written: SharedString::default(),
            weight_input,
            weight_written: SharedString::default(),
            loading: false,
            reload_queued: false,
            writes: 0,
            due_date: quick_actions::due_date_picker(window, cx),
            panes,
            _subscriptions: subscriptions,
        };
        Self::watch_changes(&watch, window, cx);
        // The panes' widths are a preference, not data: the tab draws its
        // declared layout until they arrive.
        panes::load(
            &view.services,
            Screen::Buckets,
            window.window_handle(),
            cx,
            |view: &mut Self| &mut view.panes,
        );
        view.reload(window, cx);
        view
    }

    /// Reload when something outside the tab changes what it shows
    /// (spec 08 §Shell: "Every view reloads when it receives a relevant
    /// `DataChanged`").
    ///
    /// The broadcast is read on the tokio runtime and re-sent through a
    /// `futures` channel: a GPUI executor must not poll tokio's channels. A
    /// `None` means the tab fell behind and lost notifications — not that its
    /// subscription ended — so it reloads whatever it missed.
    pub(super) fn watch_changes(services: &Services, window: &mut Window, cx: &mut Context<Self>) {
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        let events = services.subscribe();
        // Nobody waits for the forwarding task: it ends when the view's
        // receiver goes away with it.
        drop(services.spawn(forward(events, sender)));

        cx.spawn_in(window, async move |this, cx| {
            let mut receiver = receiver;
            while let Some(change) = receiver.next().await {
                if change.is_some_and(|kind| !reloads_on(kind)) {
                    continue;
                }
                let updated =
                    cx.update(|window, cx| this.update(cx, |view, cx| view.reload(window, cx)));
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Whether the rows are loaded. The screenshot driver waits for this
    /// before it captures a frame.
    pub fn is_loaded(&self) -> bool {
        matches!(self.state, LoadState::Loaded(_))
    }

    /// The loaded rows, if any.
    pub fn model(&self) -> Option<&BucketModel> {
        match &self.state {
            LoadState::Loaded(model) => Some(model),
            _ => None,
        }
    }

    pub(super) fn model_mut(&mut self) -> Option<&mut BucketModel> {
        match &mut self.state {
            LoadState::Loaded(model) => Some(model),
            _ => None,
        }
    }

    /// The selected row.
    pub(super) fn selection(&self) -> Option<&RowId> {
        self.selection.as_ref()
    }

    /// Where a drag in progress would land.
    pub fn drop_target(&self) -> Option<&DropTarget> {
        self.drop_target.as_ref()
    }

    /// Load the rows — and, once, the expansion the user left behind.
    ///
    /// A load that fails while rows are already on screen keeps them and says
    /// so: the tab stays usable, it is just not up to date.
    ///
    /// One load runs at a time and at most one more is queued behind it: a
    /// burst of changes — the keystrokes of a weight, a drop, the tab's own
    /// write coming back as a [`DataChanged`] — costs one read of the data
    /// instead of one per change, and the tab never waits for a queue of loads
    /// that all describe the same rows.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            self.reload_queued = true;
            return;
        }
        self.loading = true;
        // The writes the rows in memory have seen when this load starts: an
        // answer that comes back after one of them is a stale one, and
        // [`Self::apply_load`] drops it.
        let writes = self.writes;
        let services = self.services.clone();
        let db = services.database().clone();
        let settings = services.settings();
        let now = services.now();
        let receiver = services.spawn(async move {
            let rows = data::BucketData::load(&db, &settings, now).await?;
            let expanded: Option<Vec<i32>> = repo::settings::get(&db, EXPANDED_KEY).await?;
            Ok::<_, anyhow::Error>((rows, expanded))
        });

        cx.spawn_in(window, async move |this, cx| {
            let loaded = receiver.await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |view, cx| {
                    view.apply_load(loaded, writes, window, cx);
                    view.loading = false;
                    // A change that arrived while this load ran asked for
                    // another one, and the rows on screen are older than that
                    // change: it is queued, not dropped.
                    if std::mem::take(&mut view.reload_queued) {
                        view.reload(window, cx);
                    }
                })
            });
        })
        .detach();
    }

    /// Apply a finished load: [`Self::reload`] runs one at a time, so a load
    /// that lands is always the newest one — but it may be **older than a
    /// write** that started after it did, and the rows it carries then are the
    /// ones the user has already changed. Publishing them would put the row
    /// they just created — or renamed, re-weighted, moved — back to what it was
    /// a moment ago, and a selection that names it is dropped with it (the
    /// inspector goes blank).
    pub(super) fn apply_load(
        &mut self,
        loaded: Result<Loaded, oneshot::Canceled>,
        writes: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The write announces its change when it lands, and that announcement
        // asks for the load that brings the new rows: the answer that was
        // already on its way is the one to drop.
        if writes != self.writes {
            return;
        }
        match loaded {
            Ok(Ok((rows, expanded))) => {
                let model = BucketModel::new(rows);
                if !self.expanded_loaded {
                    self.expanded = match expanded {
                        Some(ids) => ids.into_iter().collect(),
                        // Without a setting, hiding the contents of every
                        // bucket would be a poor first impression.
                        None => model.bucket_ids().into_iter().collect(),
                    };
                    self.expanded_loaded = true;
                }
                if self.selection_is_gone(&model) {
                    self.selection = None;
                }
                self.state = LoadState::Loaded(Box::new(model));
                self.reload_editors(window, cx);
                if let Some(pending) = self.pending_reveal.take() {
                    self.reveal(&pending, window, cx);
                }
                cx.notify();
            }
            Ok(Err(error)) => {
                tracing::error!(%error, "cannot load the work buckets");
                if matches!(self.state, LoadState::Loading) {
                    self.state = LoadState::Failed(format!("{error:#}"));
                } else {
                    window.push_notification(
                        Notification::error(format!("Couldn't refresh the buckets. {error:#}")),
                        cx,
                    );
                }
                cx.notify();
            }
            Err(_) => tracing::error!("the database task that loads the buckets stopped"),
        }
    }

    /// Whether the selection points at a row the new model does not have.
    pub(super) fn selection_is_gone(&self, model: &BucketModel) -> bool {
        match self.selection.as_ref() {
            None | Some(RowId::Root) => false,
            Some(RowId::Bucket(id)) => model.bucket(*id).is_none(),
            Some(RowId::Sequence(root_id)) => model.sequence(root_id).is_none(),
        }
    }

    /// Select a row, keeping the inspector and the inline editors in step.
    pub(crate) fn select(
        &mut self,
        selection: Option<RowId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection == selection {
            return;
        }
        self.selection = selection;
        self.sync_editors(window, cx);
        cx.notify();
    }

    /// Put the selected bucket's name and weight into the inline editors.
    ///
    /// The fields belong to the selection: when it changes — the user picked
    /// another row, a bucket was created — they take its values whatever they
    /// held.
    pub(super) fn sync_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_editors(window, cx, false);
    }

    /// The same, for a load that landed under the user's cursor: a field they
    /// are editing keeps what they typed.
    ///
    /// That is what used to make an old name reappear in the middle of a
    /// rename — the tab's own write announces a change, the reload comes back
    /// with the row as it was, and the field was overwritten with it
    /// (spec 08 §Async & state rules).
    pub(super) fn reload_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_editors(window, cx, true);
    }

    /// The name and weight the selected bucket has, as its editors show them
    /// (`""` when the selection is not a bucket).
    fn editor_values(&self) -> (String, String) {
        self.selected_bucket()
            .and_then(|id| {
                self.model()
                    .and_then(|model| model.bucket(id))
                    .map(|bucket| (bucket.name.clone(), bucket.weight.to_string()))
            })
            .unwrap_or_default()
    }

    fn fill_editors(&mut self, window: &mut Window, cx: &mut Context<Self>, keep_editing: bool) {
        let (name, weight) = self.editor_values();
        // A field the user changed holds their text, not ours: a load must not
        // put a stored value back under the cursor.
        let edited =
            |value: &SharedString, written: &SharedString| keep_editing && value != written;
        let name_field = self.name_input.read(cx).value();
        let weight_field = self.weight_input.read(cx).value();
        let name_edited = edited(&name_field, &self.name_written);
        let weight_edited = edited(&weight_field, &self.weight_written);

        // A field that already reads the value it would be given is left alone.
        // Writing it anyway is not a no-op: `InputState::set_value` puts the
        // cursor at the end of the text it writes and drops the selection, so a
        // load landing while the user has selected the whole field (about to
        // type over it) appends what they type to the old value instead of
        // replacing it.
        if !name_edited && name_field.as_ref() != name.as_str() {
            self.write_name(SharedString::from(name), window, cx);
        }
        if !weight_edited && weight_field.as_ref() != weight.as_str() {
            self.write_weight(SharedString::from(weight), window, cx);
        }
    }

    /// Put `name` in the name field and remember it as the tab's own value.
    fn write_name(&mut self, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.name_written = name.clone();
        self.name_input
            .update(cx, |input, cx| input.set_value(name, window, cx));
    }

    /// Put `weight` in the weight field and remember it as the tab's own value.
    fn write_weight(&mut self, weight: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.weight_written = weight.clone();
        self.weight_input
            .update(cx, |input, cx| input.set_value(weight, window, cx));
    }

    /// Put the selected bucket's name into edit mode: it is selected, so typing
    /// replaces it (spec 08: a bucket created by the toolbar is "selected with
    /// name in edit mode").
    pub(super) fn edit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name_input.update(cx, |input, cx| {
            input.select_all(window, cx);
            input.focus(window, cx);
        });
    }

    /// Scroll a row of the tree into view: the row a command just made or
    /// found is the one the user looks at next (spec 08 §Work buckets,
    /// "Locate in buckets").
    ///
    /// The row is put at the top of the tree: a reveal happens on the frame its
    /// buckets are opened in, where the rows below have not been laid out yet,
    /// so anchoring the row the user asked for is what always shows it.
    pub(super) fn reveal_row(&self, row: &RowId) {
        let Some(model) = self.model() else {
            return;
        };
        if let Some(index) = model
            .rows(&self.expanded)
            .iter()
            .position(|candidate| &candidate.id == row)
        {
            self.scroll_handle.scroll_to_top_of_item(index);
        }
    }

    /// Show the row of the ticket `identifier` in the tree: expand every
    /// ancestor bucket of its placement, select the row and scroll it into
    /// view (spec 08: "Locate in buckets", from Triage, Scheduling and the
    /// Work log).
    pub fn reveal(
        &mut self,
        identifier: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Reveal {
        // The tree may still be loading: the command is kept and run as soon
        // as the rows are there, rather than doing nothing.
        let Some(model) = self.model() else {
            self.pending_reveal = Some(identifier.to_owned());
            return Reveal::Waiting;
        };
        // [`BucketModel::row_of`] only names a row the tree renders, so there
        // is nothing left to check here.
        let Some(row) = model.row_of(identifier) else {
            return Reveal::Nowhere;
        };

        // Every ancestor bucket of the row opens: a row inside a collapsed
        // bucket cannot be shown.
        let mut parent = self
            .model()
            .and_then(|model| model.parent_of(&row))
            .flatten();
        while let Some(bucket) = parent {
            self.expanded.insert(bucket);
            parent = self
                .model()
                .and_then(|model| model.parent_of(&RowId::Bucket(bucket)))
                .flatten();
        }
        self.persist_expanded();

        self.selection = Some(row.clone());
        self.sync_editors(window, cx);
        self.reveal_row(&row);
        self.pending_scroll = Some(row);
        cx.notify();
        Reveal::Row
    }

    /// The bucket the inspector's fields edit.
    pub fn selected_bucket(&self) -> Option<i32> {
        match self.selection {
            Some(RowId::Bucket(id)) => Some(id),
            _ => None,
        }
    }

    /// The root issue id of the selected sequence, when a sequence is selected.
    pub fn selected_sequence(&self) -> Option<&str> {
        match self.selection.as_ref() {
            Some(RowId::Sequence(root_id)) => Some(root_id),
            _ => None,
        }
    }

    /// Expand or collapse a bucket, and remember it (spec 08: the state lives in
    /// `setting["ui.expanded_buckets"]`).
    pub(super) fn toggle_expanded(&mut self, id: i32, cx: &mut Context<Self>) {
        if !self.expanded.insert(id) {
            self.expanded.remove(&id);
        }
        self.persist_expanded();
        cx.notify();
    }

    /// Write the expanded set to the settings.
    ///
    /// Best effort: the tree is already showing the right thing, and a failed
    /// settings write is logged rather than interrupting the user.
    pub(super) fn persist_expanded(&self) {
        let mut ids: Vec<i32> = self.expanded.iter().copied().collect();
        ids.sort_unstable();
        let db = self.services.database().clone();
        // Nothing waits for the settings write: the tree already shows the
        // change, and a failure only costs the remembered expansion.
        drop(self.services.spawn(async move {
            if let Err(error) = repo::settings::set(&db, EXPANDED_KEY, &ids).await {
                tracing::error!(%error, "cannot save {EXPANDED_KEY}");
            }
        }));
    }

    /// Select the next (`step` = 1) or the previous row.
    pub(super) fn walk_selection(
        &mut self,
        step: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.model() else {
            return;
        };
        let rows = model.rows(&self.expanded);
        if rows.is_empty() {
            return;
        }
        let index = match self
            .selection
            .as_ref()
            .and_then(|selection| rows.iter().position(|row| &row.id == selection))
        {
            Some(index) => (index as isize + step).clamp(0, rows.len() as isize - 1) as usize,
            None => 0,
        };
        let selection = rows[index].id.clone();
        self.select(Some(selection), window, cx);
    }

    /// Collapse the selected bucket, or move to its parent when it is already
    /// collapsed: the ← of a tree.
    pub(super) fn collapse_or_parent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self.selection.clone() else {
            return;
        };
        if let RowId::Bucket(id) = selection
            && self.expanded.contains(&id)
        {
            self.toggle_expanded(id, cx);
            return;
        }
        match self
            .model()
            .and_then(|model| model.parent_of(&selection).flatten())
        {
            Some(parent) => self.select(Some(RowId::Bucket(parent)), window, cx),
            None if selection != RowId::Root => self.select(Some(RowId::Root), window, cx),
            None => {}
        }
    }

    /// Expand the selected bucket, or move to its first child: the → of a tree.
    pub(super) fn expand_or_child(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(RowId::Bucket(id)) = self.selection.clone() else {
            return;
        };
        if !self.expanded.contains(&id) {
            self.toggle_expanded(id, cx);
            return;
        }
        if let Some(child) = self.model().and_then(|model| {
            model
                .children_of(Some(id))
                .first()
                .map(|row| row.row.clone())
        }) {
            self.select(Some(child), window, cx);
        }
    }

    /// The tree's keyboard model: ↑/↓ walk the rows, ←/→ collapse and expand,
    /// Enter toggles (Design Guides, "composite widgets implement the complete
    /// navigation model"). The tree owns the keyboard while it has focus, so
    /// this stays an element-local model instead of application key bindings.
    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `Alt+↑`/`Alt+↓` move the selected row among its siblings, the rest of
        // the arrows walk the tree (spec 08 §Work buckets).
        let alt = event.keystroke.modifiers.alt;
        match event.keystroke.key.as_str() {
            "up" if alt => self.move_selected(-1, window, cx),
            "down" if alt => self.move_selected(1, window, cx),
            "up" => self.walk_selection(-1, window, cx),
            "down" => self.walk_selection(1, window, cx),
            "left" => self.collapse_or_parent(window, cx),
            "right" => self.expand_or_child(window, cx),
            "enter" => {
                if let Some(RowId::Bucket(id)) = self.selection.clone() {
                    self.toggle_expanded(id, cx);
                }
            }
            _ => {}
        }
    }

    /// Move the selected row one place up or down in its bucket's queue
    /// (spec 08 §Work buckets: `Alt+↑` / `Alt+↓`).
    ///
    /// The move is the drop a drag between two rows performs, so it writes the
    /// same position, renumbers when the neighbours leave no room, and moves
    /// the selection with the row.
    fn move_selected(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selection.clone() else {
            return;
        };
        let Some(target) = self
            .model()
            .and_then(|model| model.move_target(&row, delta))
        else {
            return;
        };
        self.drop_row(&row, &target, window, cx);
    }

    /// Forget where a drag would land: the next one says again.
    pub(crate) fn clear_drop_target(&mut self, cx: &mut Context<Self>) {
        if self.drop_target.take().is_some() {
            cx.notify();
        }
    }

    /// Give the tree the keyboard, so the arrows walk its rows right after a
    /// click.
    pub(super) fn focus_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
    }

    /// A drag move over one row of the tree: remember where a drop on it would
    /// land (spec 08 §Work buckets).
    ///
    /// GPUI calls every drag-move listener, so the row only acts when the
    /// pointer is inside its own bounds; a refused target leaves no highlight.
    pub(super) fn on_row_drag_move(
        &mut self,
        row: &RowId,
        event: &gpui_kit::DragMoveEvent<tree::RowDrag>,
        cx: &mut Context<Self>,
    ) {
        if !event.bounds.contains(&event.event.position) {
            return;
        }
        let Some(drag) = event.dragged_item().downcast_ref::<tree::RowDrag>() else {
            return;
        };
        let zone = tree::row_zone(event.bounds, event.event.position.y);
        let target = self
            .model()
            .and_then(|model| tree::drop_target_for(model, row, zone, drag));
        self.set_drop_target(target, cx);
    }

    /// Ask before deleting a bucket: its children move to its parent, and the
    /// dialog names both (spec 08 §Work buckets; Design Guides, "name the
    /// object and the consequence").
    pub(super) fn confirm_delete(&mut self, id: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = self.model() else {
            return;
        };
        let Some(bucket) = model.bucket(id) else {
            return;
        };
        let name = bucket.name.clone();
        let parent_name = bucket
            .parent_id
            .and_then(|parent| model.bucket(parent))
            .map(|parent| parent.name.clone())
            .unwrap_or_else(|| "Root".to_owned());
        let children = model.children_of(Some(id));
        let buckets = children
            .iter()
            .filter(|child| matches!(child.row, RowId::Bucket(_)))
            .count();
        let sequences = children.len() - buckets;

        let moved = match (buckets, sequences) {
            (0, 0) => String::new(),
            (0, sequences) => format!(
                "Its {} move to {parent_name}.",
                count(sequences, "sequence")
            ),
            (buckets, 0) => format!("Its {} move to {parent_name}.", count(buckets, "bucket")),
            (buckets, sequences) => format!(
                "Its {} and {} move to {parent_name}.",
                count(buckets, "bucket"),
                count(sequences, "sequence")
            ),
        };

        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .confirm()
                .title(format!("Delete \u{201c}{name}\u{201d}?"))
                .description(moved.clone())
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let _ = view.update(cx, |view, cx| view.delete_bucket(id, window, cx));
                    true
                })
        });
    }

    /// Remember where the drag under the pointer would land.
    pub(super) fn set_drop_target(&mut self, target: Option<DropTarget>, cx: &mut Context<Self>) {
        if self.drop_target != target {
            self.drop_target = target;
            cx.notify();
        }
    }

    /// Create a bucket inside `parent` (`None` = the implicit root; spec 08
    /// §Work buckets toolbar).
    ///
    /// The new bucket's id comes from the database, so its row appears when the
    /// write lands: what the write returns is put into the tree as it is, the
    /// bucket is selected with its name in edit mode, and no second read of the
    /// whole dataset stands between the click and the row (spec 08
    /// §Async & state rules).
    pub(super) fn create_bucket(
        &mut self,
        parent: Option<i32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let db = self.services.database().clone();
        let now = self.services.now();
        let receiver = self
            .services
            .spawn(async move { repo::buckets::create(&db, parent, NEW_BUCKET_NAME, now).await });

        self.persist_then(
            None,
            "Couldn't create the bucket",
            receiver,
            |view, bucket, window, cx| {
                // A new sub-bucket inside a collapsed parent would be
                // invisible; the user asked for it, so show it.
                if let Some(parent) = bucket.parent_id
                    && view.expanded.insert(parent)
                {
                    view.persist_expanded();
                }
                let id = bucket.id;
                // The row is built from what the write returned instead of a
                // whole read of the tree: the user asked for a bucket, not for
                // the graph, and the row is on screen on this very frame
                // (spec 08 §Work buckets).
                if let Some(model) = view.model_mut() {
                    model.insert_bucket(bucket);
                }
                view.selection = Some(RowId::Bucket(id));
                view.sync_editors(window, cx);
                view.reveal_row(&RowId::Bucket(id));
                // The name field takes the keyboard straight away: it is what
                // the command is for.
                view.edit_name(window, cx);
                cx.notify();
            },
            window,
            cx,
        );
    }

    /// Delete a bucket; its children move to its parent (spec 08 §Work
    /// buckets). The confirmation dialog runs before this.
    pub(super) fn delete_bucket(&mut self, id: i32, window: &mut Window, cx: &mut Context<Self>) {
        let db = self.services.database().clone();
        let now = self.services.now();
        let receiver = self
            .services
            .spawn(async move { repo::buckets::delete(&db, id, now).await });

        self.persist_then(
            None,
            "Couldn't delete the bucket",
            receiver,
            |view, (), window, cx| {
                view.selection = None;
                view.reload(window, cx);
            },
            window,
            cx,
        );
    }

    /// Move a placed sequence back to triage: its placement goes (spec 08 §Work
    /// buckets context menu).
    pub(super) fn move_to_triage(
        &mut self,
        root_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.model().map(BucketModel::snapshot);
        let Some(model) = self.model_mut() else {
            return;
        };
        if !model.remove_sequence(&root_id) {
            return;
        }
        self.selection = None;
        self.sync_editors(window, cx);
        cx.notify();

        let db = self.services.database().clone();
        let receiver = self
            .services
            .spawn(async move { repo::placements::remove(&db, &root_id).await });
        self.persist(
            before,
            "Couldn't move the sequence back to triage",
            receiver,
            window,
            cx,
        );
    }

    /// Set the weight of a bucket (spec 08 §Work buckets inspector).
    pub(super) fn set_weight(
        &mut self,
        id: i32,
        weight: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.weight(id) == Some(weight) {
            return;
        }
        let before = self.model().map(BucketModel::snapshot);
        if let Some(model) = self.model_mut() {
            model.set_weight(id, weight);
        }
        cx.notify();

        let db = self.services.database().clone();
        let now = self.services.now();
        let receiver = self
            .services
            .spawn(async move { repo::buckets::set_weight(&db, id, weight, now).await });
        self.persist(before, "Couldn't save the weight", receiver, window, cx);
    }

    /// Rename a bucket.
    pub(super) fn rename(
        &mut self,
        id: i32,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .model()
            .and_then(|model| model.bucket(id))
            .map(|bucket| &bucket.name)
            == Some(&name)
        {
            return;
        }
        let before = self.model().map(BucketModel::snapshot);
        if let Some(model) = self.model_mut() {
            model.set_name(id, name.clone());
        }
        cx.notify();

        let db = self.services.database().clone();
        let now = self.services.now();
        let receiver = self
            .services
            .spawn(async move { repo::buckets::rename(&db, id, &name, now).await });
        self.persist(before, "Couldn't rename the bucket", receiver, window, cx);
    }

    /// Drop the row a drag carries on `target` — the one command behind every
    /// move of spec 08 §Work buckets: a drag & drop and the `Alt+↑`/`Alt+↓`
    /// keyboard move.
    ///
    /// A refused drop (a bucket into itself or one of its descendants) is a
    /// silent no-op: the interface already showed no target for it.
    pub(super) fn drop_row(
        &mut self,
        source: &RowId,
        target: &DropTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_target = None;
        // A refused drop (into itself or a descendant) and a drop that changes
        // nothing are both no-ops here: the interface already showed no target.
        let Some(drop) = self
            .model()
            .and_then(|model| model.drop_placement(source, target))
        else {
            cx.notify();
            return;
        };
        let parent = match &drop {
            Placement::At { parent, .. } | Placement::Renumber { parent, .. } => *parent,
        };

        let before = self.model().map(BucketModel::snapshot);
        let source = source.clone();
        if let Some(model) = self.model_mut() {
            match &drop {
                Placement::At { position, .. } => model.move_row(&source, parent, *position),
                // The renumbering writes every child of the bucket, the dropped
                // row included, so it moves it too.
                Placement::Renumber { order, .. } => model.set_positions(parent, order),
            }
        }
        self.expand_into(parent, cx);
        cx.notify();

        let db = self.services.database().clone();
        let now = self.services.now();
        // Scheduling visits the children in queue order, so it recomputes as
        // soon as the new order is written: [`Self::persist`] announces the
        // change (spec 08 §Work buckets).
        let receiver = self
            .services
            .spawn(async move { data::write_placement(&db, &source, &drop, now).await });
        self.persist(before, "Couldn't move it", receiver, window, cx);
    }

    /// Make sure a row dropped into a bucket is visible afterwards.
    pub(super) fn expand_into(&mut self, parent: Option<i32>, cx: &mut Context<Self>) {
        let Some(parent) = parent else {
            return;
        };
        if self.expanded.insert(parent) {
            self.persist_expanded();
            cx.notify();
        }
    }

    /// Persist one optimistic change: put the previous rows back and say what
    /// failed when the write does not land (spec 08 §Async & state rules).
    ///
    /// The write landed on a bucket or a placement, so Scheduling (which reads
    /// the queue order and the weights) has to recompute: every mutation of the
    /// tab announces [`DataChanged::Buckets`] from
    /// [`Self::persist_then`], after the write, the one place all of them go
    /// through.
    fn persist<T: 'static, E: std::fmt::Display + 'static>(
        &mut self,
        before: Option<RowsSnapshot>,
        failure: &'static str,
        receiver: oneshot::Receiver<Result<T, E>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.persist_then(before, failure, receiver, |_, _, _, _| (), window, cx);
    }

    /// [`Self::persist`] for the two commands that need what the write brought
    /// back — the new bucket, the rows a deletion re-parented.
    ///
    /// `on_written` runs once the write landed, with the change already
    /// announced: a command that has to reload the rows does it from there, so
    /// a command without anything to do on success reads as one call to
    /// [`Self::persist`] (spec 08 §Shell).
    fn persist_then<T: 'static, E: std::fmt::Display + 'static>(
        &mut self,
        before: Option<RowsSnapshot>,
        failure: &'static str,
        receiver: oneshot::Receiver<Result<T, E>>,
        on_written: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A write changed the rows in memory: a load that started before it is
        // answering with the rows as they were, and [`Self::apply_load`] drops
        // that answer instead of the write.
        self.writes = self.writes.wrapping_add(1);
        cx.spawn_in(window, async move |this, cx| {
            let written = receiver.await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |view, cx| match written {
                    Ok(Ok(written)) => {
                        view.services.notify(DataChanged::Buckets);
                        on_written(view, written, window, cx);
                    }
                    Ok(Err(error)) => {
                        if let Some(before) = before.as_ref()
                            && let Some(model) = view.model_mut()
                        {
                            model.restore(before);
                        }
                        tracing::error!(%error, failure, "the write did not land");
                        window.push_notification(
                            Notification::error(format!("{failure}. {error}")),
                            cx,
                        );
                        cx.notify();
                    }
                    Err(_) => tracing::error!(failure, "the database task stopped"),
                });
            });
        })
        .detach();
    }

    /// Commit the name field. An empty name is not a rename: the field goes
    /// back to the name the bucket has.
    pub(super) fn commit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected_bucket() else {
            return;
        };
        let Some(current) = self
            .model()
            .and_then(|model| model.bucket(id))
            .map(|bucket| bucket.name.clone())
        else {
            return;
        };
        let name = self.name_input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.write_name(SharedString::from(current), window, cx);
            return;
        }
        self.rename(id, name, window, cx);
    }

    /// Commit the weight field: the text is clamped to `0..=1000` and written
    /// back, so what the user sees is what is stored (spec 08 §Work buckets).
    pub(super) fn commit_weight(
        &mut self,
        text: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.selected_bucket() else {
            return;
        };
        // A field without a digit is the user mid-edit; no weight to store.
        let Some(weight) = weight_from(text) else {
            return;
        };
        if text.as_ref() != weight.to_string() {
            self.write_weight(SharedString::from(weight.to_string()), window, cx);
        }
        self.set_weight(id, weight, window, cx);
    }

    /// Put the stored weight back when the field holds nothing usable.
    pub(super) fn restore_weight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected_bucket() else {
            return;
        };
        let Some(weight) = self.weight(id) else {
            return;
        };
        if weight_from(&self.weight_input.read(cx).value()).is_none() {
            self.write_weight(SharedString::from(weight.to_string()), window, cx);
        }
    }

    /// The weight a bucket has, if it exists.
    pub(super) fn weight(&self, id: i32) -> Option<i32> {
        self.model()
            .and_then(|model| model.bucket(id))
            .map(|bucket| bucket.weight)
    }

    /// The header: the page title and the one page-level command of spec 08
    /// §Work buckets, **New bucket**.
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let parent = self.selected_bucket();
        PageHeader::new(Page::Buckets).action(
            Button::new(NEW_BUCKET_ID)
                .label("New bucket")
                .icon(IconName::Plus)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.create_bucket(parent, window, cx)),
                ),
        )
    }

    /// The tree and its inspector, side by side (spec 08 §Work buckets,
    /// §Layout & balance).
    pub(super) fn render_rows(
        &self,
        model: &BucketModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tree = tree::render_tree(self, model, window, cx);
        let inspector = inspector::render_inspector(self, model, cx);
        self.panes.group(
            SPLIT_ID,
            vec![
                self.panes.panel(0, window).child(tree),
                self.panes.panel(1, window).child(inspector),
            ],
        )
    }
}

/// Whether a change elsewhere changes what the tab shows
/// (spec 08 §Shell: the tab reloads on a relevant `DataChanged`).
fn reloads_on(kind: DataChanged) -> bool {
    matches!(
        kind,
        DataChanged::Buckets
            | DataChanged::Issues
            | DataChanged::Work
            | DataChanged::Estimates
            | DataChanged::Snoozes
            // A saved settings section changes the working week the inspector
            // reports (spec 12 §2: applied live).
            | DataChanged::Settings
    )
}

/// Forward every change of `events` to `sender`, until the view stops
/// listening.
///
/// `None` means the tab fell behind the broadcast and lost notifications —
/// not that its subscription ended — so the view reloads whatever it missed.
/// The broadcast is read on the tokio runtime and re-sent through a `futures`
/// channel, because a GPUI executor must not poll tokio's channels.
async fn forward(
    mut events: broadcast::Receiver<DataChanged>,
    sender: futures::channel::mpsc::UnboundedSender<Option<DataChanged>>,
) {
    loop {
        let change = match events.recv().await {
            Ok(kind) => Some(kind),
            Err(broadcast::error::RecvError::Lagged(_)) => None,
            Err(broadcast::error::RecvError::Closed) => break,
        };
        if sender.unbounded_send(change).is_err() {
            break;
        }
    }
}

/// A count and its noun: "1 bucket", "2 buckets" (interface copy, Design Guides
/// §Interface language).
fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// The weight a field's text means: its digits clamped to `0..=1000`
/// (spec 08 §Work buckets), or `None` when it holds no digit yet.
fn weight_from(text: &str) -> Option<i32> {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    Some(
        digits
            .parse::<i32>()
            .unwrap_or(i32::MAX)
            .clamp(MIN_WEIGHT, MAX_WEIGHT),
    )
}

/// Element id of a bucket row: `("bucket-row", id)` (spec 08 §Work buckets),
/// with [`tree::ROOT_ROW_ID`] for the implicit root.
pub fn bucket_row_id(id: i32) -> ElementId {
    // Bucket ids are SQLite row ids: positive, and never 0, which the implicit
    // root's row uses.
    let id = u32::try_from(id).expect("bucket ids are positive");
    ("bucket-row", id).into()
}

/// Element id of a sequence row: `("seq-row", identifier)` (spec 08 §Work
/// buckets).
pub fn sequence_row_id(identifier: &str) -> ElementId {
    ElementId::from((ElementId::from("seq-row"), identifier.to_owned()))
}

/// Element id of an inspector member row: `("member-row", identifier)`
/// (spec 08 §Work buckets).
pub fn member_row_id(identifier: &str) -> ElementId {
    ElementId::from((ElementId::from("member-row"), identifier.to_owned()))
}

/// The tree's element id for a row.
pub fn row_element_id(row: &RowId, model: &BucketModel) -> ElementId {
    match row {
        RowId::Root => bucket_row_id(tree::ROOT_ROW_ID),
        RowId::Bucket(id) => bucket_row_id(*id),
        RowId::Sequence(root_id) => {
            let identifier = model
                .sequence(root_id)
                .map(|sequence| sequence.identifier.as_str())
                .expect("a sequence row has a sequence");
            sequence_row_id(identifier)
        }
    }
}

impl Render for BucketsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A window that shrank below what the panes hold gives them back the
        // room (spec 08 §Layout & balance).
        self.panes.refit(window, cx);
        // A reveal asked for while the tree was not drawn is applied here,
        // where the rows are laid out and the scroll handle knows them
        // (spec 08: "Locate in buckets" scrolls to the row).
        if let Some(row) = self.pending_scroll.take() {
            self.reveal_row(&row);
        }
        let content = match &self.state {
            LoadState::Loading => div().size_full().into_any_element(),
            LoadState::Failed(message) => inspector::render_failed(message, cx),
            LoadState::Loaded(model) => self.render_rows(model, window, cx),
        };

        div()
            .id(BUCKETS_VIEW_ID)
            .role(Role::Region)
            // The tab is observed by the UI tests and the screenshot driver.
            .test_support()
            .key_context(KEY_CONTEXT)
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            // The quick actions of spec 08: the same commands as the
            // inspector's buttons and the tree's context menu.
            .on_action(
                cx.listener(|this, _: &quick_actions::ToggleHardDeadline, window, cx| {
                    quick_actions::run(
                        this,
                        quick_actions::QuickCommand::HardDeadline { due: None },
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::ToggleWorking, window, cx| {
                    quick_actions::run(this, quick_actions::QuickCommand::Working, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::ToggleSnooze, window, cx| {
                    quick_actions::run(this, quick_actions::QuickCommand::Snooze, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::MarkDone, window, cx| {
                    quick_actions::run(
                        this,
                        quick_actions::QuickCommand::Close(CloseKind::Done),
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::MarkCanceled, window, cx| {
                    quick_actions::run(
                        this,
                        quick_actions::QuickCommand::Close(CloseKind::Canceled),
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::CopyIdentifier, window, cx| {
                    quick_actions::run(
                        this,
                        quick_actions::QuickCommand::CopyIdentifier,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &quick_actions::CopyStartPrompt, window, cx| {
                    quick_actions::run(
                        this,
                        quick_actions::QuickCommand::CopyStartPrompt,
                        window,
                        cx,
                    );
                }),
            )
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_header(cx))
            // The panes take what the header leaves ([`Panes::group`]).
            .child(content)
    }
}

impl quick_actions::QuickHost for BucketsView {
    fn services(&self) -> &Services {
        &self.services
    }

    fn quick_issue(&self) -> Option<quick_actions::QuickIssue> {
        let LoadState::Loaded(model) = &self.state else {
            return None;
        };
        match self.selection()? {
            RowId::Sequence(root_id) => model.quick_issue(root_id),
            _ => None,
        }
    }

    fn due_date_picker(&self) -> &Entity<DatePickerState> {
        &self.due_date
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_lagged_subscription_keeps_forwarding() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a tokio runtime");

        runtime.block_on(async {
            // Two slots and five notifications: the forwarder has to report
            // the lag as a reload instead of ending the view's subscription
            // (spec 08 §Shell — the tab reloads for the changes it missed too).
            let (events, subscription) = broadcast::channel(2);
            let (sender, mut receiver) = futures::channel::mpsc::unbounded();
            for _ in 0..5 {
                events.send(DataChanged::Buckets).expect("a subscriber");
            }

            let forwarding = tokio::spawn(forward(subscription, sender));
            assert_eq!(
                receiver.next().await,
                Some(None),
                "a lag is forwarded as a reload"
            );

            // The subscription survived the lag: the notifications still in
            // the buffer, and the next one, come through.
            events.send(DataChanged::Work).expect("a subscriber");
            loop {
                match receiver.next().await {
                    Some(Some(DataChanged::Work)) => break,
                    Some(_) => continue,
                    None => panic!("the forwarder ended on a lag"),
                }
            }
            forwarding.abort();
        });
    }

    #[test]
    fn weight_text_clamps_to_the_spec_range() {
        assert_eq!(weight_from("10"), Some(10));
        assert_eq!(weight_from(" 7 "), Some(7));
        assert_eq!(weight_from("0"), Some(0));
        assert_eq!(weight_from("1000"), Some(1000));
        // Over-long values clamp instead of overflowing.
        assert_eq!(weight_from("99999999999999999999"), Some(MAX_WEIGHT));
        assert_eq!(weight_from("1500"), Some(1000));
        // Text without a digit is the user mid-edit.
        assert_eq!(weight_from(""), None);
        assert_eq!(weight_from("-"), None);
        assert_eq!(weight_from("abc"), None);
    }
}
