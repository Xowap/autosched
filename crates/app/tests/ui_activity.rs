//! UI integration tests for the status panel, **Sync now**, the failure
//! notification and the Activity page (`docs/spec/12-application.md` §1, §3,
//! §4; `docs/spec/09-testing.md` §UI integration tests).
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_activity
//! ```
//!
//! The tests drive the production `AppView` on the demo dataset, whose
//! `demo::seed_activity` recorded runs and log lines — so the page shows what
//! the application really stores, never a fixture handed to the view.

#![cfg(feature = "test-support")]

use std::time::Duration;

use autosched_app::app_view::SYNC_NOW_ID;
use autosched_app::jobs::{JobId, JobState, StatusSnapshot};
use autosched_app::services::Services;
use autosched_app::settings::SettingsSection;
use autosched_app::settings::window::test_id;
use autosched_app::shell::{Page, STATUS_PANEL_ID, count_id, nav_id, status_row_id};
use autosched_app::testing::{open_demo_app, wait_for_ui};
use autosched_app::views::activity::{
    ACTIVITY_VIEW_ID, CHAIN_ID, DETAIL_ID, log_line_id, run_id, run_status_id,
};
use autosched_app::views::schedule::SCHEDULE_VIEW_ID;
use autosched_app::views::triage::TRIAGE_VIEW_ID;
use autosched_db::repo;
use autosched_db::row::{JobRunRow, LogEntryRow};
use chrono::{DateTime, TimeDelta, Utc};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, TestAppContext};

/// The failed run of the demo dataset (`demo::seed_activity`).
const FAILED_RUN: i32 = 5;

/// How long a test waits for the runner's answer.
const TIMEOUT: Duration = Duration::from_secs(15);

/// The demo instant (`docs/spec/09-testing.md`).
fn demo_now() -> DateTime<Utc> {
    autosched_app::demo::now()
}

/// The runs recorded, read on the app's own runtime.
fn runs(services: &Services) -> Vec<JobRunRow> {
    let database = services.database().clone();
    futures::executor::block_on(
        services
            .spawn(async move { repo::jobs::list(&database, &repo::jobs::RunFilter::new()).await }),
    )
    .expect("the query task runs")
    .expect("the runs load")
}

/// The log lines recorded, read on the app's own runtime.
fn log_lines(services: &Services) -> Vec<LogEntryRow> {
    let database = services.database().clone();
    futures::executor::block_on(
        services
            .spawn(async move { repo::logs::list(&database, &repo::logs::LogFilter::new()).await }),
    )
    .expect("the query task runs")
    .expect("the log loads")
}

/// What the runner reports right now.
fn status(services: &Services) -> StatusSnapshot {
    services.jobs().status().borrow().clone()
}

/// Whether the panel draws the row of `job`, after a frame.
fn has_row(cx: &mut TestAppContext, handle: AnyWindowHandle, job: JobId) -> bool {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(status_row_id(job)).is_some()
    })
    .expect("window update")
}

/// Wait for the panel to have the row of `job`: the runner publishes the first
/// registry on its own task, so the panel is empty for the first frames.
fn wait_for_row(cx: &mut TestAppContext, handle: AnyWindowHandle, job: JobId) {
    wait_for_ui(cx, handle, &format!("the row of {job:?}"), |window, _| {
        window.try_find(status_row_id(job)).is_some()
    });
}

/// The accessible name of an element, after a frame.
fn label_of(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<ElementId>) -> String {
    let id = id.into();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.find(id).label().unwrap_or_default().to_owned()
    })
    .expect("window update")
}

/// Every open window that shows the Settings window (`ui_settings` finds it
/// the same way).
fn settings_windows(cx: &mut TestAppContext) -> Vec<AnyWindowHandle> {
    let handles = cx.update(|cx| cx.windows());
    let mut settings = Vec::new();
    for handle in handles {
        let shows = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window
                    .try_find(autosched_app::settings::SETTINGS_WINDOW_ID)
                    .is_some()
            })
            .unwrap_or(false);
        if shows {
            settings.push(handle);
        }
    }
    settings
}

/// Wait for the Settings window, and return its handle.
fn wait_for_settings(cx: &mut TestAppContext) -> AnyWindowHandle {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        if let Some(handle) = settings_windows(cx).first() {
            return *handle;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the Settings window never opened"
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui_kit::test]
fn the_status_panel_has_a_row_per_job_and_says_what_it_knows(cx: &mut TestAppContext) {
    let (handle, app_view) = open_demo_app(cx);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());

    wait_for_ui(cx, handle, "the status panel", |window, _| {
        window.try_find(STATUS_PANEL_ID).is_some()
    });
    wait_for_row(cx, handle, JobId::WorkReports);

    // One row per background job (spec 12 §1).
    for job in [
        JobId::LinearSync { account_id: 1 },
        JobId::WorkReports,
        JobId::Estimates,
        JobId::Backup,
    ] {
        assert!(has_row(cx, handle, job), "the panel lists {job:?}");
    }
    assert!(
        !has_row(cx, handle, JobId::Restore),
        "a restore is an action, not a background job"
    );

    // What the panel tells apart: a job with a recorded success, one that is
    // configured and has never run, and one that cannot run at all.
    let snapshot = status(&services);
    assert_eq!(
        snapshot.get(JobId::WorkReports).map(|row| row.state()),
        Some(&JobState::Idle {
            last_ok_at: Some(demo_now() - TimeDelta::minutes(2))
        }),
        "the demo dataset recorded a successful ingestion"
    );
    assert_eq!(
        snapshot.get(JobId::Estimates).map(|row| row.state()),
        Some(&JobState::NotConfigured {
            section: SettingsSection::Estimation
        }),
        "the demo settings configure no OpenRouter key"
    );

    // The row says it in words, not only in colour (spec 12 §1).
    let label = label_of(cx, handle, status_row_id(JobId::Backup));
    assert!(
        label.contains("not configured") && label.contains("Settings › Backup"),
        "the row names its state and where to fix it: {label:?}"
    );
}

#[gpui_kit::test]
fn a_not_configured_row_opens_the_settings_that_would_fix_it(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_demo_app(cx);
    wait_for_ui(cx, handle, "the status panel", |window, _| {
        window.try_find(STATUS_PANEL_ID).is_some()
    });
    wait_for_row(cx, handle, JobId::Estimates);

    cx.update_window(handle, |_, window, cx| {
        window.click(status_row_id(JobId::Estimates), cx);
    })
    .expect("window update");

    // The Settings window opens on the section that configures Estimates: its
    // Test button is drawn only there (spec 12 §1, §2).
    let settings = wait_for_settings(cx);
    let on_estimation = cx
        .update_window(settings, |_, window, cx| {
            window.render_frame(cx);
            window.try_find(test_id("estimation")).is_some()
        })
        .expect("window update");
    assert!(on_estimation, "the row opened Settings › Estimation");
}

#[gpui_kit::test]
fn a_status_row_answers_the_keyboard(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_demo_app(cx);
    wait_for_ui(cx, handle, "the status panel", |window, _| {
        window.try_find(STATUS_PANEL_ID).is_some()
    });
    wait_for_row(cx, handle, JobId::WorkReports);

    // The rows are controls, not pictures: Tab reaches them (they are tab
    // stops) and Enter does what a click does (spec 12 §1; Design Guides
    // §Accessibility: everything operable with the pointer is operable with the
    // keyboard).
    let row = status_row_id(JobId::WorkReports);
    let focused = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            for _ in 0..32 {
                if window.find(row.clone()).focused() == Some(true) {
                    return true;
                }
                window.press("tab", cx);
            }
            false
        })
        .expect("window update");
    assert!(focused, "Tab never reached the status panel's rows");

    cx.update_window(handle, |_, window, cx| window.press("enter", cx))
        .expect("window update");

    wait_for_ui(cx, handle, "the Activity page", |window, _| {
        window.try_find(ACTIVITY_VIEW_ID).is_some()
    });
    wait_for_ui(cx, handle, "the work-report runs", |window, cx| {
        window.render_frame(cx);
        window.try_find(run_id(2)).is_some() && window.try_find(run_id(1)).is_none()
    });
}

#[gpui_kit::test]
fn clicking_a_job_row_opens_activity(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_demo_app(cx);
    wait_for_ui(cx, handle, "the status panel", |window, _| {
        window.try_find(STATUS_PANEL_ID).is_some()
    });
    wait_for_row(cx, handle, JobId::WorkReports);

    cx.update_window(handle, |_, window, cx| {
        window.click(status_row_id(JobId::WorkReports), cx);
    })
    .expect("window update");

    wait_for_ui(cx, handle, "the Activity page", |window, _| {
        window.try_find(ACTIVITY_VIEW_ID).is_some()
    });
    // Filtered on that job: its run is listed, the other jobs' are not. The
    // page renders once before the filter lands, so waiting for the run to
    // *appear* is not enough: the others have to be gone.
    wait_for_ui(cx, handle, "the work-report runs", |window, cx| {
        window.render_frame(cx);
        window.try_find(run_id(2)).is_some() && window.try_find(run_id(1)).is_none()
    });
    let shown: Vec<i32> = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // Every run the demo dataset recorded, as `runs()` numbers them.
            (1..=6)
                .filter(|id| window.try_find(run_id(*id)).is_some())
                .collect()
        })
        .expect("window update");
    assert_eq!(
        shown,
        vec![2],
        "the Work reports row opens Activity on the work-report runs"
    );
}

#[gpui_kit::test]
fn the_activity_page_lists_the_runs_the_log_and_the_error_chain(cx: &mut TestAppContext) {
    let (handle, app_view) = open_demo_app(cx);
    cx.update_window(handle, |_, window, cx| {
        window.click(nav_id(Page::Activity), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the activity page", |window, _| {
        window.try_find(run_id(1)).is_some()
    });

    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    let recorded = runs(&services);
    assert_eq!(recorded.len(), 6, "the demo dataset recorded six runs");
    assert!(!log_lines(&services).is_empty(), "and a log");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for run in &recorded {
            assert!(
                window.try_find(run_id(run.id)).is_some(),
                "the list shows run {}",
                run.id
            );
        }
        assert!(
            window.try_find(log_line_id(1)).is_some(),
            "the log viewer lists the lines the demo dataset recorded"
        );
    })
    .expect("window update");

    // The status of a run is a word as well as a colour (spec 12 §3): the row
    // carries the state in its own lane, so the list is readable without the
    // dot.
    assert_eq!(
        label_of(cx, handle, run_status_id(1)),
        "Succeeded",
        "a successful run says so in words"
    );
    assert_eq!(
        label_of(cx, handle, run_status_id(FAILED_RUN)),
        "Failed",
        "the failed run says so in words"
    );

    // Selecting the failed run shows its error chain and the hint of §4.
    cx.update_window(handle, |_, window, cx| {
        window.click(run_id(FAILED_RUN), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the run detail", |window, _| {
        window.try_find(DETAIL_ID).is_some()
    });
    let chain = label_of(cx, handle, CHAIN_ID);
    assert!(chain.contains("401"), "the chain is shown: {chain:?}");
    assert!(chain.contains("caused by"), "every source level: {chain:?}");
}

#[gpui_kit::test]
fn sync_now_runs_the_jobs_and_a_failure_notifies_with_details(cx: &mut TestAppContext) {
    let (handle, app_view) = open_demo_app(cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(SYNC_NOW_ID, cx);
    })
    .expect("window update");

    // The demo account points at an endpoint nothing answers: the run fails,
    // and the shell raises the notification of spec 12 §1 from the job event.
    wait_for_ui(cx, handle, "the failure notification", |window, _| {
        window.try_find("notification-details").is_some()
    });

    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    let failed = runs(&services)
        .into_iter()
        .find(|run| run.job == "linear-sync:1" && run.trigger == "manual")
        .expect("the manual run is in Activity");
    assert_eq!(failed.status, repo::jobs::ERROR);
    assert!(failed.error_chain.is_some(), "with its chain");

    // **Details** opens that run in Activity (spec 12 §1).
    cx.update_window(handle, |_, window, cx| {
        window.click("notification-details", cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the run in Activity", |window, _| {
        window.try_find(ACTIVITY_VIEW_ID).is_some() && window.try_find(run_id(failed.id)).is_some()
    });
    wait_for_ui(cx, handle, "its detail", |window, _| {
        window.try_find(DETAIL_ID).is_some()
    });
}

#[gpui_kit::test]
fn the_activity_badge_counts_the_failures_the_user_has_not_read(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_demo_app(cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(SYNC_NOW_ID, cx);
    })
    .expect("window update");

    wait_for_ui(cx, handle, "the Activity badge", |window, _| {
        window.try_find(count_id(Page::Activity)).is_some()
    });

    cx.update_window(handle, |_, window, cx| {
        window.click(nav_id(Page::Activity), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the badge to clear", |window, _| {
        window.try_find(count_id(Page::Activity)).is_none()
    });
}

#[gpui_kit::test]
fn the_shell_keeps_its_destinations_while_activity_is_shown(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_demo_app(cx);
    cx.update_window(handle, |_, window, cx| {
        window.click(nav_id(Page::Activity), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "Activity", |window, _| {
        window.try_find(ACTIVITY_VIEW_ID).is_some()
    });

    cx.update_window(handle, |_, window, cx| {
        window.click(nav_id(Page::Schedule), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "Scheduling", |window, _| {
        window.try_find(SCHEDULE_VIEW_ID).is_some()
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(ACTIVITY_VIEW_ID).is_none(),
            "Activity is gone"
        );
        assert!(window.try_find(TRIAGE_VIEW_ID).is_none());
    })
    .expect("window update");
}
