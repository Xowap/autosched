//! UI integration tests for the application shell (spec 09).
//!
//! ```text
//! cargo test -p autosched-app --test ui_shell
//! ```
//!
//! The tests drive the production `AppView` in a headless window and assert
//! what the shell shows.

use autosched_app::app_view::{self, AppView, MAIN_TABS_ID, MainTab, STATUS_BAR_ID, SYNC_NOW_ID};
use autosched_app::services::Services;
use autosched_app::views::{BUCKETS_VIEW_ID, SCHEDULE_VIEW_ID, TRIAGE_VIEW_ID};
use autosched_app::{clock, window};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

/// Open the production shell exactly the way the binary does.
fn open_shell(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    let services = Services::without_database(clock::clock_from(None).expect("system clock"))
        .expect("services without a database");

    cx.update(gpui_kit::init);
    cx.update(|cx| cx.set_global(services));
    cx.update(app_view::bind_keys);

    cx.update(|cx| {
        gpui_kit::open_window(window::options(), cx, |window, cx| {
            window.set_window_title(window::TITLE);
            cx.new(|cx| AppView::new(window, cx))
        })
    })
    .expect("open the shell window")
}

#[gpui_kit::test]
fn the_shell_starts_on_triage_with_its_status_bar(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_shell(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        assert!(window.try_find(TRIAGE_VIEW_ID).is_some(), "triage is shown");
        assert!(window.try_find(BUCKETS_VIEW_ID).is_none());
        assert!(window.try_find(SCHEDULE_VIEW_ID).is_none());

        assert!(
            window.find(STATUS_BAR_ID).visible(),
            "the status bar is drawn"
        );
        assert!(
            window.find(SYNC_NOW_ID).visible(),
            "the sync button is drawn"
        );
        assert_eq!(
            window.find(SYNC_NOW_ID).disabled(),
            Some(true),
            "sync is not connected yet, so the button must not promise work"
        );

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
