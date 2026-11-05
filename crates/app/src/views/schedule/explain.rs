//! The explanation panel of the Scheduling tab, and the reason tags of its rows
//! (spec 08, "Scheduling tab").
//!
//! The panel answers "why this one, and why now": the weight breakdown
//! (`P^α`, `U^β`, `S`, the buckets on the path), the deadline math (focus hours
//! left against what the sequence still needs), the initial surplus from
//! history and the scheduler's own reason sentences.

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, button::Button, h_flex, link::Link, tag::Tag, v_flex,
};
use gpui_kit::{
    ClickEvent, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, base::TestSupportExt as _, div,
    prelude::FluentBuilder as _, rems,
};

use super::LOCATE_IN_BUCKETS_ID;
use super::ScheduleEvent;
use super::ScheduleView;
use crate::shell::space;

/// Element id of the panel's scroll container (spec 08 §Layout & balance: the
/// explanation is read top to bottom however long it got).
pub const EXPLAIN_SCROLL_ID: &str = "schedule-explain-scroll";

/// Element id of the panel with nothing selected: the note that says what
/// selecting a row does.
pub const EXPLAIN_EMPTY_ID: &str = "schedule-explain-empty";

/// Element id prefix of the reason sentences of the panel
/// (`("schedule-reason", index)`, spec 08).
pub const REASON_ID: &str = "schedule-reason";

/// The tag vocabulary of spec 08: `Hard deadlines`, `Hard deadline`,
/// `Blocks hard`, `Deadline`, `Overlooked`, the Linear priorities and
/// `Quick win`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReasonTag {
    /// The ticket is served from the *Hard deadlines* super bucket
    /// (spec 04 §Hard deadlines are guarantees).
    HardDeadlines,
    /// A hard deadline is at risk.
    HardDeadline,
    /// The ticket is hard only because it *blocks* a hard-deadline ticket
    /// (spec 04 §Hard deadlines are guarantees).
    BlocksHard,
    /// A soft deadline is at risk.
    Deadline,
    /// The sequence was under-served compared to its fair share.
    Overlooked,
    /// The sequence's urgency comes from its priority.
    Priority(&'static str),
    /// The size factor `S` favours this sequence.
    QuickWin,
}

impl ReasonTag {
    /// The tag of a reason sentence, `None` for a sentence spec 08 has no tag
    /// for. The sentences come from `autosched_core::schedule::explain`.
    pub(super) fn of(reason: &str) -> Option<Self> {
        if reason.starts_with("In Hard deadlines") {
            Some(ReasonTag::HardDeadlines)
        } else if reason.starts_with("Hard deadline (blocks ") {
            Some(ReasonTag::BlocksHard)
        } else if reason.starts_with("Hard deadline") {
            Some(ReasonTag::HardDeadline)
        } else if reason.starts_with("Soft deadline") {
            Some(ReasonTag::Deadline)
        } else if reason.starts_with("Overlooked") {
            Some(ReasonTag::Overlooked)
        } else if let Some(priority) = reason.strip_prefix("Priority: ") {
            match priority {
                "Urgent" => Some(ReasonTag::Priority("Urgent")),
                "High" => Some(ReasonTag::Priority("High")),
                "Medium" => Some(ReasonTag::Priority("Medium")),
                "Low" => Some(ReasonTag::Priority("Low")),
                _ => None,
            }
        } else if reason.starts_with("Quick win") {
            Some(ReasonTag::QuickWin)
        } else {
            None
        }
    }

    /// The tag's text.
    pub(super) fn label(self) -> &'static str {
        match self {
            ReasonTag::HardDeadlines => "Hard deadlines",
            ReasonTag::HardDeadline => "Hard deadline",
            ReasonTag::BlocksHard => "Blocks hard",
            ReasonTag::Deadline => "Deadline",
            ReasonTag::Overlooked => "Overlooked",
            ReasonTag::Priority(priority) => priority,
            ReasonTag::QuickWin => "Quick win",
        }
    }

    /// The tag element: only a hard deadline carries a status colour, because
    /// it is the one reason that changes what the user does.
    pub(super) fn element(self) -> Tag {
        let tag = match self {
            ReasonTag::HardDeadlines | ReasonTag::HardDeadline | ReasonTag::BlocksHard => {
                Tag::danger()
            }
            _ => Tag::secondary(),
        };
        tag.outline().small().child(self.label())
    }
}

/// A duration in hours, as the rows show it: `2h`, `1.5h`, `6.5h`.
pub(super) fn hours(value: f64) -> String {
    if (value - value.round()).abs() < 0.05 {
        format!("{}h", value.round())
    } else {
        format!("{value:.1}h")
    }
}

/// The simulated start of a slice: `+0h`, `+4h`, `+14.9h`.
pub(super) fn start(value: f64) -> String {
    format!("+{}", hours(value))
}

impl ScheduleView {
    /// The explanation of the selected suggestion.
    ///
    /// Without a selection the panel explains what selecting a row does; it
    /// never shows the actions of a suggestion it does not describe.
    pub(super) fn render_explanation(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let Some(row) = self.selected_row() else {
            return v_flex()
                .id(EXPLAIN_EMPTY_ID)
                .test_support()
                // The pane's width, and the note wraps in it: without these the
                // note takes the width of its own sentence and is painted past
                // the window at the smallest size (spec 08 §Layout & balance).
                .w_full()
                .min_w_0()
                .gap(rems(space::GROUP_GAP))
                .p(rems(space::PANE_PAD))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child("Nothing selected"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Select a suggestion to see why it is next."),
                )
                .into_any_element();
        };

        let suggestion = &row.suggestion;
        let params = &self.params;
        let p = suggestion.priority_factor;
        let u = suggestion.urgency;

        let panel = v_flex()
            .id("schedule-explain")
            .role(Role::Complementary)
            .aria_label(format!("Explanation of {}", suggestion.identifier))
            .test_support()
            .w_full()
            .min_w_0()
            .gap(rems(space::SECTION_GAP))
            .p(rems(space::PANE_PAD))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("#{}", suggestion.rank)),
                            )
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size)
                                    .child(suggestion.identifier.clone()),
                            )
                            .when_some(
                                self.projects.get(&suggestion.issue_id).cloned(),
                                |this, project| {
                                    this.child(crate::views::project_tag(
                                        "explain-project",
                                        &suggestion.identifier,
                                        &project,
                                    ))
                                },
                            ),
                    )
                    .child(div().text_sm().child(suggestion.title.clone()))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "{} at {}, in {}",
                                hours(suggestion.slice_hours),
                                start(suggestion.cumulative_hours),
                                super::bucket_path(suggestion),
                            )),
                    ),
            )
            // The quick actions of spec 08 on the suggested ticket, with the
            // same buttons as the other pages. A ticket whose cached row the
            // page did not load draws none (nothing fake).
            .when_some(
                self.quick.get(&suggestion.issue_id).cloned(),
                |this, quick| {
                    this.child(crate::quick_actions::action_row(
                        &quick,
                        &crate::quick_actions::hard_deadline_label(&self.services),
                        cx.weak_entity(),
                    ))
                },
            )
            .child(
                section("WEIGHT", cx)
                    .child(term(
                        "Priority",
                        format!("P {p:.2} · P^α {:.2}", p.powf(params.alpha)),
                        cx,
                    ))
                    .child(term(
                        "Urgency",
                        format!("U {u:.2} · U^β {:.2}", u.powf(params.beta)),
                        cx,
                    ))
                    .child(term("Size", format!("S {:.2}", suggestion.size_factor), cx))
                    .child(term(
                        "Weight",
                        format!(
                            "10 · {:.2} · {:.2} · {:.2} = {:.1}",
                            p.powf(params.alpha),
                            u.powf(params.beta),
                            suggestion.size_factor,
                            suggestion.weight,
                        ),
                        cx,
                    )),
            )
            .child(
                section("BUCKETS", cx)
                    .children(
                        suggestion
                            .bucket_weights
                            .iter()
                            .zip(&suggestion.bucket_path)
                            .map(|(bucket, name)| {
                                term(
                                    name.clone(),
                                    format!("×{} → {:.1}", bucket.user_weight, bucket.weight),
                                    cx,
                                )
                            }),
                    )
                    .when(suggestion.bucket_weights.is_empty(), |this| {
                        this.child(term("Top level", "no bucket weight", cx))
                    }),
            )
            .child(
                section("DEADLINES", cx)
                    .children(suggestion.deadline_math.iter().map(|deadline| {
                        term(
                            deadline_label(deadline.hard),
                            format!(
                                "{} — {:.1} focus h left, needs {:.1} h",
                                deadline.date.format("%a %d %b %Y"),
                                deadline.available_focus_hours,
                                deadline.remaining_hours,
                            ),
                            cx,
                        )
                    }))
                    .when(suggestion.deadline_math.is_empty(), |this| {
                        this.child(term("None", "no deadline", cx))
                    }),
            )
            .child(section("HISTORY", cx).child(term(
                "Initial surplus",
                format!(
                    "{:.1} h · {}",
                    suggestion.initial_surplus,
                    surplus_note(suggestion.initial_surplus),
                ),
                cx,
            )))
            .child(
                section("REASONS", cx).children(suggestion.reasons.iter().enumerate().map(
                    |(index, reason)| {
                        // The sentence is the panel's *information*, so a reader —
                        // and the UI tests of spec 09 — can reach it: `AccessKit`
                        // drops a role-less `div`.
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(crate::views::tag_text(
                                (REASON_ID, index),
                                reason.clone(),
                                reason.clone(),
                            ))
                    },
                )),
            );

        // The explanation scrolls; the actions of the suggestion it describes
        // stay under it, where they can be reached however long the breakdown
        // got (spec 08 §Layout & balance; the Work buckets inspector does the
        // same).
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .id(EXPLAIN_SCROLL_ID)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(panel),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    // The two actions wrap onto a second line in a pane dragged
                    // narrow, instead of painting outside it (spec 08 §Layout &
                    // balance: "content never clipped ... at the minimum").
                    .flex_wrap()
                    .items_center()
                    .gap(rems(space::BLOCK_GAP))
                    .px(rems(space::PANE_PAD))
                    .py(rems(space::BLOCK_GAP))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .children(self.urls.get(&suggestion.issue_id).map(|url| {
                        // The Link itself is not observable; the lane around it
                        // is, so a test can click the control of spec 08.
                        div()
                            .id("open-in-linear")
                            .test_support()
                            .child(
                                Link::new("open-in-linear-link")
                                    .href(url.clone())
                                    .text_sm()
                                    .child("Open in Linear"),
                            )
                            .into_any_element()
                    }))
                    .child(
                        Button::new(LOCATE_IN_BUCKETS_ID)
                            .outline()
                            .label("Locate in buckets")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                let Some(row) = this.selected_row() else {
                                    return;
                                };
                                let identifier = row.suggestion.identifier.clone();
                                cx.emit(ScheduleEvent::ShowInBuckets { identifier });
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// The label of a deadline in the explanation panel.
fn deadline_label(hard: bool) -> &'static str {
    match hard {
        true => "Hard deadline",
        false => "Deadline",
    }
}

/// What the initial surplus means for the run order.
fn surplus_note(surplus: f64) -> &'static str {
    if surplus < -1e-9 {
        "overlooked — it goes first"
    } else if surplus > 1e-9 {
        "over-served — it waits"
    } else {
        "on its fair share"
    }
}

/// A titled block of the explanation panel.
fn section(title: &'static str, cx: &Context<ScheduleView>) -> Div {
    v_flex().w_full().gap(rems(space::LABEL_GAP)).child(
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(title),
    )
}

/// One `label → value` line of a section.
///
/// The label keeps its intrinsic width and the value takes the rest, wrapping
/// onto a second line when it does not fit: the panel is narrow and a value
/// must never paint outside it.
fn term(
    label: impl Into<SharedString>,
    value: impl IntoElement,
    cx: &Context<ScheduleView>,
) -> Div {
    h_flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap(rems(space::BLOCK_GAP))
        .text_xs()
        .child(
            div()
                .flex_none()
                .text_color(cx.theme().muted_foreground)
                .child(label.into()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_right()
                .font_family(cx.theme().mono_font_family.clone())
                .child(value),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reason_tags_follow_the_scheduler_sentences() {
        assert_eq!(
            ReasonTag::of(
                "In Hard deadlines: needs 2.9h (p90) of 12.8 focus hours left — the normal plan completes it at +14.9h"
            ),
            Some(ReasonTag::HardDeadlines)
        );
        assert_eq!(
            ReasonTag::of("Hard deadline in 6.5 focus hours (needs 5h)"),
            Some(ReasonTag::HardDeadline)
        );
        assert_eq!(
            ReasonTag::of("Hard deadline nearly infeasible: needs 9h in 10.0 focus hours"),
            Some(ReasonTag::HardDeadline)
        );
        assert_eq!(
            ReasonTag::of("Hard deadline (blocks REMY-454, due Fri 30 Oct)"),
            Some(ReasonTag::BlocksHard)
        );
        assert_eq!(
            ReasonTag::of("Soft deadline in 20.0 focus hours (needs 100h)"),
            Some(ReasonTag::Deadline)
        );
        assert_eq!(
            ReasonTag::of("Overlooked: 0.4h in 7d vs 3.1h fair share"),
            Some(ReasonTag::Overlooked)
        );
        assert_eq!(
            ReasonTag::of("Priority: Urgent"),
            Some(ReasonTag::Priority("Urgent"))
        );
        assert_eq!(
            ReasonTag::of("Quick win: 1.5h head"),
            Some(ReasonTag::QuickWin)
        );
        assert_eq!(ReasonTag::of("something new"), None);
    }

    #[test]
    fn tags_carry_the_spec_labels() {
        assert_eq!(ReasonTag::HardDeadlines.label(), "Hard deadlines");
        assert_eq!(ReasonTag::HardDeadline.label(), "Hard deadline");
        assert_eq!(ReasonTag::BlocksHard.label(), "Blocks hard");
        assert_eq!(ReasonTag::Deadline.label(), "Deadline");
        assert_eq!(ReasonTag::Overlooked.label(), "Overlooked");
        assert_eq!(ReasonTag::Priority("Urgent").label(), "Urgent");
        assert_eq!(ReasonTag::QuickWin.label(), "Quick win");
    }

    #[test]
    fn hours_are_short_and_stable() {
        assert_eq!(hours(3.0), "3h");
        assert_eq!(hours(1.5), "1.5h");
        assert_eq!(hours(2.92), "2.9h");
        assert_eq!(start(0.0), "+0h");
        assert_eq!(start(14.92), "+14.9h");
    }

    #[test]
    fn surplus_notes_read_as_run_order() {
        assert!(surplus_note(-2.4).starts_with("overlooked"));
        assert!(surplus_note(1.2).starts_with("over-served"));
        assert_eq!(surplus_note(0.0), "on its fair share");
    }
}
