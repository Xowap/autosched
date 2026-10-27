//! The composition root of the UI integration tests (`docs/spec/09-testing.md`
//! §UI integration tests).
//!
//! UI tests drive the *production* [`AppView`] on services built exactly the
//! way the binary builds them — the only difference is that the database is a
//! seeded in-memory one and the clock is frozen at the demo instant. Nothing
//! here is compiled unless the `test-support` feature is on.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, Window};

use autosched_core::clock::FixedClock;

use crate::app_view::{self, AppView};
use crate::demo;
use crate::runtime;
use crate::services::Services;
use crate::shell::{Page, nav_id};
use crate::window;

/// Open the production shell on a freshly seeded demo database.
///
/// The returned services run on their own tokio runtime and freeze the clock
/// at the demo instant, so a test can assert both what the UI shows and what
/// the views would persist.
pub fn open_demo_app(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    open_app(demo_services(), cx)
}

/// Open the production shell on `services`, in a test window.
///
/// This is the whole ceremony of the shell's composition root, so a test that
/// needs its own dataset only builds the services.
pub fn open_app(services: Services, cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    // The shell's pages load from the database on their own tokio runtime
    // (spec 00 §Runtime model), so their tasks finish on another thread and
    // wake the GPUI task from there; the test scheduler only accepts that when
    // the test allows parking (gpui-kit, "External I/O Testing").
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

/// The services of a seeded demo database, as `main.rs` builds them for
/// `--demo`.
pub fn demo_services() -> Services {
    let runtime = runtime::start().expect("start the tokio runtime");
    let database = runtime.block_on(async {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED)
            .await
            .expect("seed the demo dataset");
        db
    });
    let clock = Arc::new(FixedClock::new(demo::now()));
    Services::new(runtime, database, clock, Arc::new(demo::config()))
}

/// Show `page` the way a user does: click its item in the sidebar (spec 12 §1).
///
/// The item dispatches the page's action and GPUI answers it in the next effect
/// cycle, so this returns once a frame has drawn the page the click asked for.
pub fn click_page(handle: AnyWindowHandle, page: Page, cx: &mut TestAppContext) {
    cx.update_window(handle, |_, window, cx| window.click(nav_id(page), cx))
        .expect("window update");
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("window update");
}

/// Render frames — and let the tokio runtime finish its work — until the window
/// satisfies `ready`.
///
/// The shell and its pages read the database on the app's own tokio runtime, a
/// real thread the deterministic test executor cannot wait for, so the budget
/// here is real time. A state that is never reached fails the test: a UI test
/// that waits forever hides the bug it was written for.
pub fn wait_for_ui(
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
            .expect("the test window is open");
        if done {
            return;
        }
        assert!(Instant::now() < deadline, "the UI never reached: {what}");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}
