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

pub use model::{BucketModel, BucketStats, Drop, DropTarget, PlacedSequence, SequenceMember};
#[cfg(any(test, feature = "test-support"))]
pub use tree::quarter_point;
pub use tree::{ROOT_ROW_ID, RowDrag, RowZone, row_zone};

use std::collections::HashSet;

use futures::StreamExt as _;
use futures::channel::oneshot;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::toolbar::Toolbar;
use gpui_kit::component::{ActiveTheme as _, IconName};
use gpui_kit::{
    AnyElement, AppContext as _, Context, ElementId, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, rems,
};
use tokio::sync::broadcast;

use autosched_db::repo;
use autosched_db::repo::buckets::{MAX_WEIGHT, MIN_WEIGHT};
use autosched_db::repo::tree::ChildRef;

use crate::data::{self, RowId};
use crate::services::{DataChanged, Services};
use crate::views::buckets::model::RowsSnapshot;

/// Element id of the view root.
pub const BUCKETS_VIEW_ID: &str = "buckets-view";

/// Element id of the tree's toolbar.
pub const TOOLBAR_ID: &str = "buckets-toolbar";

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

/// Setting that holds the expanded buckets (spec 08 §Work buckets).
const EXPANDED_KEY: &str = "ui.expanded_buckets";

/// Height of one tree row, in rem steps: a dense list row (Design Guides
/// §Density tiers).
const ROW_HEIGHT: f32 = 2.;

/// Width the tree keeps when the window is resized, in rem steps: the scannable
/// side of a master–detail split (Design Guides §Proportion and layer
/// hierarchy).
const TREE_WIDTH: f32 = 25.;

/// The name a bucket created by the toolbar gets (spec 08 §Work buckets).
const NEW_BUCKET_NAME: &str = "New bucket";

/// What one load brought back: the rows and the remembered expansion, or why
/// they could not be read.
type Loaded = Result<(data::BucketData, Option<Vec<i32>>), anyhow::Error>;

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
    /// Where a drag in progress would land (spec 08 §Work buckets).
    drop_target: Option<DropTarget>,
    /// The tree's scroll position.
    scroll_handle: ScrollHandle,
    /// Name of the selected bucket.
    name_input: Entity<InputState>,
    /// Weight of the selected bucket.
    weight_input: Entity<InputState>,
    /// Generation of the newest load, so a slow earlier load cannot overwrite
    /// a newer one.
    load_generation: u64,
    /// Set when a freshly created bucket's name should be selected as soon as
    /// its row exists (spec 08 §Work buckets).
    edit_new_bucket_name: bool,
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
        let mut view = Self {
            services,
            focus_handle: cx.focus_handle().tab_stop(true),
            state: LoadState::Loading,
            selection: None,
            expanded: HashSet::new(),
            expanded_loaded: false,
            drop_target: None,
            scroll_handle: ScrollHandle::new(),
            name_input,
            weight_input,
            load_generation: 0,
            edit_new_bucket_name: false,
            _subscriptions: subscriptions,
        };
        Self::watch_changes(&watch, window, cx);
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
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let db = services.database().clone();
        let config = services.config().clone();
        let now = services.now();
        self.load_generation += 1;
        let generation = self.load_generation;

        let receiver = services.spawn(async move {
            let rows = data::BucketData::load(&db, &config, now).await?;
            let expanded: Option<Vec<i32>> = repo::settings::get(&db, EXPANDED_KEY).await?;
            Ok::<_, anyhow::Error>((rows, expanded))
        });

        cx.spawn_in(window, async move |this, cx| {
            let loaded = receiver.await;
            let _ = cx.update(|window, cx| {
                this.update(cx, |view, cx| {
                    view.apply_load(generation, loaded, window, cx)
                })
            });
        })
        .detach();
    }

    /// Apply a finished load, unless a newer one started meanwhile.
    pub(super) fn apply_load(
        &mut self,
        generation: u64,
        loaded: Result<Loaded, oneshot::Canceled>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if generation != self.load_generation {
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
                self.sync_editors(window, cx);
                if std::mem::take(&mut self.edit_new_bucket_name) {
                    self.edit_name(window, cx);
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
    pub(super) fn sync_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bucket = self.selected_bucket().and_then(|id| {
            self.model()
                .and_then(|model| model.bucket(id))
                .map(|bucket| (bucket.name.clone(), bucket.weight.to_string()))
        });
        let (name, weight) = bucket.unwrap_or_default();
        self.name_input
            .update(cx, |input, cx| input.set_value(name, window, cx));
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
    /// write lands: the model is reloaded and the new bucket selected with its
    /// name in edit mode.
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

        cx.spawn_in(window, async move |this, cx| {
            let created = receiver.await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |view, cx| match created {
                    Ok(Ok(bucket)) => {
                        // A new sub-bucket inside a collapsed parent would be
                        // invisible; the user asked for it, so show it.
                        if let Some(parent) = bucket.parent_id {
                            view.expanded.insert(parent);
                        }
                        view.selection = Some(RowId::Bucket(bucket.id));
                        view.edit_new_bucket_name = true;
                        // Scheduling builds its tree from the buckets: it has
                        // one more to schedule now (spec 08 §Shell).
                        view.services.notify(DataChanged::Buckets);
                        view.reload(window, cx);
                    }
                    Ok(Err(error)) => {
                        tracing::error!(%error, "cannot create a bucket");
                        window.push_notification(
                            Notification::error(format!("Couldn't create the bucket. {error}")),
                            cx,
                        );
                    }
                    Err(_) => tracing::error!("the database task that creates a bucket stopped"),
                });
            });
        })
        .detach();
    }

    /// Delete a bucket; its children move to its parent (spec 08 §Work
    /// buckets). The confirmation dialog runs before this.
    pub(super) fn delete_bucket(&mut self, id: i32, window: &mut Window, cx: &mut Context<Self>) {
        let db = self.services.database().clone();
        let now = self.services.now();
        let receiver = self
            .services
            .spawn(async move { repo::buckets::delete(&db, id, now).await });

        cx.spawn_in(window, async move |this, cx| {
            let deleted = receiver.await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |view, cx| match deleted {
                    Ok(Ok(())) => {
                        view.selection = None;
                        // The children it held moved up: Scheduling schedules
                        // what is in the parent now (spec 08 §Shell).
                        view.services.notify(DataChanged::Buckets);
                        view.reload(window, cx);
                    }
                    Ok(Err(error)) => {
                        tracing::error!(%error, bucket = id, "cannot delete a bucket");
                        window.push_notification(
                            Notification::error(format!("Couldn't delete the bucket. {error}")),
                            cx,
                        );
                    }
                    Err(_) => tracing::error!("the database task that deletes a bucket stopped"),
                });
            });
        })
        .detach();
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
            Drop::Between { parent, .. } | Drop::Renumber { parent, .. } => *parent,
        };

        let before = self.model().map(BucketModel::snapshot);
        let source = source.clone();
        if let Some(model) = self.model_mut() {
            match &drop {
                Drop::Between { position, .. } => model.move_row(&source, parent, *position),
                // The renumbering writes every child of the bucket, the dropped
                // row included, so it moves it too.
                Drop::Renumber { order, .. } => model.set_positions(parent, order),
            }
        }
        self.expand_into(parent, cx);
        cx.notify();

        let db = self.services.database().clone();
        let now = self.services.now();
        // Scheduling visits the children in queue order, so it recomputes as
        // soon as the new order is written: [`Self::persist`] announces the
        // change (spec 08 §Work buckets).
        let receiver = self.services.spawn(async move {
            match drop {
                Drop::Between { position, .. } => {
                    move_row(&db, &source, parent, position, now).await
                }
                Drop::Renumber { order, .. } => renumber(&db, parent, &order, now).await,
            }
        });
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
    /// tab announces [`DataChanged::Buckets`] from here, after the write, the
    /// one place all of them go through.
    fn persist<T: 'static, E: std::fmt::Display + 'static>(
        &mut self,
        before: Option<RowsSnapshot>,
        failure: &'static str,
        receiver: oneshot::Receiver<Result<T, E>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let written = receiver.await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |view, cx| match written {
                    Ok(Ok(_)) => view.services.notify(DataChanged::Buckets),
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
            self.name_input
                .update(cx, |input, cx| input.set_value(current, window, cx));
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
            let clamped = weight.to_string();
            self.weight_input
                .update(cx, |input, cx| input.set_value(clamped, window, cx));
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
            let text = weight.to_string();
            self.weight_input
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    /// The weight a bucket has, if it exists.
    pub(super) fn weight(&self, id: i32) -> Option<i32> {
        self.model()
            .and_then(|model| model.bucket(id))
            .map(|bucket| bucket.weight)
    }

    /// The toolbar: the **New bucket** command (spec 08 §Work buckets).
    pub(super) fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let parent = self.selected_bucket();
        Toolbar::new(TOOLBAR_ID)
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new(NEW_BUCKET_ID)
                    .label("New bucket")
                    .icon(IconName::Plus)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.create_bucket(parent, window, cx)
                    })),
            )
    }

    /// The tree and its inspector, side by side.
    pub(super) fn render_rows(
        &self,
        model: &BucketModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tree = tree::render_tree(self, model, window, cx);
        let inspector = inspector::render_inspector(self, model, cx);
        h_resizable(SPLIT_ID)
            .child(
                resizable_panel()
                    .size(rems(TREE_WIDTH) * window.rem_size())
                    .child(tree),
            )
            .child(resizable_panel().child(inspector))
            .into_any_element()
    }
}

/// Whether a change elsewhere changes what the tab shows
/// (spec 08 §Shell: the tab reloads on a relevant `DataChanged`).
fn reloads_on(kind: DataChanged) -> bool {
    matches!(
        kind,
        DataChanged::Buckets | DataChanged::Issues | DataChanged::Work | DataChanged::Estimates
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

/// Move one row to its new bucket and position (spec 01).
async fn move_row(
    db: &sea_orm::DatabaseConnection,
    row: &RowId,
    parent: Option<i32>,
    position: f64,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<()> {
    match row {
        RowId::Root => anyhow::bail!("the implicit root cannot be moved"),
        RowId::Bucket(id) => {
            repo::buckets::move_bucket_to(db, *id, parent, position, now).await?;
        }
        RowId::Sequence(root_id) => {
            repo::placements::place(db, root_id, parent, position, now).await?;
        }
    }
    Ok(())
}

/// Make `order` the children of `parent` (spec 01 §positions).
///
/// Buckets and placements are two tables but one sibling order, so the whole
/// list — the row the drag moved included — is numbered in one write
/// (`repo::tree`).
async fn renumber(
    db: &sea_orm::DatabaseConnection,
    parent: Option<i32>,
    order: &[RowId],
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<()> {
    let order: Vec<ChildRef> = order.iter().map(child_ref).collect::<anyhow::Result<_>>()?;
    Ok(repo::tree::reorder(db, parent, &order, now).await?)
}

/// How the database names a child row. The implicit root is not a child of any
/// bucket (spec 00 §Glossary), so an order never holds one.
fn child_ref(row: &RowId) -> anyhow::Result<ChildRef> {
    Ok(match row {
        RowId::Bucket(id) => ChildRef::Bucket(*id),
        RowId::Sequence(root_id) => ChildRef::Placement(root_id.clone()),
        RowId::Root => anyhow::bail!("the implicit root is never a child of a bucket"),
    })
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
        let content = match &self.state {
            LoadState::Loading => div().size_full().into_any_element(),
            LoadState::Failed(message) => inspector::render_failed(message, cx),
            LoadState::Loaded(model) => self.render_rows(model, window, cx),
        };

        div()
            .id(BUCKETS_VIEW_ID)
            .role(Role::TabPanel)
            // The tab is observed by the UI tests and the screenshot driver.
            .test_support()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().child(content))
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
