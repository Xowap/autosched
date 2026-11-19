//! The list pane of the Triage tab: the triage rows (spec 08: "list on the
//! left"), the two commands that act on the selected row, and the optional
//! discarded section.
//!
//! The list is the tab's keyboard owner. Rows are selected through the view's
//! selection (mouse or ↑/↓), so they carry ids and clicks but no focus handles
//! of their own: one focus target and one selection are easier to keep right
//! than one per row.

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    menu::ContextMenuExt as _,
    scroll::Scrollbar,
    tag::Tag,
    v_flex,
};
use gpui_kit::{
    AnyElement, Context, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, base::TestSupportExt as _,
    div, prelude::FluentBuilder as _, rems,
};

use super::model::{Due, Sequence, TriageData, format_hours};
use super::{PANES_ID, TriageView};
use crate::shell::space;

/// Element id of the "Assign to bucket…" button (spec 08).
pub const ASSIGN_BUCKET_ID: &str = "assign-bucket";

/// Element id of the "Discard" button (spec 08).
pub const DISCARD_ID: &str = "discard";

/// Element id of the "Show discarded" toggle (spec 08).
pub const SHOW_DISCARDED_ID: &str = "show-discarded";

/// Element id of the scrolling list itself; the tab's keyboard owner.
pub const LIST_ID: &str = "triage-list";

/// Element id of the discarded section's heading.
const DISCARDED_ID: &str = "triage-discarded";

/// Element id of the empty state (spec 08: "Nothing to triage").
pub const EMPTY_ID: &str = "triage-empty";

/// Element id of the "Connect Linear" button of the empty state
/// (`docs/spec/12-application.md` §2).
pub const CONNECT_LINEAR_ID: &str = "connect-linear";

/// Element id of the triage row of `identifier` (spec 08:
/// `("triage-row", identifier)`).
pub fn row_id(identifier: &str) -> ElementId {
    (ElementId::from("triage-row"), identifier.to_owned()).into()
}

/// Element id of the restore button of a discarded sequence.
pub fn restore_id(identifier: &str) -> ElementId {
    (ElementId::from("restore-sequence"), identifier.to_owned()).into()
}

/// Element id of the estimate tag of the triage row of `identifier`: the
/// figure the estimation job produced (spec 06 §6, spec 08 §Triage).
pub fn estimate_id(identifier: &str) -> ElementId {
    (ElementId::from("triage-estimate"), identifier.to_owned()).into()
}

/// Element id of the row of a discarded sequence.
fn discarded_row_id(identifier: &str) -> ElementId {
    (ElementId::from("discarded-row"), identifier.to_owned()).into()
}

impl TriageView {
    /// The two panes of the tab: the list and the details (spec 08 §Triage,
    /// §Layout & balance).
    pub(super) fn render_panes(
        &self,
        data: &TriageData,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.panes.group(
            PANES_ID,
            vec![
                self.panes
                    .panel(0, window)
                    .child(self.render_list(data, cx)),
                self.panes
                    .panel(1, window)
                    .child(self.render_details(data, cx)),
            ],
        )
    }

    /// The list pane: its commands, the rows of the triage set, and the
    /// discarded sequences when they are shown.
    pub(super) fn render_list(
        &self,
        data: &TriageData,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let selected = self.selected.clone();
        let discarded = data.discarded.as_slice();
        let discarded_shown = self.show_discarded && !discarded.is_empty();
        let rows: Vec<AnyElement> = data
            .sequences
            .iter()
            .map(|row| self.render_row(row, selected.as_deref(), cx))
            .collect();

        // Nothing to list and nothing to reveal: the empty state stands in
        // for the list itself, so it fills the pane instead of floating above
        // an area that can no longer scroll.
        let list: AnyElement = if data.sequences.is_empty() && !discarded_shown {
            v_flex()
                .flex_1()
                .min_h_0()
                .p(rems(space::PANE_PAD))
                .child(self.render_empty(data, cx))
                .into_any_element()
        } else {
            // The rows are the scrolled element's own children, so the scroll
            // handle indexes exactly them; the themed scrollbar is an overlay
            // beside it rather than a child of it (which would shift every
            // index by one).
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .child(
                    v_flex()
                        .id(LIST_ID)
                        .role(Role::List)
                        .test_support()
                        // The keyboard belongs to the list, not to the whole
                        // tab: the picker is a descendant of the tab too, and
                        // its search field must receive its own `a` or `d`.
                        .key_context(super::KEY_CONTEXT)
                        .track_focus(&self.focus_handle)
                        .size_full()
                        .track_scroll(&self.list_scroll)
                        .overflow_y_scroll()
                        .children(rows)
                        .when(discarded_shown, |this| {
                            this.child(
                                div()
                                    .id(DISCARDED_ID)
                                    .test_support()
                                    .flex_shrink_0()
                                    .px(rems(space::ROW_PAD_X))
                                    .pt(rems(space::SECTION_GAP))
                                    .pb(rems(space::LABEL_GAP))
                                    .text_xs()
                                    .font_medium()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Discarded"),
                            )
                            .children(
                                discarded
                                    .iter()
                                    .map(|row| self.render_discarded(row, cx))
                                    .collect::<Vec<_>>(),
                            )
                        }),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .child(Scrollbar::vertical(&self.list_scroll).viewport_from_layout()),
                )
                .into_any_element()
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            // The commands act on a selected row, so they exist with the rows
            // and not before them: an empty triage has nothing to assign or
            // discard, and its empty state says so.
            .when(!data.sequences.is_empty(), |this| {
                this.child(self.render_commands(data, cx))
            })
            .child(list)
            .when(!discarded.is_empty(), |this| {
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .px(rems(space::ROW_PAD_X))
                        .py(rems(space::ROW_PAD_Y))
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            Checkbox::new(SHOW_DISCARDED_ID)
                                .checked(self.show_discarded)
                                .label("Show discarded")
                                .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                    this.show_discarded = *checked;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_right()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(format!(
                                    "{} discarded",
                                    discarded.len()
                                ))),
                        ),
                )
            })
    }

    /// The commands of the tab, above the list they act on. They are drawn
    /// only when the list has rows, so each has a selected row to act on.
    fn render_commands(
        &self,
        data: &TriageData,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        h_flex()
            .flex_shrink_0()
            .gap(rems(space::GROUP_GAP))
            .px(rems(space::ROW_PAD_X))
            .py(rems(space::ROW_PAD_Y))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!(
                        "{} to triage",
                        data.sequences.len()
                    ))),
            )
            .child(self.assign_control(data, cx))
            .child(
                Button::new(DISCARD_ID)
                    .label("Discard")
                    .ghost()
                    .tooltip("Shortcut: d")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.discard_selected(window, cx);
                    })),
            )
    }

    /// One triage row (spec 08: priority, identifier, title, team key, due
    /// date, sub-issues, estimate).
    fn render_row(
        &self,
        row: &Sequence,
        selected: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let is_selected = selected == Some(row.root_id.as_str());
        let root_id = row.root_id.clone();
        let tz = crate::views::timezone(&self.services.settings());

        v_flex()
            .id(row_id(&row.identifier))
            .role(Role::ListItem)
            .aria_label(crate::views::ticket_label(
                &row.identifier,
                &row.title,
                row.account.as_deref(),
            ))
            .aria_selected(is_selected)
            .test_support()
            .w_full()
            .min_w_0()
            // A row keeps its own height: a long list scrolls, it does not
            // squash its rows into the viewport and cut the last ones off
            // (spec 08 §Layout & balance).
            .flex_none()
            .gap(rems(space::LABEL_GAP))
            .px(rems(space::ROW_PAD_X))
            .py(rems(space::ROW_PAD_Y))
            .border_b_1()
            .border_color(theme.border)
            .when(is_selected, |this| {
                this.bg(theme.list_active).text_color(theme.foreground)
            })
            .when(!is_selected, |this| {
                this.hover(|this| this.bg(theme.list_hover))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus_handle.focus(window, cx);
                this.select(&root_id, cx);
            }))
            // The quick actions of the row, without leaving the list
            // (spec 08 §Quick actions): the same commands as the buttons of
            // the details pane.
            .context_menu({
                let issue = row.quick.clone();
                move |menu, _, _| crate::quick_actions::menu(menu, &issue)
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(priority_icon(row.priority)).size_4().text_color(
                        if row.priority == 1 {
                            theme.warning
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_sm()
                            .font_medium()
                            .child(SharedString::from(row.identifier.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_ellipsis()
                            .child(SharedString::from(row.title.clone())),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .pl_6()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        Tag::secondary()
                            .xsmall()
                            .child(SharedString::from(row.team_key.clone())),
                    )
                    .when_some(row.account.clone(), |this, account| {
                        this.child(crate::views::account_tag(&account))
                    })
                    .when_some(row.project_name.clone(), |this, project| {
                        this.child(crate::views::project_tag(
                            "triage-row-project",
                            &row.identifier,
                            &project,
                        ))
                    })
                    .when_some(row.quick.working.clone(), |this, work| {
                        this.child(crate::quick_actions::working_tag(
                            &row.identifier,
                            work.started,
                            self.services.now(),
                        ))
                    })
                    .when_some(row.quick.snoozed_until, |this, until| {
                        this.child(crate::quick_actions::snoozed_tag(
                            crate::quick_actions::snoozed_tag_id(&row.identifier),
                            &row.identifier,
                            until,
                            tz,
                        ))
                    })
                    .when_some(row.due, |this, due| this.child(due_badge(due, cx)))
                    .when(row.sub_issues > 0, |this| {
                        this.child(SharedString::from(format!(
                            "{} sub-issue{}",
                            row.sub_issues,
                            if row.sub_issues == 1 { "" } else { "s" }
                        )))
                    })
                    .when_some(row.estimate_hours, |this, hours| {
                        this.child(crate::views::tag_text(
                            estimate_id(&row.identifier),
                            format!("~{}", format_hours(hours)),
                            format!("estimate {}", format_hours(hours)),
                        ))
                    }),
            )
            .into_any_element()
    }

    /// One discarded sequence: identifier, title and its "Restore" command.
    fn render_discarded(&self, row: &Sequence, cx: &mut Context<Self>) -> AnyElement {
        let root_id = row.root_id.clone();

        h_flex()
            .id(discarded_row_id(&row.identifier))
            .test_support()
            .w_full()
            .min_w_0()
            // A row keeps its own height inside the scrolling list (spec 08
            // §Layout & balance): the discarded rows are the last ones, so a
            // squashed list would cut exactly them off.
            .flex_none()
            .gap(rems(space::GROUP_GAP))
            .px(rems(space::ROW_PAD_X))
            .py(rems(space::ROW_PAD_Y))
            .items_center()
            .text_color(cx.theme().muted_foreground)
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .font_medium()
                    .child(SharedString::from(row.identifier.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_ellipsis()
                    .child(SharedString::from(row.title.clone())),
            )
            .child(
                Button::new(restore_id(&row.identifier))
                    .label("Restore")
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.restore_discard(&root_id, window, cx);
                        this.focus_handle.focus(window, cx);
                        this.select(&root_id, cx);
                    })),
            )
            .into_any_element()
    }

    /// The empty state of the list (spec 08, spec 12 §2).
    ///
    /// Two truthful states: with no Linear account connected the tab says how
    /// to connect one — that is the first-start state — and with accounts it
    /// reports that every ticket of mine is placed.
    fn render_empty(&self, data: &TriageData, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use gpui_kit::component::empty::{
            Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle,
        };

        let body = match data.has_linear_account {
            true => Empty::new().header(
                EmptyHeader::new()
                    .media(
                        EmptyMedia::new()
                            .with_variant(EmptyMediaVariant::Icon)
                            .child(Icon::new(IconName::Inbox)),
                    )
                    .title(
                        EmptyTitle::new()
                            .child("Nothing to triage — every ticket of yours is in a bucket."),
                    )
                    .description(EmptyDescription::new().child(
                        "New tickets land here after a Linear sync. Assign each one to \
                         a bucket so it can be scheduled.",
                    )),
            ),
            false => Empty::new().header(
                EmptyHeader::new()
                    .media(
                        EmptyMedia::new()
                            .with_variant(EmptyMediaVariant::Icon)
                            .child(Icon::new(IconName::Plus)),
                    )
                    .title(
                        EmptyTitle::new().child("Connect Linear in Settings to load your tickets."),
                    )
                    .description(EmptyDescription::new().child(
                        "Autosched reads your Linear tickets, your past working time and your \
                         deadlines. Add an account and its API key in Settings › Linear.",
                    )),
            ),
        };

        v_flex()
            .id(EMPTY_ID)
            .test_support()
            // A flex container, so the empty state it holds can grow into the
            // pane and center itself.
            .flex_1()
            .child(
                body.text_color(cx.theme().foreground)
                    .when(!data.has_linear_account, |this| {
                        this.child(
                            Button::new(CONNECT_LINEAR_ID)
                                .label("Open Settings › Linear")
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(super::TriageEvent::ConnectLinear);
                                })),
                        )
                    }),
            )
    }
}

/// The Linear priority of a row (spec 08: "priority icon").
///
/// The shape carries the rank, so only the urgent one takes a colour.
pub(super) fn priority_icon(priority: u8) -> IconName {
    match priority {
        1 => IconName::CircleAlert,
        2 => IconName::ArrowUp,
        3 => IconName::Minus,
        4 => IconName::ArrowDown,
        _ => IconName::Dash,
    }
}

/// The priority of a row, spelled out for the details pane.
pub(super) fn priority_label(priority: u8) -> &'static str {
    match priority {
        1 => "Urgent",
        2 => "High",
        3 => "Medium",
        4 => "Low",
        _ => "No priority",
    }
}

/// A due date, with the `Hard` badge of spec 08 when it is a hard deadline.
pub(super) fn due_badge(due: Due, cx: &Context<TriageView>) -> AnyElement {
    let theme = cx.theme();
    let hard = due.hard;

    h_flex()
        .flex_shrink_0()
        .gap_1()
        .items_center()
        .child(Icon::new(IconName::Calendar).xsmall())
        .child(
            div()
                .when(hard, |this| this.text_color(theme.danger))
                .child(SharedString::from(due.date.format("%d %b").to_string())),
        )
        .when(hard, |this| {
            this.child(Tag::danger().xsmall().child("Hard"))
        })
        .into_any_element()
}
