//! The top picks of the strategies (spec 08, "Top pick per strategy").
//!
//! Left of the suggestion list, one card per group of strategies that would
//! suggest the same ticket first. The card of the strategy on screen is
//! highlighted, and clicking a card selects that ticket's row — switching the
//! strategy to the card's first preset when the list on screen does not hold
//! it (see [`super::ScheduleView::select_pick`]). The column is only there
//! while the window has room for it (see `super::PICKS_COLUMN_FROM`).
//!
//! The cards are grouped *here* rather than in `crate::data` because grouping
//! is what the page shows: the loader stays one rank-1 per strategy.

use autosched_core::schedule::{StrategyPreset, Suggestion};
use gpui_kit::assets::IconName;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{
    AnyElement, ClickEvent, Context, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    base::TestSupportExt as _, div, prelude::FluentBuilder as _, rems,
};

use crate::data::TopPick;
use crate::shell::space;

use super::{HIDE_PICKS_ID, Row, SHOW_PICKS_ID, ScheduleView, bucket_path, same_ticket};

/// Element id of the column of cards (spec 08: `top-picks`).
pub const TOP_PICKS_ID: &str = "top-picks";

/// Element id of the rail the collapsed picks keep.
pub const RAIL_ID: &str = "top-picks-rail";

/// Element id of the card of the ticket `identifier`.
pub fn pick_id(identifier: &str) -> ElementId {
    ElementId::from((ElementId::from("top-pick"), identifier.to_owned()))
}

/// One card: the strategies that agree on a ticket, and the ticket.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PickCard {
    /// The strategies that would suggest this ticket first, in the order they
    /// are offered; `None` is the tuned parameters (spec 04: "Custom").
    strategies: Vec<Option<StrategyPreset>>,
    /// The rank-1 suggestion they agree on.
    suggestion: Suggestion,
}

impl PickCard {
    /// The rank-1 suggestion the strategies of this card agree on.
    pub(super) fn ticket(&self) -> &Suggestion {
        &self.suggestion
    }

    /// Whether this card is the ticket of `suggestion`: the same head issue of
    /// the same work sequence, which is the identity of one suggestion row.
    fn holds(&self, suggestion: &Suggestion) -> bool {
        same_ticket(&self.suggestion, suggestion)
    }

    /// The row of `rows` this card stands for, if the list holds it.
    pub(super) fn row_in(&self, rows: &[Row]) -> Option<usize> {
        rows.iter().position(|row| self.holds(&row.suggestion))
    }

    /// The preset to switch to when the ticket is not in the list
    /// (spec 08: "switching strategy to the card's first preset").
    ///
    /// The tuned parameters come first only on a card of their own, and that
    /// card is the strategy on screen whenever it is among the cards — its rank
    /// 1 is the first row of the list it was computed for, so no switch is ever
    /// needed to find it.
    pub(super) fn first_preset(&self) -> Option<StrategyPreset> {
        self.strategies.iter().copied().flatten().next()
    }

    /// Whether `strategy` is one of the strategies that agree on this card.
    pub(super) fn holds_strategy(&self, strategy: Option<StrategyPreset>) -> bool {
        self.strategies.contains(&strategy)
    }

    /// The names of the strategies, in the order they are offered.
    fn names(&self) -> String {
        self.strategies
            .iter()
            .map(|strategy| strategy_label(*strategy))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// The name of a strategy: a preset's label, or "Custom" for the tuned
/// parameters (spec 04 §Strategies).
fn strategy_label(strategy: Option<StrategyPreset>) -> &'static str {
    match strategy {
        Some(preset) => preset.label(),
        None => super::CUSTOM_STRATEGY,
    }
}

/// Group the strategies that agree into one card each (spec 08, "Top pick per
/// strategy").
///
/// Cards keep the order of the picks they are built from, so the card of the
/// first strategy stands first, and a strategy joins the card that already
/// holds its ticket.
pub(super) fn cards(picks: &[TopPick]) -> Vec<PickCard> {
    let mut cards: Vec<PickCard> = Vec::new();
    for pick in picks {
        match cards.iter_mut().find(|card| card.holds(&pick.suggestion)) {
            Some(card) => card.strategies.push(pick.strategy),
            None => cards.push(PickCard {
                strategies: vec![pick.strategy],
                suggestion: pick.suggestion.clone(),
            }),
        }
    }
    cards
}

impl ScheduleView {
    /// The top-picks pane: the cards, or the rail that opens them (spec 08:
    /// "The Scheduling top-picks pane is collapsible").
    ///
    /// The pane *is* its rail while it is narrower than a card needs, so the
    /// toggle and a drag agree about what is on screen without keeping a second
    /// piece of state next to the width.
    pub(super) fn render_picks_pane(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let width = self.panes.current(0, window, cx);
        let rail = self.panes.is_collapsed(0, width).unwrap_or(false);
        match !rail && !self.picks.is_empty() {
            true => self.render_picks(cx),
            false => self.render_picks_rail(window, !self.picks.is_empty(), cx),
        }
    }

    /// The collapsed top picks: a slim rail keeping the button that opens them.
    ///
    /// The button is there while this window could hold the pane at the width
    /// it opens with, and says so when it could not: a window too narrow for
    /// three panes leaves the rail, and a control that would do nothing is
    /// worse than one that explains why (Design Guides §Interaction states).
    fn render_picks_rail(
        &self,
        window: &Window,
        openable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let marker = match openable {
            true => {
                let openable = self.panes.affords(0, window);
                Button::new(SHOW_PICKS_ID)
                    .ghost()
                    .small()
                    .icon(IconName::ChevronRight)
                    .disabled(!openable)
                    .accessibility_label("Show the top picks")
                    .tooltip(match openable {
                        true => "Top pick per strategy".to_owned(),
                        false => "Top picks need a wider window".to_owned(),
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_picks(window, cx)))
                    .into_any_element()
            }
            false => div()
                .id(RAIL_ID)
                .test_support()
                .aria_label("Top pick per strategy")
                .child(
                    Icon::new(IconName::Trophy)
                        .xsmall()
                        .text_color(cx.theme().muted_foreground),
                )
                .into_any_element(),
        };

        div()
            .id(RAIL_ID)
            .test_support()
            .role(Role::Complementary)
            .w_full()
            .h_full()
            .min_h_0()
            .border_r_1()
            .border_color(cx.theme().border)
            .v_flex()
            .items_center()
            .py(rems(space::BLOCK_GAP))
            .child(marker)
            .into_any_element()
    }

    /// The top picks of the strategies, in the column left of the suggestion
    /// list (spec 08: "column/strip `top-picks`, left of or above the list").
    ///
    /// A column: the cards stand beside the ranks they explain instead of
    /// pushing them down, and the strategies that disagree stack in it.
    pub(super) fn render_picks(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = StrategyPreset::detect(&self.params);

        // The border and the scrolling stay outside the identified column, as
        // in the explanation panel: a scrollable wrapper hides the identity of
        // the element it wraps.
        div()
            .flex_none()
            .w_full()
            .min_h_0()
            .h_full()
            .border_r_1()
            .border_color(cx.theme().border)
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .id(TOP_PICKS_ID)
                    .role(Role::List)
                    .aria_label("Top pick per strategy")
                    .test_support()
                    .w_full()
                    .gap(rems(space::BLOCK_GAP))
                    .p(rems(space::BLOCK_GAP))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(rems(space::GROUP_GAP))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Top pick per strategy"),
                            )
                            .child(
                                Button::new(HIDE_PICKS_ID)
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ChevronLeft)
                                    .accessibility_label("Hide the top picks")
                                    .tooltip("Hide the top picks")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_picks(window, cx)
                                    })),
                            ),
                    )
                    .children(
                        self.picks
                            .iter()
                            .enumerate()
                            .map(|(index, card)| self.render_pick(index, card, current, cx)),
                    ),
            )
            .into_any_element()
    }

    /// One card of the top picks (id `("top-pick", identifier)`).
    fn render_pick(
        &self,
        index: usize,
        card: &PickCard,
        current: Option<StrategyPreset>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let ticket = &card.suggestion;
        let bucket = bucket_path(ticket);
        let names = card.names();
        let label = format!(
            "{} — {}, first for {}",
            ticket.identifier, ticket.title, names,
        );
        let highlighted = card.holds_strategy(current);

        div()
            .id(pick_id(&ticket.identifier))
            .test_support()
            .role(Role::ListItem)
            .aria_label(label)
            .aria_selected(highlighted)
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .when(highlighted, |this| {
                this.bg(cx.theme().list_active)
                    .border_color(cx.theme().list_active_border)
            })
            .when(!highlighted, |this| {
                this.border_color(cx.theme().border)
                    .hover(|this| this.bg(cx.theme().list_hover))
            })
            .v_flex()
            .gap(rems(space::LABEL_GAP))
            .px(rems(space::ROW_PAD_X))
            .py(rems(space::ROW_PAD_Y))
            .rounded(cx.theme().radius)
            .border_1()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.focus_handle.focus(window, cx);
                this.select_pick(index, window, cx);
            }))
            // The names come first: the card *is* a group of strategies, and
            // the ticket is what they agree on. They wrap as a group — one
            // name never breaks in half — so a wide pane reads as one line.
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .gap(rems(space::LABEL_GAP))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .children(card.strategies.iter().map(|strategy| {
                        // The separator hangs off the name it follows, so a
                        // wrapped group never starts a line with it.
                        div().flex_shrink_0().child(SharedString::from(format!(
                            "{}\u{2009}\u{b7}",
                            strategy_label(*strategy),
                        )))
                    })),
            )
            .child(ticket_line(ticket, cx))
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(bucket)),
            )
            .into_any_element()
    }
}

/// The ticket of a card: its identifier and title, one under the other, as the
/// column is too narrow for both on one line.
fn ticket_line(ticket: &Suggestion, cx: &Context<ScheduleView>) -> impl IntoElement + use<> {
    v_flex()
        .w_full()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .w_full()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(cx.theme().mono_font_size)
                .child(ticket.identifier.clone()),
        )
        .child(
            div()
                .w_full()
                .truncate()
                .text_sm()
                .child(ticket.title.clone()),
        )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::data::TopPick;
    use autosched_core::schedule::Suggestion;

    /// A rank-1 suggestion of one ticket.
    fn suggestion(issue: &str) -> Suggestion {
        Suggestion {
            rank: 1,
            issue_id: issue.to_owned(),
            identifier: issue.to_owned(),
            title: format!("{issue} title"),
            sequence_root_id: format!("root-{issue}"),
            bucket_path: vec!["Clients".to_owned()],
            bucket_weights: Vec::new(),
            slice_hours: 2.0,
            cumulative_hours: 0.0,
            weight: 1.0,
            priority_factor: 1.0,
            urgency: 1.0,
            size_factor: 1.0,
            deadline_math: Vec::new(),
            initial_surplus: 0.0,
            reasons: Vec::new(),
        }
    }

    fn pick(strategy: Option<StrategyPreset>, issue: &str) -> TopPick {
        TopPick {
            strategy,
            suggestion: suggestion(issue),
        }
    }

    #[test]
    fn strategies_that_agree_share_one_card() {
        let grouped = cards(&[
            pick(Some(StrategyPreset::Balanced), "LOG-22"),
            pick(Some(StrategyPreset::DeadlineFirst), "LOG-22"),
            pick(Some(StrategyPreset::QuickWins), "GAZ-103"),
            pick(Some(StrategyPreset::PriorityFirst), "LOG-22"),
        ]);

        assert_eq!(grouped.len(), 2, "two tickets, two cards");
        assert_eq!(
            grouped[0].strategies,
            [
                Some(StrategyPreset::Balanced),
                Some(StrategyPreset::DeadlineFirst),
                Some(StrategyPreset::PriorityFirst),
            ],
            "a strategy joins the card that already holds its ticket"
        );
        assert_eq!(grouped[1].strategies, [Some(StrategyPreset::QuickWins)]);
        assert_eq!(grouped[0].suggestion.identifier, "LOG-22");
        assert_eq!(grouped[1].suggestion.identifier, "GAZ-103");
    }

    #[test]
    fn a_card_is_the_ticket_of_one_sequence() {
        let mut other_sequence = suggestion("LOG-22");
        other_sequence.sequence_root_id = "another-root".to_owned();
        let grouped = cards(&[
            pick(Some(StrategyPreset::Balanced), "LOG-22"),
            TopPick {
                strategy: Some(StrategyPreset::QuickWins),
                suggestion: other_sequence,
            },
        ]);

        assert_eq!(
            grouped.len(),
            2,
            "the same issue in another sequence is not it"
        );
    }

    #[test]
    fn a_card_names_its_strategies_in_the_order_they_are_offered() {
        let grouped = cards(&[
            pick(Some(StrategyPreset::Balanced), "LOG-22"),
            pick(None, "LOG-22"),
            pick(Some(StrategyPreset::QuickWins), "LOG-22"),
        ]);

        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].names(), "Balanced · Custom · Quick wins");
        assert!(grouped[0].holds_strategy(Some(StrategyPreset::Balanced)));
        assert!(grouped[0].holds_strategy(None));
        assert!(!grouped[0].holds_strategy(Some(StrategyPreset::DeadlineFirst)));
        assert_eq!(
            grouped[0].first_preset(),
            Some(StrategyPreset::Balanced),
            "the first preset of the card is the one a click switches to"
        );
    }

    #[test]
    fn a_card_of_the_tuned_parameters_alone_leads_with_no_preset() {
        let grouped = cards(&[pick(None, "LOG-22")]);

        assert_eq!(grouped[0].strategies, [None]);
        assert_eq!(grouped[0].first_preset(), None);
        assert_eq!(grouped[0].names(), "Custom");
    }

    #[test]
    fn the_card_of_a_ticket_says_where_it_sits() {
        let grouped = cards(&[pick(Some(StrategyPreset::Balanced), "LOG-22")]);
        assert_eq!(bucket_path(&grouped[0].suggestion), "Clients");

        let mut at_root = suggestion("LOG-23");
        at_root.bucket_path.clear();
        let grouped = cards(&[TopPick {
            strategy: Some(StrategyPreset::Balanced),
            suggestion: at_root,
        }]);
        assert_eq!(bucket_path(&grouped[0].suggestion), "Root");
    }

    #[test]
    fn the_card_reports_the_row_it_stands_for() {
        let grouped = cards(&[pick(Some(StrategyPreset::Balanced), "GAZ-103")]);
        let rows: Vec<Row> = ["LOG-22", "GAZ-103"]
            .into_iter()
            .enumerate()
            .map(|(index, issue)| Row {
                suggestion: Suggestion {
                    rank: index + 1,
                    ..suggestion(issue)
                },
                continuation: false,
                tags: Vec::new(),
            })
            .collect();

        assert_eq!(
            grouped[0].row_in(&rows),
            Some(1),
            "the row of the card's ticket, not of another one"
        );
        let nowhere = cards(&[pick(Some(StrategyPreset::Balanced), "KFF-300")]);
        assert_eq!(nowhere[0].row_in(&rows), None);
    }
}
