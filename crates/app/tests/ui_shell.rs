//! UI integration tests for the application shell (spec 09).
//!
//! ```text
//! cargo test -p autosched-app --test ui_shell
//! ```
//!
//! The tests drive the production `AppView` in a headless window, on the
//! services they build themselves, and assert what the shell shows.

use std::sync::Arc;

use autosched_app::app_view::{self, AppView, MAIN_TABS_ID, MainTab};
use autosched_app::services::Services;
use autosched_app::views::{BUCKETS_VIEW_ID, SCHEDULE_VIEW_ID, TRIAGE_VIEW_ID};
use autosched_app::{runtime, window};
use autosched_core::clock::FixedClock;
use chrono::{DateTime, TimeZone as _, Utc};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

/// The instant the shell's injected clock is frozen at.
fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
        .single()
        .expect("a valid instant")
}

/// Open the production shell exactly the way the binary does: this test is the
/// composition root and injects its own services.
fn open_shell(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    // The tabs load from the database on a real tokio runtime (spec 00
    // §Runtime model), so their tasks finish on another thread and wake the
    // GPUI task from there. GPUI's test scheduler only accepts that when the
    // test allows parking (gpui-kit, "External I/O Testing").
    cx.dispatcher.allow_parking();

    let runtime = runtime::start().expect("a tokio runtime");
    let database = runtime.block_on(autosched_db::testing::memory_db());
    let services = Services::new(
        runtime,
        database,
        Arc::new(FixedClock::new(fixed_now())),
        Arc::new(autosched_db::Config::default()),
    );

    // The tab views load their rows on the tokio runtime, outside the test
    // executor: parking has to be allowed for the wake-up that comes back.
    cx.executor().allow_parking();
    cx.update(gpui_kit::init);
    cx.update(app_view::bind_keys);

    cx.update(|cx| {
        gpui_kit::open_window(window::options(), cx, |window, cx| {
            window.set_window_title(window::TITLE);
            cx.new(|cx| AppView::new(services, window, cx))
        })
    })
    .expect("open the shell window")
}

#[gpui_kit::test]
fn the_shell_starts_on_triage(cx: &mut TestAppContext) {
    let (handle, app_view) = open_shell(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        assert!(window.try_find(TRIAGE_VIEW_ID).is_some(), "triage is shown");
        assert!(window.try_find(BUCKETS_VIEW_ID).is_none());
        assert!(window.try_find(SCHEDULE_VIEW_ID).is_none());

        assert_eq!(
            window
                .within(MAIN_TABS_ID)
                .find(MainTab::Triage.index())
                .selected(),
            Some(true),
            "the triage tab is the selected tab"
        );
    })
    .expect("window update");

    assert_eq!(
        cx.read_entity(&app_view, |view, _| view.services().now()),
        fixed_now(),
        "the shell runs on the services the composition root injected"
    );
}

#[gpui_kit::test]
fn clicking_each_tab_shows_that_tab_view(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_shell(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        for (tab, view_id) in [
            (MainTab::Buckets, BUCKETS_VIEW_ID),
            (MainTab::Schedule, SCHEDULE_VIEW_ID),
            (MainTab::Triage, TRIAGE_VIEW_ID),
        ] {
            window.within(MAIN_TABS_ID).click(tab.index(), cx);
            window.render_frame(cx);

            assert!(
                window.try_find(view_id).is_some(),
                "clicking {} shows {view_id}",
                tab.label()
            );
            for other in MainTab::ALL {
                let other_id = match other {
                    MainTab::Triage => TRIAGE_VIEW_ID,
                    MainTab::Buckets => BUCKETS_VIEW_ID,
                    MainTab::Schedule => SCHEDULE_VIEW_ID,
                };
                if other == tab {
                    continue;
                }
                assert!(
                    window.try_find(other_id).is_none(),
                    "{} leaves {other_id} out of the frame",
                    tab.label()
                );
            }
            assert_eq!(
                window.within(MAIN_TABS_ID).find(tab.index()).selected(),
                Some(true),
                "{} is the selected tab",
                tab.label()
            );
        }
    })
    .expect("window update");
}

#[gpui_kit::test]
fn the_tab_shortcuts_switch_tabs(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_shell(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        window.press("secondary-2", cx);
        assert!(
            window.try_find(BUCKETS_VIEW_ID).is_some(),
            "secondary-2 shows the work buckets"
        );

        window.press("secondary-3", cx);
        assert!(
            window.try_find(SCHEDULE_VIEW_ID).is_some(),
            "secondary-3 shows the schedule"
        );

        window.press("secondary-1", cx);
        assert!(
            window.try_find(TRIAGE_VIEW_ID).is_some(),
            "secondary-1 shows triage"
        );
    })
    .expect("window update");
}
