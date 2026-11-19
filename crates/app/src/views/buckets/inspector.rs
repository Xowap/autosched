//! The Work buckets tab's inspector: the selected bucket's fields and
//! aggregates, or the selected sequence's details (`docs/spec/08-ui.md` §Work
//! buckets).
//!
//! The bucket inspector owns the two editable fields (name and weight) and the
//! aggregates of the bucket's subtree. The sequence inspector is the reading
//! side of a placement: state, estimate, worked time per member, and the
//! deadline with the urgency the scheduler would give it.

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::empty::{
    Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle,
};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::link::Link;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div,
    prelude::FluentBuilder as _, rems,
};

use autosched_core::issue::StateType;
use autosched_core::sequence::Deadline;

use crate::data::RowId;
use crate::shell::space;
use crate::views::buckets::model::{BucketModel, PlacedSequence, SequenceMember};
use crate::views::buckets::{
    BUCKET_DELETE_ID, BUCKET_INSPECTOR_ID, BUCKET_NAME_ID, BUCKET_WEIGHT_ID, BucketsView,
    INSPECTOR_SCROLL_ID, RETRY_ID, SEQ_INSPECTOR_ID, SEQ_TO_TRIAGE_ID, member_row_id,
};

/// Lane a member row keeps for its state name, so the states line up on every
/// row (Design Guides §Alignment details).
const MEMBER_STATE_LANE: f32 = 5.;

/// Lane a member row keeps for its identifier, so the titles start on one
/// column whether or not a member is nested.
const IDENTIFIER_LANE: f32 = 4.5;

/// Lane a member row keeps for the `head` tag, so that the tag never takes the
/// room of the title it sits beside (Design Guides §Alignment details: "keep
/// trailing row actions and disclosure indicators in fixed-width lanes").
const MEMBER_HEAD_LANE: f32 = 3.;

/// The inspector of the selected row (spec 08 §Work buckets).
///
/// The panel scrolls; the action that applies to the whole selection (Delete
/// bucket, Move to triage) is a footer under it, so it stays where the user can
/// reach it however long the panel got (Design Guides §Layout patterns: "a
/// footer may present actions that apply to the whole surface").
pub(super) fn render_inspector(
    view: &BucketsView,
    model: &BucketModel,
    cx: &mut Context<BucketsView>,
) -> AnyElement {
    let (body, action) = match view.selection() {
        Some(RowId::Bucket(id)) => model
            .bucket(*id)
            .map(|bucket| {
                let id = bucket.id;
                render_bucket(view, model, id, cx)
            })
            .unwrap_or_else(|| (render_nothing(cx), None)),
        Some(RowId::Root) => render_bucket(view, model, super::tree::ROOT_ROW_ID, cx),
        Some(RowId::Sequence(root_id)) => model
            .sequence(root_id)
            .map(|sequence| render_sequence(view, model, sequence, cx))
            .unwrap_or_else(|| (render_nothing(cx), None)),
        None => (render_nothing(cx), None),
    };

    let mut inspector = v_flex().size_full().min_h_0().child(
        div()
            .id(INSPECTOR_SCROLL_ID)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(body),
    );
    if let Some(action) = action {
        inspector = inspector.child(
            h_flex()
                .flex_shrink_0()
                .px(rems(space::PANE_PAD))
                .py(rems(space::BLOCK_GAP))
                .border_t_1()
                .border_color(cx.theme().border)
                .child(action),
        );
    }
    inspector.into_any_element()
}

/// The panel of a bucket and its one command (spec 08 §Work buckets
/// inspector).
#[allow(clippy::type_complexity)]
fn render_bucket(
    view: &BucketsView,
    model: &BucketModel,
    id: i32,
    cx: &mut Context<BucketsView>,
) -> (AnyElement, Option<AnyElement>) {
    let is_root = id == super::tree::ROOT_ROW_ID;
    let bucket = model.bucket(id);
    let stats = model.stats((!is_root).then_some(id));
    let name = bucket
        .map(|bucket| bucket.name.clone())
        .unwrap_or_else(|| "Root".to_owned());

    let mut panel = div()
        .id(BUCKET_INSPECTOR_ID)
        .test_support()
        .flex()
        .flex_col()
        .gap(rems(space::SECTION_GAP))
        .p(rems(space::PANE_PAD))
        .child(section_title("Bucket", cx))
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .child(name),
        )
        .when(is_root, |this| {
            this.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Buckets and sequences that are not in a bucket."),
            )
        });

    if !is_root {
        panel = panel
            .child(field("Name", BUCKET_NAME_ID, &view.name_input, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(rems(space::LABEL_GAP))
                    .child(field("Weight", BUCKET_WEIGHT_ID, &view.weight_input, cx))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("0 kills this bucket"),
                    ),
            );
    }
    panel = panel.child(stats_section(stats, cx));

    // The implicit root cannot be deleted: it is not a bucket.
    let delete = (!is_root).then(|| {
        Button::new(BUCKET_DELETE_ID)
            .danger()
            .label("Delete bucket\u{2026}")
            .on_click(cx.listener(move |this, _, window, cx| this.confirm_delete(id, window, cx)))
            .into_any_element()
    });
    (panel.into_any_element(), delete)
}

/// The aggregates of a bucket's subtree (spec 08 §Work buckets inspector).
fn stats_section(stats: crate::views::buckets::model::BucketStats, cx: &App) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(rems(space::BLOCK_GAP))
        .child(section_title("Subtree", cx))
        .child(stat_row("Sequences", stats.sequences.to_string(), cx))
        .child(stat_row(
            "Schedulable heads",
            stats.schedulable_heads.to_string(),
            cx,
        ))
        .child(stat_row(
            "Remaining estimate",
            format_hours(stats.remaining_hours),
            cx,
        ))
        .child(stat_row(
            format!("Worked, last {} days", crate::data::WORKED_WINDOW_DAYS),
            format_hours(stats.worked_hours),
            cx,
        ))
        .into_any_element()
}

/// The panel of a placed sequence and its one command (spec 08 §Work buckets
/// inspector).
#[allow(clippy::type_complexity)]
fn render_sequence(
    view: &BucketsView,
    model: &BucketModel,
    sequence: &PlacedSequence,
    cx: &mut Context<BucketsView>,
) -> (AnyElement, Option<AnyElement>) {
    let quick = model.quick_issue(&sequence.root_id);
    let menu_issue = quick.clone();
    let panel = div()
        .id(SEQ_INSPECTOR_ID)
        .test_support()
        .flex()
        .flex_col()
        // The inspector carries the same quick actions as the tree's rows
        // (spec 08 §Quick actions).
        .context_menu(move |menu, _, _| match &menu_issue {
            Some(issue) => crate::quick_actions::menu(menu, issue),
            None => menu,
        })
        .gap(rems(space::SECTION_GAP))
        .p(rems(space::PANE_PAD))
        .child(section_title("Sequence", cx))
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .child(sequence.title.clone()),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap(rems(space::GROUP_GAP))
                .child(
                    Link::new(link_id(&sequence.identifier))
                        .href(sequence.url.clone())
                        .child(sequence.identifier.clone()),
                )
                .when_some(sequence.project_name.clone(), |this, project| {
                    this.child(crate::views::project_tag(
                        "inspector-project",
                        &sequence.identifier,
                        &project,
                    ))
                })
                .when_some(sequence.snoozed_until, |this, until| {
                    this.child(crate::quick_actions::snoozed_tag(
                        (
                            ElementId::from("inspector-snoozed"),
                            sequence.identifier.clone(),
                        ),
                        &sequence.identifier,
                        until,
                        model.tz(),
                    ))
                })
                .child(
                    h_flex()
                        .gap(rems(space::LABEL_GAP))
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(state_icon(sequence.state_type, cx))
                        .child(sequence.state_name.clone()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "Priority: {}",
                            autosched_core::issue::priority_label(sequence.priority)
                                .unwrap_or("None")
                        )),
                ),
        )
        .when(!sequence.labels.is_empty(), |this| {
            this.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("Labels: {}", sequence.labels.join(", "))),
            )
        })
        .when_some(quick, |this, issue| {
            this.child(crate::quick_actions::action_row(
                &issue,
                &crate::quick_actions::hard_deadline_label(&view.services),
                cx.weak_entity(),
            ))
        })
        .child(work_section(sequence, cx))
        .child(deadline_section(model, sequence, cx))
        .child(members_section(model, sequence, cx));

    let move_to_triage = Button::new(SEQ_TO_TRIAGE_ID)
        .label("Move to triage")
        .on_click(cx.listener(|this, _, window, cx| {
            if let Some(RowId::Sequence(root_id)) = this.selection().cloned() {
                this.move_to_triage(root_id, window, cx);
            }
        }))
        .into_any_element();

    (panel.into_any_element(), Some(move_to_triage))
}

/// The head and the estimate of a sequence.
fn work_section(sequence: &PlacedSequence, cx: &App) -> AnyElement {
    let head = match &sequence.head {
        Some(head) => format!(
            "{} ({})",
            head.identifier,
            format_hours(head.remaining_hours)
        ),
        None => "None: the sequence is idle".to_owned(),
    };
    div()
        .flex()
        .flex_col()
        .gap(rems(space::BLOCK_GAP))
        .child(section_title("Work", cx))
        .child(stat_row("Next up", head, cx))
        .child(stat_row(
            "Remaining",
            format_hours(sequence.remaining_hours),
            cx,
        ))
        .child(stat_row("Worked", format_hours(sequence.worked_hours), cx))
        .into_any_element()
}

/// The deadlines of a sequence and the urgency the scheduler would give it
/// (spec 08 §Work buckets: "deadline + urgency").
fn deadline_section(model: &BucketModel, sequence: &PlacedSequence, cx: &App) -> AnyElement {
    let mut section = div()
        .flex()
        .flex_col()
        .gap(rems(space::BLOCK_GAP))
        .child(section_title("Deadline", cx));

    if sequence.deadlines.is_empty() {
        return section
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("None"),
            )
            .into_any_element();
    }

    for deadline in &sequence.deadlines {
        section = section.child(deadline_row(model, *deadline, sequence, cx));
    }
    section
        .child(stat_row(
            "Urgency",
            format!("{:.1}", model.urgency_of(sequence)),
            cx,
        ))
        .into_any_element()
}

/// One deadline: how hard it is, when it is, how much focus time is left before
/// it, and how much work the sequence still needs.
fn deadline_row(
    model: &BucketModel,
    deadline: Deadline,
    sequence: &PlacedSequence,
    cx: &App,
) -> AnyElement {
    let days = model.days_until(deadline.date);
    let relative = match days {
        0 => "today".to_owned(),
        1 => "in 1 day".to_owned(),
        days if days > 0 => format!("in {days} days"),
        -1 => "1 day late".to_owned(),
        days => format!("{} days late", -days),
    };
    let focus = model.focus_hours(deadline.date);

    h_flex()
        .gap_2()
        .items_center()
        .child(if deadline.hard {
            Tag::danger().xsmall().child("Hard")
        } else {
            Tag::new().outline().xsmall().child("Soft")
        })
        .child(
            div()
                .text_sm()
                .child(format!("{} ({relative})", deadline.date.format("%Y-%m-%d"))),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!(
                    "{} focus hours left, {} to go",
                    format_hours(focus),
                    format_hours(sequence.remaining_hours)
                )),
        )
        .into_any_element()
}

/// Every member of the sequence, with its state, estimate and worked hours
/// (spec 08 §Work buckets inspector).
fn members_section(model: &BucketModel, sequence: &PlacedSequence, cx: &App) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(rems(space::LABEL_GAP))
        .child(section_title("Members", cx))
        .children(
            sequence
                .members
                .iter()
                .map(|member| member_row(member, model.tz(), cx)),
        )
        .into_any_element()
}

/// One member of a sequence: two lines, as the triage rows are.
///
/// The first line carries what identifies the member (identifier, title), the
/// second what it costs (its state, its estimate, its worked time). The
/// alternative — one line with fixed lanes for the state and the figures —
/// leaves the title about eighty pixels in a pane this wide, which is where the
/// titles become ellipses; here the title has the whole line and the figure
/// lane still lines up down the list (Design Guides §Alignment details).
fn member_row(member: &SequenceMember, tz: chrono_tz::Tz, cx: &App) -> AnyElement {
    let worked = match member.estimate_hours {
        Some(estimate) => format!(
            "est {} \u{b7} worked {}",
            format_hours(estimate),
            format_hours(member.worked_hours)
        ),
        None => format!(
            "no estimate \u{b7} worked {}",
            format_hours(member.worked_hours)
        ),
    };

    v_flex()
        .id(member_row_id(&member.identifier))
        .test_support()
        .w_full()
        .min_w_0()
        .gap(rems(space::LABEL_GAP))
        .py(rems(space::LABEL_GAP))
        .pl(rems(member.depth as f32))
        .text_sm()
        .when(member.is_done_ish, |this| {
            this.text_color(cx.theme().muted_foreground)
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(rems(space::GROUP_GAP))
                .items_center()
                .child(state_icon(member.state_type, cx))
                .child(
                    // The identifiers share a lane, so the titles start on one
                    // column whether or not a member is nested.
                    div()
                        .flex_shrink_0()
                        .w(rems(IDENTIFIER_LANE))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(member.identifier.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(member.title.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .w(rems(MEMBER_HEAD_LANE))
                        .flex()
                        .justify_center()
                        .when(member.is_head, |this| {
                            this.child(Tag::new().xsmall().child("head"))
                        }),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(rems(space::GROUP_GAP))
                .items_center()
                .pl(rems(space::LABEL_GAP))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    div()
                        .flex_shrink_0()
                        .w(rems(MEMBER_STATE_LANE))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(member.state_name.clone()),
                )
                .child(div().flex_1().min_w_0())
                .when_some(member.snoozed_until, |this, until| {
                    this.child(crate::quick_actions::snoozed_tag(
                        (
                            ElementId::from("inspector-member-snoozed"),
                            member.identifier.clone(),
                        ),
                        &member.identifier,
                        until,
                        tz,
                    ))
                })
                .when_some(member.account.clone(), |this, account| {
                    this.child(crate::views::account_tag(&account))
                })
                .child(div().flex_shrink_0().text_right().child(worked)),
        )
        .into_any_element()
}

/// The state of an issue as an icon, next to the state's own name so that the
/// state is never carried by colour or shape alone.
fn state_icon(state_type: StateType, cx: &App) -> AnyElement {
    let icon = match state_type {
        StateType::Completed => IconName::CircleCheck,
        StateType::Canceled | StateType::Duplicate => IconName::CircleSlash,
        StateType::Started => IconName::LoaderCircle,
        StateType::Triage | StateType::Backlog => IconName::CircleDashed,
        StateType::Unstarted => IconName::Circle,
    };
    let color = match state_type {
        StateType::Completed => cx.theme().success,
        StateType::Started => cx.theme().foreground,
        _ => cx.theme().muted_foreground,
    };
    Icon::new(icon)
        .xsmall()
        .flex_shrink_0()
        .text_color(color)
        .into_any_element()
}

/// The panel of an inspector without a selection.
fn render_nothing(cx: &App) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_8()
        .text_sm()
        .text_center()
        .text_color(cx.theme().muted_foreground)
        .child("Select a bucket or a sequence to see what it holds.")
        .into_any_element()
}

/// The tab when its rows could not be loaded (spec 08 §Async & state rules: an
/// error says what happened and how to try again).
pub(super) fn render_failed(message: &str, cx: &mut Context<BucketsView>) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_8()
        .child(
            Empty::new()
                .header(
                    EmptyHeader::new()
                        .media(
                            EmptyMedia::new()
                                .with_variant(EmptyMediaVariant::Icon)
                                .child(Icon::new(IconName::TriangleAlert)),
                        )
                        .title(EmptyTitle::new().child("Couldn't load the buckets"))
                        .description(EmptyDescription::new().child(message.to_owned())),
                )
                .content(
                    EmptyContent::new().child(
                        Button::new(RETRY_ID)
                            .label("Retry")
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                    ),
                ),
        )
        .into_any_element()
}

/// Element id of the sequence's Linear link.
fn link_id(identifier: &str) -> gpui_kit::ElementId {
    gpui_kit::ElementId::from((
        gpui_kit::ElementId::from("sequence-link"),
        identifier.to_owned(),
    ))
}

/// A field: its label and the input it names.
fn field(
    label: &'static str,
    id: &'static str,
    state: &Entity<InputState>,
    cx: &App,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(rems(space::LABEL_GAP))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(Input::new(state).id(id).w_full())
        .into_any_element()
}

/// A label/value row: labels lead, numbers follow (Design Guides §Alignment
/// details).
fn stat_row(label: impl Into<SharedString>, value: String, cx: &App) -> AnyElement {
    h_flex()
        .justify_between()
        .gap_2()
        .text_sm()
        .child(
            div()
                .flex_shrink_0()
                .text_color(cx.theme().muted_foreground)
                .child(label.into()),
        )
        .child(div().text_right().child(value))
        .into_any_element()
}

/// A section heading: a quiet eyebrow above the values it names.
fn section_title(title: &'static str, cx: &App) -> AnyElement {
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().muted_foreground)
        .child(title)
        .into_any_element()
}

/// Whole hours with one decimal, or "0 h" (spec 08 shows hour figures as
/// hours, never as raw floats).
fn format_hours(hours: f64) -> String {
    if hours <= 0.0 {
        return "0 h".to_owned();
    }
    format!("{hours:.1} h")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hour_figures_read_as_hours() {
        assert_eq!(format_hours(0.0), "0 h");
        assert_eq!(format_hours(-1.0), "0 h");
        assert_eq!(format_hours(0.25), "0.2 h");
        assert_eq!(format_hours(7.94), "7.9 h");
        assert_eq!(format_hours(12.5), "12.5 h");
    }
}
