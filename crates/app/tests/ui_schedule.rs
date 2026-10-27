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

use std::sync::Arc;
use std::time::{Duration, Instant};

use autosched_app::app_view::{self, AppView, MAIN_TABS_ID, MainTab};
use autosched_app::demo;
use autosched_app::runtime;
use autosched_app::services::{DataChanged, Services};
use autosched_app::testing::open_demo_app;
use autosched_app::views::BUCKETS_VIEW_ID;
use autosched_app::views::schedule::{
    EXPLAIN_ID, LOADING_ID, PARAMS_SETTING, Param, RECOMPUTE_DEBOUNCE, SCHEDULE_VIEW_ID,
    SHOW_IN_BUCKETS_ID, STRATEGY_ID, TUNE_ID, WORKING_NOW_ID,
};
use autosched_app::window;
use autosched_core::clock::FixedClock;
use autosched_core::schedule::{StrategyParams, StrategyPreset};
use autosched_db::repo;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, Window};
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

/// Wait for a UI condition, pumping frames and the real clock.
///
/// The views load their data on the app's own tokio runtime — a real thread the
/// deterministic test clock cannot wait for — so the budget is real time.
fn wait_for_ui(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    what: &str,
    mut ready: impl FnMut(&mut Window, &mut App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let done = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                ready(window, cx)
            })
            .expect("the window stays open");
        if done {
            return;
        }
        assert!(Instant::now() < deadline, "the UI never reached: {what}");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Show the Scheduling tab of an open shell.
fn show_schedule(handle: AnyWindowHandle, cx: &mut TestAppContext) {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window
            .within(MAIN_TABS_ID)
            .click(MainTab::Schedule.index(), cx);
        window.render_frame(cx);
    })
    .expect("window update");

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

#[gpui_kit::test]
fn the_schedule_tab_lists_the_ranked_suggestions(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        // Balanced, on the demo dataset: the first two suggestions are the
        // overdue logistics tickets.
        assert_eq!(row_identifier(window, 1), "LOG-22");
        assert_eq!(row_identifier(window, 2), "LOG-23");
        assert!(
            value_is(window, STRATEGY_ID, "Balanced"),
            "the strategy control shows the preset the defaults are"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn switching_the_strategy_changes_the_suggestion_order(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            row_identifier(window, 3),
            "LOG-23",
            "Balanced leads with the overdue logistics tickets"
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
    wait_for_ui(cx, handle, "the order of Priority first", |window, _| {
        value_is(window, STRATEGY_ID, "Priority first") && row_identifier(window, 3) == "LOG-32"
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
            !window.find("tune-panel").visible(),
            "the Tune panel starts collapsed"
        );
        window.click(TUNE_ID, cx);
        window.render_frame(cx);
        assert!(window.find("tune-panel").visible());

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

    // The recompute behind the debounce finished without an error.
    wait_for_ui(cx, handle, "the recomputed list", |window, _| {
        window.try_find(LOADING_ID).is_none() && window.try_find(row(1)).is_some()
    });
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

        window.click(row(1), cx);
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
        assert!(window.find(SHOW_IN_BUCKETS_ID).visible());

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

#[gpui_kit::test]
fn show_in_buckets_asks_the_shell_for_the_sequence(cx: &mut TestAppContext) {
    let (handle, app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row(1), cx);
        window.render_frame(cx);
        window.click(SHOW_IN_BUCKETS_ID, cx);
    })
    .expect("window update");

    // The button's event reaches the shell as an effect, and the shell answers
    // it by switching tabs.
    wait_for_ui(cx, handle, "the Work buckets tab", |window, _| {
        window.try_find(BUCKETS_VIEW_ID).is_some()
    });

    cx.update_window(handle, |_, window, _| {
        assert!(window.try_find(SCHEDULE_VIEW_ID).is_none());
    })
    .expect("window update");

    // LOG-22 belongs to the LOG-20 sequence (docs/spec/09, demo dataset).
    let requested = cx.read_entity(&app_view, |view, _| {
        view.pending_bucket_sequence().map(str::to_owned)
    });
    let root = cx.read_entity(&app_view, |view, _| {
        let database = view.services().database().clone();
        let runtime = runtime::start().expect("a tokio runtime");
        runtime
            .block_on(repo::issues::get_by_identifier(&database, "LOG-20"))
            .expect("the issue row")
            .map(|issue| issue.id)
    });
    assert_eq!(requested, root, "the request carries the sequence root");
}

#[gpui_kit::test]
fn the_arrow_keys_move_the_selection(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_schedule(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row(1), cx);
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

    // The whole LOG sequence is gone with its root: another ticket leads now.
    wait_for_ui(cx, handle, "the reloaded list", |window, _| {
        window.try_find(row(1)).is_some()
            && row_identifier(window, 1) == "LOG-32"
            && window.try_find(row(11)).is_none()
    });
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
            "Working now: GAZ-103, interval ended 3 min ago"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn an_empty_schedule_explains_why(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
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
    let services = Services::new(
        runtime,
        database,
        Arc::new(FixedClock::new(demo::now())),
        Arc::new(demo::config()),
    );

    cx.update(gpui_kit::init);
    cx.update(app_view::bind_keys);
    let handle = cx
        .update(|cx| {
            gpui_kit::open_window(window::options(), cx, |window, cx| {
                window.set_window_title(window::TITLE);
                cx.new(|cx| AppView::new(services, window, cx))
            })
        })
        .expect("the shell opens");

    cx.update_window(handle.0, |_, window, cx| {
        window.render_frame(cx);
        window
            .within(MAIN_TABS_ID)
            .click(MainTab::Schedule.index(), cx);
        window.render_frame(cx);
    })
    .expect("window update");

    wait_for_ui(cx, handle.0, "the empty state", |window, _| {
        window.try_find(LOADING_ID).is_none() && window.try_find("schedule-empty").is_some()
    });

    cx.update_window(handle.0, |_, window, _| {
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
