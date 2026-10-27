//! UI integration tests on the demo dataset (spec 09 §UI integration tests).
//!
//! These tests need the screenshot/UI-test harness:
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_demo
//! ```

#![cfg(feature = "test-support")]

use autosched_app::app_view::{MAIN_TABS_ID, MainTab};
use autosched_app::data;
use autosched_app::demo;
use autosched_app::runtime;
use autosched_app::testing::open_demo_app;
use autosched_app::views::{BUCKETS_VIEW_ID, SCHEDULE_VIEW_ID, TRIAGE_VIEW_ID};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};

/// The helper of spec 09: the production shell on a seeded demo database.
#[gpui_kit::test]
fn the_demo_app_opens_on_the_seeded_dataset(cx: &mut TestAppContext) {
    let (handle, app_view) = open_demo_app(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(TRIAGE_VIEW_ID).is_some(),
            "the shell starts on triage"
        );
        assert_eq!(
            window
                .within(MAIN_TABS_ID)
                .find(MainTab::Triage.index())
                .selected(),
            Some(true)
        );

        for (tab, view_id) in [
            (MainTab::Buckets, BUCKETS_VIEW_ID),
            (MainTab::Schedule, SCHEDULE_VIEW_ID),
        ] {
            window.within(MAIN_TABS_ID).click(tab.index(), cx);
            window.render_frame(cx);
            assert!(window.try_find(view_id).is_some(), "{view_id} renders");
        }
    })
    .expect("window update");

    // The services the views received describe the demo dataset: the frozen
    // demo instant, the demo user and the seeded rows.
    let (now, database, config) = cx.read_entity(&app_view, |view, _| {
        let services = view.services();
        (
            services.now(),
            services.database().clone(),
            services.config().clone(),
        )
    });
    assert_eq!(now, demo::now());
    assert_eq!(config.user.linear_user_id, demo::USER);

    let runtime = runtime::start().expect("a tokio runtime");
    let (user, issues, placements) = runtime.block_on(async {
        let user = data::user(&database, &config).await.expect("a user");
        let issues = autosched_db::repo::issues::list(&database)
            .await
            .expect("issues")
            .len();
        let placements = autosched_db::repo::placements::list(&database)
            .await
            .expect("placements")
            .len();
        (user, issues, placements)
    });
    assert_eq!(user, demo::USER);
    assert_eq!(issues, demo::workspace().len());
    assert_eq!(placements, 8);
}
