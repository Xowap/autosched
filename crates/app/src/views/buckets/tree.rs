//! The tree of the Work buckets tab: its rows, and the drag & drop that moves
//! them (`docs/spec/08-ui.md` §Work buckets).
//!
//! Every row is a `ListItem`, the ecosystem's list row: it brings the theme's
//! hover and selection surfaces, the row density, and the test-support
//! registration the specs' element ids need. The tree adds what a file
//! explorer needs on top: indentation, a disclosure control, the drop
//! highlight, and the drag & drop of spec 08.
//!
//! GPUI dispatches a drag move to *every* element that listens for it, so each
//! row decides for itself whether the pointer is inside its own bounds. The
//! scrolling region is registered first and takes the background target;
//! capture order follows paint order, so a row under the pointer overrides it.

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::empty::{
    Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle,
};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, DragMoveEvent, Entity, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, rems,
};

use crate::data::RowId;
use crate::shell::space;
use crate::views::buckets::model::{BucketModel, DropTarget, TreeRow};
use crate::views::buckets::{BucketsView, EMPTY_ID, TREE_ID, row_element_id};

/// Bucket id of the implicit root's row. Bucket ids are SQLite row ids, so `0`
/// cannot collide with a bucket (spec 08 §Work buckets).
pub const ROOT_ROW_ID: i32 = 0;

/// Where in a row the pointer is: the upper and lower quarter reorder among the
/// siblings, the middle goes inside the bucket (spec 08 §Work buckets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowZone {
    /// The upper quarter: insert before the row.
    Upper,
    /// The middle: move inside the row's bucket.
    Middle,
    /// The lower quarter: insert after the row.
    Lower,
}

/// The zone of `bounds` that `y` falls in.
pub fn row_zone(bounds: Bounds<Pixels>, y: Pixels) -> RowZone {
    let height = bounds.size.height;
    if height <= px(0.) {
        return RowZone::Middle;
    }
    let offset = y - bounds.origin.y;
    if offset < height * 0.25 {
        RowZone::Upper
    } else if offset > height * 0.75 {
        RowZone::Lower
    } else {
        RowZone::Middle
    }
}

/// A point inside the upper (or lower) quarter of a row, for the tests and the
/// screenshot driver that have to aim a drag at a specific zone.
#[cfg(any(test, feature = "test-support"))]
pub fn quarter_point(bounds: Bounds<Pixels>, lower: bool) -> gpui_kit::Point<Pixels> {
    let fraction = if lower { 0.9 } else { 0.1 };
    gpui_kit::Point {
        x: bounds.center().x,
        y: bounds.origin.y + bounds.size.height * fraction,
    }
}

/// What a row drag carries (spec 08 §Work buckets: "drag a sequence or a
/// bucket").
#[derive(Clone, Debug)]
pub struct RowDrag {
    source: RowId,
    label: SharedString,
}

impl RowDrag {
    /// The dragged row.
    pub fn source(&self) -> &RowId {
        &self.source
    }
}

/// The chip that follows the pointer while a row is dragged.
struct DragPreview {
    label: SharedString,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .max_w(rems(16.))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .text_sm()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .opacity(0.85)
            .child(self.label.clone())
    }
}

/// The tree: its scrolling region, its rows, and the drop on the background
/// that moves a row to the root (spec 08 §Work buckets).
pub(super) fn render_tree(
    view: &BucketsView,
    model: &BucketModel,
    window: &mut Window,
    cx: &mut Context<BucketsView>,
) -> AnyElement {
    let rows = model.rows(&view.expanded);
    let empty = model.is_empty();
    // Every row is `space::TREE_ROW` rem tall and does not shrink, so the
    // space below the last one is the "tree background" (spec 08 §Work
    // buckets) and a long tree scrolls instead of squashing its rows.
    let rows_height = window.rem_size() * space::TREE_ROW * rows.len() as f32;

    div()
        .id(TREE_ID)
        .test_support()
        .role(Role::Tree)
        .flex()
        .flex_col()
        .size_full()
        .min_h_0()
        .overflow_y_scroll()
        .track_focus(&view.focus_handle)
        .track_scroll(&view.scroll_handle)
        .vertical_scrollbar(&view.scroll_handle)
        .on_key_down(cx.listener(|this, event, window, cx| this.on_key_down(event, window, cx)))
        // A move over the empty space below the rows — "the tree background"
        // (spec 08) — moves to the root. A row under the pointer is the only
        // one that can say where a drop lands, so this stays out of its way.
        .on_drag_move(
            cx.listener(move |this, event: &DragMoveEvent<RowDrag>, _, cx| {
                if event.event.position.y - event.bounds.origin.y < rows_height {
                    return;
                }
                this.set_drop_target(Some(DropTarget::Into(None)), cx);
            }),
        )
        .on_drop(cx.listener(|this, drag: &RowDrag, window, cx| {
            let target = DropTarget::Into(None);
            if this.drop_target.as_ref() == Some(&target) {
                this.drop_row(drag.source(), &target, window, cx);
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.clear_drop_target(cx)),
        )
        .children(rows.iter().map(|row| render_row(view, model, row, cx)))
        .when(empty, |this| {
            this.child(
                div()
                    .id(EMPTY_ID)
                    .test_support()
                    .py(rems(space::PAGE_PAD))
                    .px(rems(space::ROW_PAD_X))
                    .child(
                        Empty::new().header(
                            EmptyHeader::new()
                                .media(
                                    EmptyMedia::new()
                                        .with_variant(EmptyMediaVariant::Icon)
                                        .child(Icon::new(IconName::Folder)),
                                )
                                .title(EmptyTitle::new().child("No buckets yet"))
                                .description(
                                    EmptyDescription::new()
                                        .child("New bucket creates the first one."),
                                ),
                        ),
                    ),
            )
        })
        .into_any_element()
}

/// One row of the tree: its content, its commands and its drag & drop.
fn render_row(
    view: &BucketsView,
    model: &BucketModel,
    row: &TreeRow,
    cx: &mut Context<BucketsView>,
) -> AnyElement {
    let element_id = row_element_id(&row.id, model);
    let selected = view.selection.as_ref() == Some(&row.id);
    let target = view.drop_target.as_ref();
    let drag = drag_for(model, &row.id);
    let row_id = row.id.clone();
    let menu_row = row.id.clone();
    // The quick actions of a sequence row (spec 08 §Quick actions): the same
    // commands as the inspector's buttons, on the ticket the row is about. A
    // bucket row holds no ticket and offers none.
    let menu_issue = match &row.id {
        RowId::Sequence(root_id) => model.quick_issue(root_id),
        _ => None,
    };

    let content = match &row.id {
        RowId::Root => bucket_content(model, None, row, cx),
        RowId::Bucket(id) => bucket_content(model, Some(*id), row, cx),
        RowId::Sequence(root_id) => sequence_content(model, root_id, row.depth, cx),
    };

    let mut item = ListItem::new(element_id)
        .role(Role::TreeItem)
        .accessibility_label(accessibility_label(model, &row.id))
        .selected(selected)
        .aria_selected(selected)
        .when(row.expandable, |this| this.aria_expanded(row.expanded))
        .py_0()
        .h(rems(space::TREE_ROW))
        // A row keeps its height: a long tree scrolls, it does not squash its
        // rows into the viewport (Design Guides §Density tiers).
        .flex_none()
        .px(rems(space::ROW_PAD_X))
        .child(content)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.focus_tree(window, cx);
            this.select(Some(row_id.clone()), window, cx);
        }))
        // A row under a drag: it decides where the drop lands, two quarters up
        // and down and the middle inside its bucket.
        .on_drag_move({
            let row_id = row.id.clone();
            cx.listener(move |this, event: &DragMoveEvent<RowDrag>, _, cx| {
                this.on_row_drag_move(&row_id, event, cx)
            })
        })
        .on_drop(cx.listener(|this, drag: &RowDrag, window, cx| {
            if let Some(target) = this.drop_target.clone() {
                this.drop_row(drag.source(), &target, window, cx);
            }
        }));

    if let Some(drag) = drag {
        item = item.on_drag(drag, |drag: &RowDrag, _, _, cx| {
            cx.new(|_| DragPreview {
                label: drag.label.clone(),
            })
        });
    }

    if let Some(target) = target {
        item = match target {
            DropTarget::Into(bucket) if row_holds_bucket(row, *bucket) => {
                item.child(drop_highlight(cx))
            }
            DropTarget::Order {
                row: target_row,
                after,
            } if target_row == &row.id => item.child(order_indicator(*after, cx)),
            _ => item,
        };
    }

    let menu_view = cx.entity();
    item.context_menu(move |menu, window, cx| {
        let menu = row_menu(menu, &menu_row, menu_view.clone(), window, cx);
        match &menu_issue {
            // The row's own commands first, then the ticket's (spec 08 §Quick
            // actions), separated so the two groups cannot be read as one.
            Some(issue) => crate::quick_actions::menu(menu.separator(), issue),
            None => menu,
        }
    })
    .into_any_element()
}

/// Whether a row is the row of the bucket a drop would land inside.
fn row_holds_bucket(row: &TreeRow, bucket: Option<i32>) -> bool {
    match (&row.id, bucket) {
        (RowId::Root, None) => true,
        (RowId::Bucket(id), Some(bucket)) => *id == bucket,
        _ => false,
    }
}

/// The fill that shows the bucket a drop would land inside: it has to read in
/// both themes, so it carries the accent border as well as the tint.
fn drop_highlight(cx: &App) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .bg(cx.theme().drop_target)
        .border_1()
        .border_color(cx.theme().drag_border)
        .into_any_element()
}

/// The line that shows where an ordered drop inserts the dragged row.
fn order_indicator(after: bool, cx: &App) -> AnyElement {
    div()
        .absolute()
        .left_0()
        .right_0()
        .h_0p5()
        .bg(cx.theme().drag_border)
        .when(after, |this| this.bottom_0())
        .when(!after, |this| this.top_0())
        .into_any_element()
}

/// The content of a bucket row: disclosure, folder icon, name, weight badge and
/// the killed tag (spec 08 §Work buckets).
fn bucket_content(
    model: &BucketModel,
    id: Option<i32>,
    row: &TreeRow,
    cx: &mut Context<BucketsView>,
) -> AnyElement {
    let bucket = id.and_then(|id| model.bucket(id));
    let killed = bucket.is_some_and(|bucket| bucket.weight == 0);
    let name = bucket
        .map(|bucket| bucket.name.clone())
        .unwrap_or_else(|| "Root".to_owned());

    h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .pl(rems(row.depth as f32))
        .text_sm()
        .child(disclosure(
            id.filter(|_| row.expandable).map(|id| (id, row.expanded)),
            cx,
        ))
        .child(
            Icon::new(if row.expanded {
                IconName::FolderOpen
            } else {
                IconName::Folder
            })
            .small()
            .text_color(cx.theme().muted_foreground),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .when(killed, |this| this.text_color(cx.theme().muted_foreground))
                .child(SharedString::from(name)),
        )
        // The killed tag comes before the weight, so the weight — the value
        // that is compared across rows — keeps the trailing edge (Design
        // Guides §Alignment details).
        .when_some(bucket.filter(|_| killed), |this, bucket| {
            this.child(Tag::new().outline().xsmall().child(crate::views::tag_text(
                ("bucket-killed", bucket.id as u32),
                "killed",
                "killed",
            )))
        })
        // The implicit root has no weight of its own to show (it is 1).
        .when_some(bucket, |this, bucket| {
            this.child(Tag::new().xsmall().child(crate::views::tag_text(
                ("bucket-weight", bucket.id as u32),
                format!("\u{d7}{}", bucket.weight),
                format!("weight {}", bucket.weight),
            )))
        })
        .into_any_element()
}

/// The content of a sequence row: identifier, title, head and state tags
/// (spec 08 §Work buckets).
fn sequence_content(
    model: &BucketModel,
    root_id: &str,
    depth: usize,
    cx: &mut Context<BucketsView>,
) -> AnyElement {
    let Some(sequence) = model.sequence(root_id) else {
        return div().into_any_element();
    };
    let idle = sequence.is_idle();

    h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .pl(rems(depth as f32))
        .text_sm()
        .child(disclosure(None, cx))
        .child(
            Icon::new(IconName::SquareCheck)
                .small()
                .text_color(cx.theme().muted_foreground),
        )
        .child(
            // The identifiers share a lane, so the titles start on one column.
            div()
                .flex_shrink_0()
                .min_w(rems(4.5))
                .font_family(cx.theme().mono_font_family.clone())
                .font_weight(FontWeight::MEDIUM)
                .when(idle, |this| this.text_color(cx.theme().muted_foreground))
                .child(SharedString::from(sequence.identifier.clone())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .when(idle, |this| this.text_color(cx.theme().muted_foreground))
                .child(SharedString::from(sequence.title.clone())),
        )
        .when_some(sequence.head.clone(), |this, head| {
            this.child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::new(IconName::ArrowRight).xsmall())
                    .child(SharedString::from(head.identifier)),
            )
        })
        .when_some(sequence.account.clone(), |this, account| {
            this.child(crate::views::account_tag(&account))
        })
        .when_some(sequence.project_name.clone(), |this, project| {
            this.child(crate::views::project_tag(
                "seq-row-project",
                &sequence.identifier,
                &project,
            ))
        })
        .when(sequence.hard_deadline().is_some(), |this| {
            this.child(Tag::danger().xsmall().child("Hard"))
        })
        // The ticket this machine is working on now (spec 08 §Quick actions).
        .when_some(
            model
                .working()
                .filter(|work| work.ticket == sequence.identifier),
            |this, work| {
                this.child(crate::quick_actions::working_tag(
                    &sequence.identifier,
                    work.started,
                    model.now(),
                ))
            },
        )
        .when_some(sequence.snoozed_until, |this, until| {
            this.child(crate::quick_actions::snoozed_tag(
                crate::quick_actions::snoozed_tag_id(&sequence.identifier),
                &sequence.identifier,
                until,
                model.tz(),
            ))
        })
        .when(idle && sequence.snoozed_until.is_none(), |this| {
            this.child(Tag::new().outline().xsmall().child("idle"))
        })
        .into_any_element()
}

/// The lane every row keeps for the disclosure control, so that names line up
/// whether or not a bucket has children (Design Guides §Alignment details).
fn disclosure(expandable: Option<(i32, bool)>, cx: &mut Context<BucketsView>) -> AnyElement {
    div()
        .w_5()
        .flex()
        .items_center()
        .justify_center()
        .when_some(expandable, |this, (id, expanded)| {
            this.child(
                Button::new(("bucket-toggle", id as u32))
                    .ghost()
                    .xsmall()
                    .tab_stop(false)
                    .accessibility_label(if expanded { "Collapse" } else { "Expand" })
                    .icon(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_expanded(id, cx))),
            )
        })
        .into_any_element()
}

/// The accessible name of a row.
fn accessibility_label(model: &BucketModel, row: &RowId) -> SharedString {
    match row {
        RowId::Root => SharedString::from("Root"),
        RowId::Bucket(id) => model
            .bucket(*id)
            .map(|bucket| SharedString::from(bucket.name.clone()))
            .unwrap_or_default(),
        RowId::Sequence(root_id) => model
            .sequence(root_id)
            .map(|sequence| {
                crate::views::ticket_label(
                    &sequence.identifier,
                    &sequence.title,
                    sequence.account.as_deref(),
                )
            })
            .unwrap_or_default(),
    }
}

/// The drag a row starts, or `None` for a row that cannot be dragged (the
/// implicit root, spec 00 §Glossary).
fn drag_for(model: &BucketModel, row: &RowId) -> Option<RowDrag> {
    let label = match row {
        RowId::Root => return None,
        RowId::Bucket(id) => model
            .bucket(*id)
            .map(|bucket| SharedString::from(bucket.name.clone()))
            .unwrap_or_default(),
        RowId::Sequence(root_id) => model
            .sequence(root_id)
            .map(|sequence| SharedString::from(sequence.identifier.clone()))
            .unwrap_or_default(),
    };
    Some(RowDrag {
        source: row.clone(),
        label,
    })
}

/// Where a drop on `row` lands, given the pointer's zone (spec 08 §Work
/// buckets). `None` when the drag is refused there.
pub(super) fn drop_target_for(
    model: &BucketModel,
    row: &RowId,
    zone: RowZone,
    drag: &RowDrag,
) -> Option<DropTarget> {
    let target = match (row, zone) {
        // The implicit root has no siblings: a drop on it always moves to the
        // root (spec 08 §Work buckets).
        (RowId::Root, _) => DropTarget::Into(None),
        // The middle of a bucket row goes *inside* that bucket; the middle of a
        // sequence row goes inside the bucket the sequence lives in.
        (RowId::Bucket(id), RowZone::Middle) => DropTarget::Into(Some(*id)),
        (RowId::Sequence(_), RowZone::Middle) => DropTarget::Into(model.parent_of(row)?),
        (row, RowZone::Upper) => DropTarget::Order {
            row: row.clone(),
            after: false,
        },
        (row, RowZone::Lower) => DropTarget::Order {
            row: row.clone(),
            after: true,
        },
    };
    let parent = match &target {
        DropTarget::Into(bucket) => *bucket,
        DropTarget::Order { row, .. } => model.parent_of(row)?,
    };
    model.can_hold(drag.source(), parent).then_some(target)
}

/// The context menu of a row (spec 08 §Work buckets).
fn row_menu(
    menu: PopupMenu,
    row: &RowId,
    view: Entity<BucketsView>,
    _window: &mut Window,
    _cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let new_sub_bucket = |bucket: Option<i32>, view: Entity<BucketsView>| {
        PopupMenuItem::new("New sub-bucket")
            .icon(Icon::new(IconName::Plus))
            .on_click(move |_, window, cx| {
                let view = view.downgrade();
                let _ = view.update(cx, |view, cx| view.create_bucket(bucket, window, cx));
            })
    };

    match row {
        RowId::Root => menu.item(new_sub_bucket(None, view)),
        RowId::Bucket(id) => {
            let id = *id;
            let rename = view.downgrade();
            let delete = view.downgrade();
            menu.item(new_sub_bucket(Some(id), view))
                .item(
                    PopupMenuItem::new("Rename")
                        .icon(Icon::new(IconName::Pencil))
                        .on_click(move |_, window, cx| {
                            let _ = rename.update(cx, |view, cx| {
                                view.select(Some(RowId::Bucket(id)), window, cx);
                                view.edit_name(window, cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Delete\u{2026}")
                        .icon(Icon::new(IconName::Trash))
                        .on_click(move |_, window, cx| {
                            let _ =
                                delete.update(cx, |view, cx| view.confirm_delete(id, window, cx));
                        }),
                )
        }
        RowId::Sequence(root_id) => {
            let root_id = root_id.clone();
            let to_triage = view.downgrade();
            menu.item(
                PopupMenuItem::new("Move to triage")
                    .icon(Icon::new(IconName::ArrowRightLeft))
                    .on_click(move |_, window, cx| {
                        let root_id = root_id.clone();
                        let _ = to_triage
                            .update(cx, |view, cx| view.move_to_triage(root_id, window, cx));
                    }),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::demo;
    use crate::views::buckets::model::BucketModel;
    use gpui_kit::size;

    fn bounds(top: f32, height: f32) -> Bounds<Pixels> {
        Bounds {
            origin: gpui_kit::point(px(0.), px(top)),
            size: size(px(200.), px(height)),
        }
    }

    #[test]
    fn the_quarters_of_a_row_split_it_into_three_zones() {
        let row = bounds(100., 40.);
        assert_eq!(row_zone(row, px(100.)), RowZone::Upper, "the top edge");
        assert_eq!(row_zone(row, px(109.)), RowZone::Upper, "just inside 25 %");
        assert_eq!(row_zone(row, px(110.)), RowZone::Middle, "the 25 % line");
        assert_eq!(row_zone(row, px(120.)), RowZone::Middle, "the center");
        assert_eq!(row_zone(row, px(130.)), RowZone::Middle, "the 75 % line");
        assert_eq!(row_zone(row, px(131.)), RowZone::Lower, "just inside it");
        assert_eq!(row_zone(row, px(140.)), RowZone::Lower, "the bottom edge");
        // A row without height has no quarters to tell apart.
        assert_eq!(row_zone(bounds(100., 0.), px(100.)), RowZone::Middle);
    }

    async fn demo_model() -> BucketModel {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");
        let data = crate::data::BucketData::load(&db, &demo::settings(), demo::now())
            .await
            .expect("bucket data");
        BucketModel::new(data)
    }

    fn bucket_id(model: &BucketModel, name: &str) -> i32 {
        model
            .buckets()
            .iter()
            .find(|bucket| bucket.name == name)
            .expect("the demo has that bucket")
            .id
    }

    fn drag_of(model: &BucketModel, row: &RowId) -> RowDrag {
        drag_for(model, row).expect("the row can be dragged")
    }

    #[tokio::test]
    async fn the_middle_of_a_bucket_row_drops_inside_that_bucket() {
        let model = demo_model().await;
        let clients = RowId::Bucket(bucket_id(&model, "Clients"));
        let drag = drag_of(&model, &RowId::Sequence(demo::issue_id("REMY-5")));

        assert_eq!(
            drop_target_for(&model, &clients, RowZone::Middle, &drag),
            Some(DropTarget::Into(Some(bucket_id(&model, "Clients")))),
            "a drop in the middle of a bucket goes into it"
        );
        assert_eq!(
            drop_target_for(&model, &clients, RowZone::Upper, &drag),
            Some(DropTarget::Order {
                row: clients.clone(),
                after: false
            })
        );
        assert_eq!(
            drop_target_for(&model, &clients, RowZone::Lower, &drag),
            Some(DropTarget::Order {
                row: clients.clone(),
                after: true
            })
        );
    }

    #[tokio::test]
    async fn a_drop_on_the_root_row_or_the_background_moves_to_the_root() {
        let model = demo_model().await;
        let drag = drag_of(&model, &RowId::Sequence(demo::issue_id("KFF-300")));
        for zone in [RowZone::Upper, RowZone::Middle, RowZone::Lower] {
            assert_eq!(
                drop_target_for(&model, &RowId::Root, zone, &drag),
                Some(DropTarget::Into(None)),
                "the implicit root has no siblings"
            );
        }
    }

    #[tokio::test]
    async fn the_middle_of_a_sequence_row_drops_into_its_own_bucket() {
        let model = demo_model().await;
        let sequence = RowId::Sequence(demo::issue_id("GAZ-100"));
        let primagaz = bucket_id(&model, "Primagaz");
        let drag = drag_of(&model, &RowId::Sequence(demo::issue_id("REMY-5")));

        assert_eq!(
            drop_target_for(&model, &sequence, RowZone::Middle, &drag),
            Some(DropTarget::Into(Some(primagaz)))
        );
    }

    #[tokio::test]
    async fn a_bucket_cannot_be_dropped_into_itself_or_a_descendant() {
        let model = demo_model().await;
        let clients = RowId::Bucket(bucket_id(&model, "Clients"));
        let drag = drag_of(&model, &clients);

        // No highlight, and no drop: the drag is refused there.
        assert_eq!(
            drop_target_for(&model, &clients, RowZone::Middle, &drag),
            None
        );
        let primagaz = RowId::Bucket(bucket_id(&model, "Primagaz"));
        assert_eq!(
            drop_target_for(&model, &primagaz, RowZone::Middle, &drag),
            None,
            "a descendant is refused too"
        );
        assert_eq!(
            drop_target_for(&model, &primagaz, RowZone::Upper, &drag),
            None,
            "and so is a slot between its children, which is still inside it"
        );

        // A sibling bucket is a fine target.
        let internal = RowId::Bucket(bucket_id(&model, "Internal"));
        assert_eq!(
            drop_target_for(&model, &internal, RowZone::Middle, &drag),
            Some(DropTarget::Into(Some(bucket_id(&model, "Internal"))))
        );
    }

    #[tokio::test]
    async fn only_rows_that_can_move_start_a_drag() {
        let model = demo_model().await;
        assert!(drag_for(&model, &RowId::Root).is_none(), "Root stays");
        let clients = RowId::Bucket(bucket_id(&model, "Clients"));
        let drag = drag_of(&model, &clients);
        assert_eq!(drag.source(), &clients);
        assert_eq!(drag.label, "Clients", "the drag carries what it moves");
    }
}
