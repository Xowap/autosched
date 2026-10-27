//! UI integration tests for the application shell (`docs/spec/09-testing.md`
//! §UI integration tests, `docs/spec/12-application.md` §1).
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_shell
//! ```
//!
//! The tests drive the production `AppView` in a headless window, on the
//! services they build themselves, and assert what the shell shows.

#![cfg(feature = "test-support")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use autosched_app::app_view::{self, APP_VIEW_ID, AppView};
use autosched_app::data::Dataset;
use autosched_app::services::{DataChanged, Services};
use autosched_app::shell::{LAST_PAGE_KEY, Page, count_id, nav_id};
use autosched_app::testing::{click_page, open_demo_app, wait_for_ui};
use autosched_app::views::{BUCKETS_VIEW_ID, SCHEDULE_VIEW_ID, TRIAGE_VIEW_ID};
use autosched_app::{runtime, window};
use autosched_core::clock::FixedClock;
use autosched_core::sequence;
use autosched_db::repo;
use chrono::{DateTime, TimeZone as _, Utc};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

/// How long a test waits for a write that runs on the tokio runtime.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The instant the shell's injected clock is frozen at.
fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
        .single()
        .expect("a valid instant")
}

/// The services of an empty database, frozen at a fixed instant.
fn empty_services() -> Services {
    let runtime = runtime::start().expect("a tokio runtime");
    let database = runtime.block_on(autosched_db::testing::memory_db());
    Services::new(
        runtime,
        database,
        Arc::new(FixedClock::new(fixed_now())),
        Arc::new(autosched_db::Config::default()),
    )
}

/// Open the production shell exactly the way the binary does: this test is the
/// composition root and injects its own services.
fn open_shell(services: Services, cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    // The pages load from the database on a real tokio runtime (spec 00
    // §Runtime model), so their tasks finish on another thread and wake the
    // GPUI task from there. GPUI's test scheduler only accepts that when the
    // test allows parking (gpui-kit, "External I/O Testing").
    cx.dispatcher.allow_parking();
    cx.executor().allow_parking();

    cx.update(gpui_kit::init);
    cx.update(app_view::bind_keys);

    open_page_window(services, cx)
}

/// A shell window on an application that is already initialised: the shell the
/// settings of a previous one are read back by.
fn open_page_window(
    services: Services,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<AppView>) {
    cx.update(|cx| {
        gpui_kit::open_window(window::options(), cx, |window, cx| {
            window.set_window_title(window::TITLE);
            cx.new(|cx| AppView::new(services, window, cx))
        })
    })
    .expect("open the shell window")
}

/// Wait for a database query to satisfy `check`, in real time.
fn wait_for_db<T>(mut query: impl FnMut() -> T, check: impl Fn(&T) -> bool) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let value = query();
        if check(&value) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "the database did not reach the expected state within {TIMEOUT:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The page a shell was opened on, as its sidebar shows it.
fn selected_page(cx: &mut TestAppContext, handle: AnyWindowHandle) -> Page {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        Page::ALL
            .into_iter()
            .find(|page| window.find(nav_id(*page)).selected() == Some(true))
            .expect("exactly one sidebar item is selected")
    })
    .expect("window update")
}

#[gpui_kit::test]
fn the_shell_starts_on_triage(cx: &mut TestAppContext) {
    let (handle, app_view) = open_shell(empty_services(), cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        assert!(window.try_find(APP_VIEW_ID).is_some(), "the shell is drawn");
        assert!(window.try_find(TRIAGE_VIEW_ID).is_some(), "triage is shown");
        assert!(window.try_find(BUCKETS_VIEW_ID).is_none());
        assert!(window.try_find(SCHEDULE_VIEW_ID).is_none());

        for page in Page::ALL {
            assert_eq!(
                window.find(nav_id(page)).selected(),
                Some(page == Page::Triage),
                "only the triage item of the sidebar is selected"
            );
        }
    })
    .expect("window update");

    assert_eq!(
        cx.read_entity(&app_view, |view, _| view.services().now()),
        fixed_now(),
        "the shell runs on the services the composition root injected"
    );
}

#[gpui_kit::test]
fn clicking_a_sidebar_item_shows_that_page(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_shell(empty_services(), cx);
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("window update");

    for page in Page::ALL {
        click_page(handle, page, cx);

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);

            assert!(
                window.try_find(page.view_id()).is_some(),
                "clicking {} shows its page",
                page.label()
            );
            for other in Page::ALL.into_iter().filter(|other| *other != page) {
                assert!(
                    window.try_find(other.view_id()).is_none(),
                    "{} left {} on screen",
                    page.label(),
                    other.label()
                );
            }
            for other in Page::ALL {
                assert_eq!(
                    window.find(nav_id(other)).selected(),
                    Some(other == page),
                    "{} is the selected destination after clicking {}",
                    other.label(),
                    page.label()
                );
            }
        })
        .expect("window update");
    }
}

#[gpui_kit::test]
fn the_page_shortcuts_show_that_page(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_shell(empty_services(), cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        for page in [Page::Buckets, Page::Schedule, Page::Triage] {
            window.press(page.shortcut(), cx);

            assert!(
                window.try_find(page.view_id()).is_some(),
                "{} shows {}",
                page.shortcut(),
                page.label()
            );
            assert_eq!(
                window.find(nav_id(page)).selected(),
                Some(true),
                "{} selects {} in the sidebar",
                page.shortcut(),
                page.label()
            );
        }
    })
    .expect("window update");
}

#[gpui_kit::test]
fn the_shell_reopens_on_the_last_page(cx: &mut TestAppContext) {
    let services = empty_services();
    let (handle, _app_view) = open_shell(services.clone(), cx);

    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("window update");
    click_page(handle, Page::Schedule, cx);

    // The write runs on the tokio runtime, so the test waits for it in real
    // time instead of assuming it landed with the click.
    let stored = wait_for_db(
        || stored_page(&services),
        |stored| stored.as_deref() == Some("schedule"),
    );
    assert_eq!(stored, Some("schedule".to_owned()));

    let (second, _app_view) = open_page_window(services, cx);
    wait_for_ui(cx, second, "the scheduling page", |window, _| {
        window.try_find(SCHEDULE_VIEW_ID).is_some()
    });
    assert_eq!(selected_page(cx, second), Page::Schedule);
}

#[gpui_kit::test]
fn the_triage_item_carries_the_real_count(cx: &mut TestAppContext) {
    let (handle, app_view) = open_demo_app(cx);

    // The pill is drawn from the loaded rows, so it appears with them.
    wait_for_ui(cx, handle, "the triage count", |window, _| {
        window.try_find(count_id(Page::Triage)).is_some()
    });

    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    let waiting = triage_count(&services);
    assert!(waiting > 0, "the demo dataset leaves tickets in triage");

    let shown = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window
                .find(count_id(Page::Triage))
                .label()
                .map(str::to_owned)
        })
        .expect("window update");
    assert_eq!(
        shown.as_deref(),
        Some(waiting.to_string().as_str()),
        "the sidebar counts what triage holds"
    );

    // Empty triage carries no badge: a permanent "0" would only be noise.
    place_every_sequence(&services);
    wait_for_ui(cx, handle, "an empty triage", |window, _| {
        window.try_find(count_id(Page::Triage)).is_none()
    });
}

/// The page the settings remember, read on the app's own runtime.
fn stored_page(services: &Services) -> Option<String> {
    let db = services.database().clone();
    futures::executor::block_on(
        services.spawn(async move { repo::settings::get::<String>(&db, LAST_PAGE_KEY).await }),
    )
    .expect("the query task runs")
    .expect("the settings are readable")
}

/// How many sequences wait in triage, read from the database rather than from
/// the view that draws the badge.
fn triage_count(services: &Services) -> usize {
    let database = services.database().clone();
    let config = services.config().clone();
    let receiver = services.spawn(async move {
        let dataset = Dataset::load(&database, &config).await?;
        let sequences = sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded);
        Ok::<usize, anyhow::Error>(sequences.len())
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the demo dataset loads")
}

/// Place every triage sequence in the root of the tree, so triage is empty
/// (the staged dataset of the `empty-triage` screenshot).
fn place_every_sequence(services: &Services) {
    let database = services.database().clone();
    let config = services.config().clone();
    let now = services.now();
    let receiver = services.spawn(async move {
        let dataset = Dataset::load(&database, &config).await?;
        for sequence in sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded) {
            repo::placements::append(&database, &sequence.root_id, None, now).await?;
        }
        Ok::<_, anyhow::Error>(())
    });
    futures::executor::block_on(receiver)
        .expect("the write task runs")
        .expect("every sequence is placed");

    // The badge follows the rows the page loads, so the page has to hear about
    // the change the test just made behind its back.
    services.notify(DataChanged::Buckets);
}
