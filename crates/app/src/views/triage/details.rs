//! The details pane of the Triage tab (spec 08: "details on the right").
//!
//! It shows the selected sequence: where the root ticket lives in Linear, its
//! state, priority, labels and deadline, its Markdown description, and the
//! sequence's own members flattened with the head highlighted.

use autosched_core::issue::StateType;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    link::Link,
    menu::ContextMenuExt as _,
    scroll::ScrollableElement as _,
    tag::Tag,
    text::TextView,
    v_flex,
};
use gpui_kit::{
    AnyElement, ClickEvent, Context, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    base::TestSupportExt as _, div, prelude::FluentBuilder as _, rems,
};

use crate::quick_actions;

use super::TriageView;
use super::list::{due_badge, priority_icon, priority_label};
use super::model::{Member, Sequence, TriageData};
use crate::shell::space;

/// Element id of the scrolling details pane.
pub const DETAILS_ID: &str = "triage-details";

/// Element id of the flattened sequence.
const MEMBERS_ID: &str = "triage-sequence";

/// Element id of the details content that carries the quick actions' context
/// menu (spec 08 §Quick actions).
const DETAILS_ACTIONS_ID: &str = "triage-details-actions";

/// Element id of the **Locate in buckets** button (spec 08 §Triage).
pub const LOCATE_IN_BUCKETS_ID: &str = "locate-in-buckets";

/// Element id of the Linear link of a sequence's root.
fn link_id(root_id: &str) -> ElementId {
    (ElementId::from("issue-link"), root_id.to_owned()).into()
}

/// Element id of the Markdown description of a sequence's root.
fn description_id(root_id: &str) -> ElementId {
    (ElementId::from("triage-description"), root_id.to_owned()).into()
}

/// Element id of one member row of the flattened sequence.
fn member_id(identifier: &str) -> ElementId {
    (ElementId::from("triage-member"), identifier.to_owned()).into()
}

impl TriageView {
    /// The details pane: the selected sequence, or how to select one.
    pub(super) fn render_details(
        &self,
        data: &TriageData,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let row = self
            .selected
            .as_deref()
            .and_then(|root_id| data.sequence(root_id));

        let content = match row {
            Some(row) => self.render_sequence(row, cx),
            None => div()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Select a ticket to see its details.")
                .into_any_element(),
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scrollbar()
            // The identity stays on the content, not on the scrolling wrapper:
            // a scrollable wrapper hides the identity of the element it wraps
            // (Design Guides §Layout patterns), which is what the UI tests and
            // the screenshot driver find the pane by.
            .child(
                v_flex()
                    .id(DETAILS_ID)
                    .role(Role::Region)
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .child(content),
            )
    }

    /// Everything the tab knows about one sequence, in reading order.
    fn render_sequence(&self, row: &Sequence, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let locate_identifier = row.identifier.clone();
        let locate = row.in_buckets;
        let menu_issue = row.quick.clone();
        let tz = crate::views::timezone(&self.services.settings());

        v_flex()
            // The whole pane carries the quick actions: a right click anywhere
            // in the ticket offers the same commands as its buttons
            // (spec 08 §Quick actions).
            .id(DETAILS_ACTIONS_ID)
            .context_menu(move |menu, _, _| quick_actions::menu(menu, &menu_issue))
            .w_full()
            .min_w_0()
            // A measure wide enough for a code sample, narrow enough to read:
            // the pane can be stretched across the window, the text cannot.
            .max_w(rems(52.))
            .gap(rems(space::SECTION_GAP))
            .p(rems(space::PANE_PAD))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(rems(space::GROUP_GAP))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .gap(rems(space::GROUP_GAP))
                            .items_center()
                            .child(
                                Link::new(link_id(&row.root_id))
                                    .href(SharedString::from(row.url.clone()))
                                    .text_sm()
                                    .child(SharedString::from(row.identifier.clone())),
                            )
                            .child(
                                Tag::secondary()
                                    .xsmall()
                                    .child(SharedString::from(row.team_key.clone())),
                            )
                            .when_some(row.quick.snoozed_until, |this, until| {
                                this.child(crate::quick_actions::snoozed_tag(
                                    (
                                        ElementId::from("triage-details-snoozed"),
                                        row.identifier.clone(),
                                    ),
                                    &row.identifier,
                                    until,
                                    tz,
                                ))
                            })
                            .when_some(row.project_name.clone(), |this, project| {
                                this.child(crate::views::project_tag(
                                    "triage-details-project",
                                    &row.identifier,
                                    &project,
                                ))
                            })
                            // A ticket of a placed sub-sequence is in the tree
                            // even though its own sequence waits in triage
                            // (spec 03 §Triage set): the command is offered
                            // exactly then.
                            .when(locate, |this| {
                                this.child(
                                    Button::new(LOCATE_IN_BUCKETS_ID)
                                        .ghost()
                                        .xsmall()
                                        .label("Locate in buckets")
                                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                            cx.emit(super::TriageEvent::ShowInBuckets {
                                                identifier: locate_identifier.clone(),
                                            });
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_lg()
                            .font_semibold()
                            .child(SharedString::from(row.title.clone())),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(Icon::new(state_icon(row.state, row.in_review)).xsmall())
                                    .child(SharedString::from(row.state_name.clone())),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(Icon::new(priority_icon(row.priority)).xsmall())
                                    .child(priority_label(row.priority)),
                            )
                            .when_some(row.due, |this, due| this.child(due_badge(due, cx)))
                            .when(!row.labels.is_empty(), |this| {
                                this.child(h_flex().flex_wrap().gap_1().children(
                                    row.labels.iter().map(|label| {
                                        Tag::secondary()
                                            .xsmall()
                                            .child(SharedString::from(label.clone()))
                                    }),
                                ))
                            }),
                    )
                    .child(quick_actions::action_row(
                        &row.quick,
                        &quick_actions::hard_deadline_label(&self.services),
                        cx.weak_entity(),
                    )),
            )
            .child(self.render_description(row, cx))
            .child(self.render_members(row, cx))
            .into_any_element()
    }

    /// The Markdown description of the sequence's root (spec 08: `TextView`
    /// markdown).
    fn render_description(&self, row: &Sequence, cx: &mut Context<Self>) -> AnyElement {
        let body = match &row.description {
            Some(markdown) if !markdown.trim().is_empty() => {
                TextView::markdown(description_id(&row.root_id), markdown.clone())
                    .text_sm()
                    .into_any_element()
            }
            _ => div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("No description.")
                .into_any_element(),
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap(rems(space::BLOCK_GAP))
            .child(section_title("Description", cx))
            .child(body)
            .into_any_element()
    }

    /// The flattened sequence: members indented by depth, the head highlighted.
    fn render_members(&self, row: &Sequence, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .min_w_0()
            .gap(rems(space::BLOCK_GAP))
            .child(section_title("Sequence", cx))
            .child(
                v_flex()
                    .id(MEMBERS_ID)
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .children(
                        row.members
                            .iter()
                            .map(|member| self.render_member(member, cx)),
                    ),
            )
            .into_any_element()
    }

    /// One member of the sequence.
    fn render_member(&self, member: &Member, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();

        h_flex()
            .id(member_id(&member.identifier))
            .test_support()
            .min_w_0()
            .gap_2()
            .items_center()
            .py_1()
            .pr_2()
            // The row itself is indented, so the head's highlight starts at
            // its own level instead of spanning the pane.
            .ml(rems(0.5 + member.depth as f32))
            .rounded(theme.radius)
            .text_sm()
            .when(member.is_head, |this| this.bg(theme.accent).font_medium())
            .when(!member.is_head, |this| {
                this.text_color(theme.muted_foreground)
            })
            .child(
                Icon::new(state_icon(member.state, member.in_review))
                    .xsmall()
                    .text_color(state_color(member.state, cx)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(member.identifier.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_ellipsis()
                    .child(SharedString::from(member.title.clone())),
            )
            .when_some(member.snoozed_until, |this, until| {
                this.child(crate::quick_actions::snoozed_tag(
                    (
                        ElementId::from("triage-member-snoozed"),
                        member.identifier.clone(),
                    ),
                    &member.identifier,
                    until,
                    crate::views::timezone(&self.services.settings()),
                ))
            })
            .into_any_element()
    }
}

/// The state icon of a member (spec 08: "state icons").
fn state_icon(state: StateType, in_review: bool) -> IconName {
    if in_review {
        return IconName::Eye;
    }
    match state {
        StateType::Triage => IconName::Inbox,
        StateType::Backlog => IconName::Dash,
        StateType::Unstarted => IconName::Square,
        StateType::Started => IconName::LoaderCircle,
        StateType::Completed => IconName::CircleCheck,
        StateType::Canceled | StateType::Duplicate => IconName::CircleX,
    }
}

/// The colour of a state icon: only the two states that change how a ticket is
/// read — completed and canceled — take a colour of their own.
fn state_color(state: StateType, cx: &Context<TriageView>) -> Hsla {
    match state {
        StateType::Completed => cx.theme().success,
        StateType::Canceled | StateType::Duplicate => cx.theme().muted_foreground,
        _ => cx.theme().foreground,
    }
}

/// A muted section title inside the details pane.
fn section_title(title: &'static str, cx: &Context<TriageView>) -> impl IntoElement + use<> {
    div()
        .text_xs()
        .font_medium()
        .text_color(cx.theme().muted_foreground)
        .child(title)
}
