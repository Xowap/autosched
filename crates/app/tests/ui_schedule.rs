//! UI integration tests for the Scheduling tab (spec 08 "Scheduling tab",
//! spec 09 §UI integration tests).
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_schedule
//! ```
//!
//! The tests drive the production `AppView` in a headless window; the ones on
//! the demo dataset use `open_demo_app`, exactly like the `--demo` binary.

#![cfg(feature = "test-support")]

use autosched_app::app_view::AppView;
use autosched_app::demo;
use autosched_app::runtime;
use autosched_app::services::DataChanged;
use autosched_app::shell::Page;
use autosched_app::testing::{click_page, open_app, open_demo_app, wait_for_ui};
use autosched_app::views::BUCKETS_VIEW_ID;
use autosched_app::views::buckets::sequence_row_id;
use autosched_app::views::schedule::{
    EXPLAIN_ID, LIST_ID, LOADING_ID, LOCATE_IN_BUCKETS_ID, PARAMS_SETTING, Param, RAIL_ID,
    REASON_ID, RECOMPUTE_DEBOUNCE, SCHEDULE_VIEW_ID, SHOW_PICKS_ID, STRATEGY_ID, TOP_PICKS_ID,
    TUNE_ID, TUNE_PANEL_ID, WORKING_NOW_ID, pick_id,
};
use autosched_core::schedule::{StrategyParams, StrategyPreset};
use autosched_db::repo;
use chrono::Duration;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, Role, TestAppContext, Window};
use sea_orm::DatabaseConnection;

/// A suggestion row (spec 08: `("suggestion", rank)`).
fn row(rank: usize) -> (&'static str, usize) {
    ("suggestion", rank)
}

/// The accessible name of an element, as the test platform reports it.
fn label_of(window: &Window, id: impl Into<gpui_kit::ElementId>) -> String {
    window
        .find(id)
        .label()
        .map(|label| label.to_string())
        .unwrap_or_default()
}

/// Whether a control reports `expected` as its accessible value.
fn value_is(window: &Window, id: impl Into<gpui_kit::ElementId>, expected: &str) -> bool {
    window
        .find(id)
        .value()
        .is_some_and(|value| value == expected)
}

/// The identifier a row's accessible name starts with.
fn row_identifier(window: &Window, rank: usize) -> String {
    window
        .find(row(rank))
        .label()
        .expect("a suggestion row carries its text as an accessible name")
        .split_whitespace()
        .next()
        .expect("the accessible name starts with the identifier")
        .to_owned()
}

/// The reason sentences the explanation panel shows, in reading order.
fn reason_lines(window: &Window) -> Vec<String> {
    (0usize..16)
        .map_while(|index| {
            window
                .try_find((REASON_ID, index))
                .and_then(|element| element.value().map(|value| value.to_string()))
        })
        .collect()
}

/// The identifiers of every suggestion row, in rank order.
fn row_identifiers(window: &Window) -> Vec<String> {
    (1..=suggestion_count(window))
        .map(|rank| row_identifier(window, rank))
        .collect()
}

/// Show the Scheduling tab of an open shell.
fn show_schedule(handle: AnyWindowHandle, cx: &mut TestAppContext) {
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("window update");
    click_page(handle, Page::Schedule, cx);

    wait_for_ui(cx, handle, "the suggestion list", |window, _| {
        window.try_find(SCHEDULE_VIEW_ID).is_some()
            && window.try_find(LOADING_ID).is_none()
            && window.try_find(row(1)).is_some()
    });
}

/// Open the demo shell on the Scheduling tab, with its suggestions loaded.
fn open_schedule(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    let (handle, app_view) = open_demo_app(cx);
    show_schedule(handle, cx);
    (handle, app_view)
}

/// The database of an open shell.
fn database(cx: &TestAppContext, app_view: &Entity<AppView>) -> DatabaseConnection {
    cx.read_entity(app_view, |view, _| view.services().database().clone())
}

/// The strategy parameters `setting["schedule.params"]` holds.
fn stored_params(database: &DatabaseConnection) -> StrategyParams {
    let runtime = runtime::start().expect("a tokio runtime");
    runtime
        .block_on(repo::settings::get::<StrategyParams>(
            database,
            PARAMS_SETTING,
        ))
        .expect("a readable setting")
        .expect("the parameters were persisted")
}

/// The cards of the top-picks column, by their accessible names, in reading
/// order, with whether each is the card of the strategy on screen.
fn pick_cards(window: &mut Window) -> Vec<(String, bool)> {
    window
        .within(TOP_PICKS_ID)
        .find_all_by_role(Role::ListItem)
        .into_iter()
        .map(|card| {
            (
                card.label()
                    .expect("a card carries its text as an accessible name")
                    .to_string(),
                card.selected().unwrap_or(false),
            )
        })
        .collect()
}

/// Make the ticket the queue leads with need most of the suggestion horizon, so
/// the strategies stop agreeing: the presets that weigh the size of a head (or
/// its history) suggest another ticket first, and the Scheduling tab shows more
/// than one card.
///
/// The demo's own hard deadline is pushed far away at the same time: T37 makes
/// the promise of a hard deadline its own sequence, served first when it is at
/// risk (spec 04 §Hard deadlines are guarantees), which would have every preset
/// agree on FAH-52 again. With the deadline out of reach it competes on its own
/// weight, and every strategy's plan is its own.
fn stage_a_heavy_queue_head(
    handle: AnyWindowHandle,
    cx: &mut TestAppContext,
    app_view: &Entity<AppView>,
) {
    let database = database(cx, app_view);
    let runtime = runtime::start().expect("a tokio runtime");
    runtime
        .block_on(async {
            let issue = repo::issues::get_by_identifier(&database, "LOG-22")
                .await?
                .expect("the demo dataset caches LOG-22");
            let mut estimate = repo::estimates::get_estimate(&database, &issue.id)
                .await?
                .expect("the demo dataset estimates LOG-22");
            estimate.hours = 40.0;
            repo::estimates::upsert_estimate(&database, &estimate).await?;

            let issue = repo::issues::get_by_identifier(&database, "FAH-52")
                .await?
                .expect("the demo dataset caches FAH-52");
            let mut estimate = repo::estimates::get_estimate(&database, &issue.id)
                .await?
                .expect("the demo dataset estimates FAH-52");
            estimate.p90 = estimate.hours;
            repo::estimates::upsert_estimate(&database, &estimate).await?;

            let mut row = issue;
            row.due_date = Some(demo::date() + Duration::days(40));
            repo::issues::upsert(&database, &row).await
        })
        .expect("the estimates are written");

    let services = cx.read_entity(app_view, |view, _| view.services().clone());
    services.notify(DataChanged::Estimates);
    services.notify(DataChanged::Issues);
    // The staging is what splits the cards: wait for the second card, not for
    // the ticket the plain demo already leads with.
    wait_for_ui(cx, handle, "the recomputed picks", |window, _| {
        pick_cards(window).len() == 2
    });
}

#[gpui_kit::test]
fn the_top_picks_group_the_strategies_that_agree(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        // On the demo dataset every preset suggests the same ticket first — the
        // hard deadline of Friday, which the *Hard deadlines* super bucket
        // serves before the queue (spec 04 §Hard deadlines are guarantees): one
        // card, naming all of them, and it is the card of the strategy on
        // screen, Balanced.
        let cards = pick_cards(window);
        assert_eq!(cards.len(), 1, "the strategies agree: {cards:?}");
        let (label, highlighted) = &cards[0];
        assert!(
            label.contains(
                "first for Balanced · Deadline first · Overlooked first · Priority first · Quick wins"
            ),
            "the card names the strategies that agree: {label:?}"
        );
        assert!(label.contains("FAH-52"), "the card shows the ticket");
        assert!(highlighted, "the current strategy's card is highlighted");
        assert_eq!(
            label_of(window, TOP_PICKS_ID),
            "Top pick per strategy",
            "the column names itself"
        );

        // Clicking it selects the row of that ticket, without changing the
        // strategy: the ticket is already in the list.
        window.click(pick_id("FAH-52"), cx);
        window.render_frame(cx);
        assert_eq!(label_of(window, EXPLAIN_ID), "Explanation of FAH-52");
        assert!(
            window.find(row(1)).selected().unwrap_or(false),
            "the row of the card's ticket is selected"
        );
        assert!(value_is(window, STRATEGY_ID, "Balanced"));
    })
    .expect("window update");
}

#[gpui_kit::test]
fn a_card_of_another_strategy_selects_its_ticket_and_switches(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);
    stage_a_heavy_queue_head(handle, cx, &app_view);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        let cards = pick_cards(window);
        assert_eq!(cards.len(), 2, "the presets disagree");
        let (first, first_highlighted) = &cards[0];
        let (second, second_highlighted) = &cards[1];
        assert!(
            first.contains("Balanced") && first.contains("Priority first"),
            "{first:?}"
        );
        assert!(first.contains("LOG-22"), "{first:?}");
        assert!(second.contains("Quick wins"), "{second:?}");
        assert!(second.starts_with("GAZ-103"), "{second:?}");
        assert!(first_highlighted, "the current strategy's card leads");
        assert!(!second_highlighted, "another strategy's card is not");

        // GAZ-103 is not in the list Balanced shows, so clicking the card
        // switches the strategy and selects the row it brings in.
        window.click(pick_id("GAZ-103"), cx);
    })
    .expect("window update");

    cx.executor().advance_clock(RECOMPUTE_DEBOUNCE);
    wait_for_ui(cx, handle, "the switched strategy", |window, _| {
        value_is(window, STRATEGY_ID, "Quick wins") && window.try_find(EXPLAIN_ID).is_some()
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            label_of(window, EXPLAIN_ID),
            "Explanation of GAZ-103",
            "the row the card brought in is selected"
        );
        let cards = pick_cards(window);
        assert!(
            cards
                .iter()
                .any(|(label, highlighted)| label.contains("Quick wins") && *highlighted),
            "the highlight follows the switched strategy: {cards:?}"
        );
        assert!(
            window.find(row(1)).selected().unwrap_or(false),
            "the rank-1 row of the switched list is selected"
        );
    })
    .expect("window update");

    assert_eq!(
        stored_params(&database(cx, &app_view)),
        StrategyPreset::QuickWins.params(),
        "the card switched the strategy, and it is persisted"
    );
}

#[gpui_kit::test]
fn the_highlight_follows_the_strategy_control(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_schedule(cx);
    stage_a_heavy_queue_head(handle, cx, &_app_view);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let cards = pick_cards(window);
        assert!(
            cards[1].0.contains("Quick wins"),
            "the second card is the one Quick wins speaks for: {cards:?}"
        );
        assert!(cards[0].0.contains("Balanced"), "{cards:?}");

        // The fifth preset of spec 04 §Strategies through the control itself.
        window.within(STRATEGY_ID).click("input", cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
    })
    .expect("window update");

    cx.executor().advance_clock(RECOMPUTE_DEBOUNCE);
    wait_for_ui(cx, handle, "the recomputed picks", |window, _| {
        value_is(window, STRATEGY_ID, "Quick wins")
            && pick_cards(window)
                .iter()
                .any(|(label, highlighted)| label.contains("Quick wins") && *highlighted)
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let cards = pick_cards(window);
        assert_eq!(cards.len(), 2);
        assert!(
            !cards[0].1,
            "the card of the strategy that was on screen is no longer highlighted"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn the_picks_collapse_to_a_rail_in_a_narrow_window(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(TOP_PICKS_ID).is_some(),
            "the default window shows the column"
        );
        assert!(
            window.try_find(RAIL_ID).is_none(),
            "the column is not a rail"
        );
    })
    .expect("window update");

    // Spec 08: the top picks are collapsed below ~1240 px instead of
    // disappearing — a narrow window would otherwise cut the numbers off the
    // suggestion rows.
    cx.simulate_window_resize(
        handle,
        gpui_kit::size(gpui_kit::px(1000.), gpui_kit::px(800.)),
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            window.try_find(TOP_PICKS_ID).is_none(),
            "a narrow window holds no picks column"
        );
        assert!(
            window.try_find(RAIL_ID).is_some(),
            "the collapsed pane keeps its rail"
        );
        assert!(
            window.try_find(SHOW_PICKS_ID).is_some(),
            "the rail keeps the button that opens the pane"
        );
        assert!(
            window.try_find(row(1)).is_some(),
            "the suggestions are still there"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn the_schedule_tab_lists_the_ranked_suggestions(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        // Balanced, on the demo dataset: the two slices of the hard deadline of
        // Friday come first (the *Hard deadlines* super bucket, spec 04), then
        // the overdue logistics queue.
        assert_eq!(row_identifier(window, 1), "FAH-52");
        assert_eq!(row_identifier(window, 2), "FAH-52");
        assert_eq!(row_identifier(window, 3), "LOG-22");
        assert_eq!(row_identifier(window, 4), "LOG-23");
        assert!(
            value_is(window, STRATEGY_ID, "Balanced"),
            "the strategy control shows the preset the defaults are"
        );
    })
    .expect("window update");
}

/// The suggestion list reaches its end: walked to the bottom with ↑/↓, its
/// last row is fully inside the pane rather than cut by the window (spec 08
/// §Layout & balance, item 6 of the user feedback).
#[gpui_kit::test]
fn the_last_suggestion_is_reachable(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        // The list is longer than its pane: the last row is laid out below it,
        // which is what makes reaching the end of the list a real question.
        let last = suggestion_count(window);
        assert!(last >= 2, "the demo lists several suggestions, not {last}");
        let list_bottom = window.find(LIST_ID).bounds().bottom();
        assert!(
            window.find(row(last)).bounds().origin.y >= list_bottom,
            "the {last} suggestions do not fit in the pane"
        );

        // ↓ walks the list from the row the click selected, which keeps the
        // selected row in view: the last one is fully on screen, not cut by
        // the pane's bottom edge.
        window.click(row(1), cx);
        window.render_frame(cx);
        for _ in 1..last {
            window.press("down", cx);
        }
        window.render_frame(cx);
        assert_eq!(
            window.find(row(last)).selected(),
            Some(true),
            "the keyboard reaches the last row"
        );
        let list = window.find(LIST_ID).bounds();
        let last_row = window.find(row(last)).bounds();
        // The whole row, inside its list and on screen: a row cut by the pane
        // or by the window is exactly what the user reported (spec 08
        // §Layout & balance).
        assert!(
            last_row.bottom() <= list.bottom() + gpui_kit::px(1.),
            "the last suggestion (row {last}, {last_row:?}) is cut by the list ({list:?})"
        );
        assert!(
            last_row.bottom() <= window.bounds().bottom(),
            "and it is on screen ({last_row:?})"
        );
    })
    .expect("window update");
}

/// How many suggestion rows the page lists: the ranks start at 1 (spec 08).
fn suggestion_count(window: &Window) -> usize {
    (1..)
        .take_while(|rank| window.try_find(row(*rank)).is_some())
        .count()
}

#[gpui_kit::test]
fn switching_the_strategy_changes_the_suggestion_order(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            row_identifier(window, 1),
            "FAH-52",
            "Balanced leads with the super bucket's hard deadline"
        );
        assert_eq!(
            row_identifier(window, 3),
            "LOG-22",
            "then with the overdue logistics tickets"
        );

        // The fourth preset of spec 04 §Strategies through the control itself.
        window.within(STRATEGY_ID).click("input", cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
    })
    .expect("window update");

    // The tab recomputes after the debounce of spec 08: let the test clock pass it.
    cx.executor().advance_clock(RECOMPUTE_DEBOUNCE);
    // The fifth row is what the two strategies order differently (Balanced
    // keeps LOG-23 there, Priority first moves LOG-32 up).
    wait_for_ui(cx, handle, "the order of Priority first", |window, _| {
        value_is(window, STRATEGY_ID, "Priority first") && row_identifier(window, 5) == "LOG-32"
    });

    assert_eq!(
        stored_params(&database(cx, &app_view)),
        StrategyPreset::PriorityFirst.params(),
        "the chosen strategy is persisted in setting[schedule.params]"
    );
}

#[gpui_kit::test]
fn tuning_a_parameter_switches_to_custom_and_persists_it(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(value_is(window, STRATEGY_ID, "Balanced"));

        // The Tune panel is a disclosure: closed, it shows no controls.
        assert!(
            !window.find(TUNE_PANEL_ID).visible(),
            "the Tune panel starts collapsed"
        );
        window.click(TUNE_ID, cx);
        window.render_frame(cx);
        assert!(window.find(TUNE_PANEL_ID).visible());

        // Step α through its number input: 1.0 → 1.2.
        window.click(Param::Alpha.number_id(), cx);
        window.press("up", cx);
        window.press("up", cx);
    })
    .expect("window update");

    // The tab recomputes after the debounce of spec 08: let the test clock pass it.
    cx.executor().advance_clock(RECOMPUTE_DEBOUNCE);
    wait_for_ui(cx, handle, "the custom strategy", |window, _| {
        value_is(window, STRATEGY_ID, "Custom")
    });

    let stored = stored_params(&database(cx, &app_view));
    assert_eq!(stored.alpha, 1.2, "the tuned value is persisted");
    assert_eq!(
        StrategyPreset::detect(&stored),
        None,
        "a tuned copy matches no preset"
    );

    // The recompute behind the debounce decides the cards, and the tuned
    // parameters are a strategy of their own among them: no preset speaks for
    // them, so they join the card that holds the ticket they lead with.
    wait_for_ui(
        cx,
        handle,
        "the picks of the tuned parameters",
        |window, _| {
            pick_cards(window)
                .iter()
                .any(|(label, _)| label.contains("Custom"))
        },
    );

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let custom: Vec<_> = pick_cards(window)
            .into_iter()
            .filter(|(label, _)| label.contains("Custom"))
            .collect();
        assert_eq!(custom.len(), 1, "one card speaks for the tuned parameters");
        assert!(
            custom[0].0.contains(
                "first for Balanced · Deadline first · Overlooked first · Priority first · Quick wins · Custom"
            ),
            "the card names every strategy it speaks for: {:?}",
            custom[0].0
        );
        assert!(custom[0].1, "and it is the highlighted one");
    })
    .expect("window update");
}

#[gpui_kit::test]
fn selecting_a_suggestion_shows_the_explanation_and_opens_linear(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);
    let database = database(cx, &app_view);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(EXPLAIN_ID).is_none(),
            "nothing is explained before a row is selected"
        );

        window.click(row(3), cx);
        window.render_frame(cx);

        assert!(window.find(EXPLAIN_ID).visible());
        assert_eq!(
            label_of(window, EXPLAIN_ID),
            "Explanation of LOG-22",
            "the panel explains the row that is selected"
        );
        assert!(
            window.find("open-in-linear").visible(),
            "the panel offers the Linear link of the selected ticket"
        );
        assert!(window.find(LOCATE_IN_BUCKETS_ID).visible());

        window.click("open-in-linear", cx);
    })
    .expect("window update");

    let runtime = runtime::start().expect("a tokio runtime");
    let url = runtime
        .block_on(repo::issues::get_by_identifier(&database, "LOG-22"))
        .expect("the issue row")
        .expect("the cached issue")
        .url;
    assert_eq!(
        cx.opened_url().as_deref(),
        Some(url.as_str()),
        "the link opens the Linear page of the ticket"
    );
}

/// The explanation of a ticket the *Hard deadlines* super bucket serves names
/// its deadline, the work it needs and the focus hours left (spec 08, spec 04
/// §Hard deadlines are guarantees).
#[gpui_kit::test]
fn the_explanation_names_the_hard_deadline_super_bucket(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        // The demo's hard deadline of Friday leads the plan (spec 04): the
        // first row is the ticket the super bucket serves.
        assert_eq!(row_identifier(window, 1), "FAH-52");
        window.click(row(1), cx);
        window.render_frame(cx);
        assert_eq!(label_of(window, EXPLAIN_ID), "Explanation of FAH-52");

        let reasons = reason_lines(window);
        assert!(
            reasons[0]
                .starts_with("In Hard deadlines: needs 9.6h (p90) of 17.5 focus hours left — "),
            "the panel says why the ticket is served first: {reasons:?}"
        );
        assert!(
            reasons[0].ends_with("the normal plan completes it at +24.5h"),
            "and where the normal plan would complete it: {reasons:?}"
        );
        // The deadline sentence carries the `p90` of the work — 9.6h, not the
        // 6h mean — rounded to the hour the sentence uses.
        assert_eq!(
            reasons[1], "Hard deadline in 17.5 focus hours (needs 10h)",
            "reasons: {reasons:?}"
        );
        assert!(reasons.contains(&"Priority: Urgent".to_owned()));

        // The other rows of the queue carry their own sentences.
        window.click(row(3), cx);
        window.render_frame(cx);
        let overdue = reason_lines(window);
        assert!(
            overdue
                .iter()
                .any(|reason| reason == "Soft deadline passed"),
            "reasons: {overdue:?}"
        );
        assert!(
            overdue
                .iter()
                .all(|reason| !reason.starts_with("In Hard deadlines")),
            "the queue is not the super bucket: {overdue:?}"
        );
    })
    .expect("window update");
}

/// The calendar floor of spec 04 §Node weights shows up in the deadline
/// sentence of a ticket whose deadline is a couple of working days away.
#[gpui_kit::test]
fn the_deadline_sentence_names_a_working_day_floor(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);

    // The panel of the leading ticket stays open across the recompute, which is
    // what the assertions read.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row(1), cx);
        window.render_frame(cx);
        assert_eq!(label_of(window, EXPLAIN_ID), "Explanation of FAH-52");
    })
    .expect("window update");

    let database = database(cx, &app_view);
    let runtime = runtime::start().expect("a tokio runtime");
    // Two working days before its hard deadline: the demo's clock is Tuesday
    // 2026-10-27, so a deadline on Thursday 29 leaves Wednesday and Thursday.
    runtime
        .block_on(async {
            let issue = repo::issues::get_by_identifier(&database, "FAH-52")
                .await?
                .expect("the demo dataset caches FAH-52");
            let mut row = issue;
            row.due_date =
                Some(chrono::NaiveDate::from_ymd_opt(2026, 10, 29).expect("a valid due date"));
            repo::issues::upsert(&database, &row).await
        })
        .expect("the due date is written");

    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    services.notify(DataChanged::Issues);
    wait_for_ui(cx, handle, "the recomputed explanation", |window, _| {
        reason_lines(window)
            .iter()
            .any(|reason| reason.contains("of 13.0 focus hours left"))
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let reasons = reason_lines(window);
        assert!(
            reasons.iter().any(|reason| reason
                == "Hard deadline in 13.0 focus hours (needs 10h), in the last 2 working days"),
            "the floor of spec 04 is what makes this deadline urgent: {reasons:?}"
        );
        assert!(
            reasons[0]
                .starts_with("In Hard deadlines: needs 9.6h (p90) of 13.0 focus hours left — "),
            "the work no longer fits the 9.1h the deadline leaves: {reasons:?}"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn locate_in_buckets_asks_the_shell_for_the_sequence(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row(3), cx);
        window.render_frame(cx);
        window.click(LOCATE_IN_BUCKETS_ID, cx);
    })
    .expect("window update");

    // The button's event reaches the shell as an effect, and the shell answers
    // it by switching tabs and selecting the sequence in the tree.
    wait_for_ui(cx, handle, "the Work buckets page", |window, _| {
        window.try_find(BUCKETS_VIEW_ID).is_some()
    });

    cx.update_window(handle, |_, window, _| {
        assert!(window.try_find(SCHEDULE_VIEW_ID).is_none());
    })
    .expect("window update");

    // LOG-22 belongs to the LOG-20 sequence (docs/spec/09, demo dataset).
    let selected = cx.read_entity(&app_view, |view, cx| {
        view.buckets_view()
            .read(cx)
            .selected_sequence()
            .map(str::to_owned)
    });
    let root = cx.read_entity(&app_view, |view, _| {
        let database = view.services().database().clone();
        let runtime = runtime::start().expect("a tokio runtime");
        runtime
            .block_on(repo::issues::get_by_identifier(&database, "LOG-20"))
            .expect("the issue row")
            .map(|issue| issue.id)
    });
    assert_eq!(selected, root, "the buckets tree selects the sequence");

    // The row is on screen and selected: the shell reveals it, which means
    // expanding the buckets it lives in (spec 08: "Locate in buckets").
    cx.update_window(handle, |_, window, _| {
        let row = window
            .try_find(sequence_row_id("LOG-20"))
            .expect("the row of the sequence is in the tree");
        assert_eq!(row.selected(), Some(true), "and it is the selected row");
        assert!(row.visible(), "scrolled into view");
    })
    .expect("window update");
}

#[gpui_kit::test]
fn the_arrow_keys_move_the_selection(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row(3), cx);
        window.render_frame(cx);
        assert_eq!(label_of(window, EXPLAIN_ID), "Explanation of LOG-22");

        window.press("down", cx);
        window.render_frame(cx);
        assert_eq!(
            label_of(window, EXPLAIN_ID),
            "Explanation of LOG-23",
            "the explanation follows the keyboard selection"
        );

        window.press("up", cx);
        window.render_frame(cx);
        assert_eq!(label_of(window, EXPLAIN_ID), "Explanation of LOG-22");

        // Escape closes the explanation, the way a user backs out.
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find(EXPLAIN_ID).is_none());
    })
    .expect("window update");
}

#[gpui_kit::test]
fn the_list_follows_the_database_changes(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);
    let database = database(cx, &app_view);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());

    // LOG-20 leaves its bucket: the scheduler has nothing of it to suggest.
    let runtime = runtime::start().expect("a tokio runtime");
    let removed = runtime.block_on(async {
        let issue = repo::issues::get_by_identifier(&database, "LOG-20")
            .await
            .expect("the issue row")
            .expect("the cached issue");
        repo::placements::remove(&database, &issue.id)
            .await
            .expect("the placement is removed")
    });
    assert!(removed, "LOG-20 was placed");
    services.notify(DataChanged::Buckets);

    // LOG-20's whole sequence is gone with its root: the super bucket still
    // leads, and the rows of the removed queue are not there anymore.
    wait_for_ui(cx, handle, "the reloaded list", |window, _| {
        window.try_find(row(1)).is_some()
            && row_identifier(window, 1) == "FAH-52"
            && !row_identifiers(window)
                .iter()
                .any(|identifier| identifier.starts_with("LOG-2"))
    });

    cx.update_window(handle, |_, window, _| {
        let identifiers = row_identifiers(window);
        assert!(
            identifiers.iter().any(|identifier| identifier == "LOG-32"),
            "the sequences that are still placed are: {identifiers:?}"
        );
        assert!(
            identifiers.len() < 11,
            "the removed queue's slices are gone: {identifiers:?}"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn a_recent_interval_shows_the_working_now_banner(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);
    let database = database(cx, &app_view);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    let now = cx.read_entity(&app_view, |view, _| view.services().now());

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(WORKING_NOW_ID).is_none(),
            "the demo history is older than ten minutes"
        );
    })
    .expect("window update");

    // A work interval that just ended (docs/spec/05 derives them from events).
    let runtime = runtime::start().expect("a tokio runtime");
    let interval = autosched_core::worklog::WorkInterval {
        ticket: "GAZ-103".to_owned(),
        start: now - chrono::Duration::minutes(30),
        end: now - chrono::Duration::minutes(3),
        session_id: "ses-banner".to_owned(),
        machine: "laptop".to_owned(),
    };
    runtime
        .block_on(repo::worklog::replace_intervals(
            &database,
            &[interval],
            now,
        ))
        .expect("the interval is stored");
    services.notify(DataChanged::Work);

    wait_for_ui(cx, handle, "the working now banner", |window, _| {
        window.try_find(WORKING_NOW_ID).is_some()
    });

    cx.update_window(handle, |_, window, _| {
        assert_eq!(
            label_of(window, WORKING_NOW_ID),
            "Working now: GAZ-103, interval ended 3 min ago, 27 min logged"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn an_empty_schedule_explains_why(cx: &mut TestAppContext) {
    let runtime = runtime::start().expect("a tokio runtime");
    let database = runtime.block_on(async {
        let database = autosched_db::testing::memory_db().await;
        demo::seed(&database, demo::DEFAULT_SEED)
            .await
            .expect("the demo dataset");
        for placement in repo::placements::list(&database)
            .await
            .expect("the placements")
        {
            repo::placements::remove(&database, &placement.issue_id)
                .await
                .expect("the placement is removed");
        }
        database
    });
    let services = autosched_app::testing::demo_clock_services(runtime, database, demo::settings());

    let (handle, _app_view) = open_app(services, cx);

    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("window update");
    click_page(handle, Page::Schedule, cx);

    wait_for_ui(cx, handle, "the empty state", |window, _| {
        window.try_find(LOADING_ID).is_none() && window.try_find("schedule-empty").is_some()
    });

    cx.update_window(handle, |_, window, _| {
        let empty = window.find("schedule-empty");
        assert!(empty.visible());
        assert!(
            label_of(window, "schedule-empty").contains("placed in a bucket"),
            "the empty state says why nothing is schedulable: {:?}",
            label_of(window, "schedule-empty")
        );
    })
    .expect("window update");
}
