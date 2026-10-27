//! UI integration tests on the demo dataset (spec 09 §UI integration tests).
//!
//! These tests need the screenshot/UI-test harness:
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_demo
//! ```

#![cfg(feature = "test-support")]

use autosched_app::data;
use autosched_app::demo;
use autosched_app::runtime;
use autosched_app::shell::{Page, PageHeader, nav_id};
use autosched_app::testing::{click_page, open_demo_app};
use autosched_app::views::TRIAGE_VIEW_ID;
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
        for page in Page::ALL {
            assert!(
                window.try_find(nav_id(page)).is_some(),
                "the sidebar lists {}",
                page.label()
            );
        }

        assert_eq!(
            window.find(PageHeader::id(Page::Triage)).label(),
            Some(Page::Triage.label()),
            "the page header names the page"
        );
    })
    .expect("window update");

    for page in [Page::Buckets, Page::Schedule] {
        click_page(handle, page, cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find(page.view_id()).is_some(),
                "{} renders",
                page.label()
            );
            assert_eq!(
                window.find(PageHeader::id(page)).label(),
                Some(page.label()),
                "the page header names the page"
            );
        })
        .expect("window update");
    }

    // The services the views received describe the demo dataset: the frozen
    // demo instant, the demo user and the seeded rows.
    let (now, database, settings) = cx.read_entity(&app_view, |view, _| {
        let services = view.services();
        (
            services.now(),
            services.database().clone(),
            services.settings(),
        )
    });
    assert_eq!(now, demo::now());
    assert_eq!(
        settings.work_reports.machine_name,
        demo::MACHINES[0],
        "the demo settings name this machine"
    );

    let runtime = runtime::start().expect("a tokio runtime");
    let (viewers, issues, placements) = runtime.block_on(async {
        let viewers = autosched_db::repo::accounts::viewers(&database)
            .await
            .expect("the viewers of the demo account");
        let issues = autosched_db::repo::issues::list(&database)
            .await
            .expect("issues")
            .len();
        let placements = autosched_db::repo::placements::list(&database)
            .await
            .expect("placements")
            .len();
        (viewers, issues, placements)
    });
    assert_eq!(viewers, vec![demo::USER.to_owned()]);
    assert_eq!(issues, demo::workspace().len());
    assert_eq!(placements, 8);
}
