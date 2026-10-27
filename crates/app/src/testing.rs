//! The composition root of the UI integration tests (`docs/spec/09-testing.md`
//! §UI integration tests).
//!
//! UI tests drive the *production* [`AppView`] on services built exactly the
//! way the binary builds them — the only difference is that the database is a
//! seeded in-memory one and the clock is frozen at the demo instant. Nothing
//! here is compiled unless the `test-support` feature is on.

use std::sync::Arc;

use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};

use autosched_core::clock::FixedClock;

use crate::app_view::{self, AppView};
use crate::demo;
use crate::runtime;
use crate::services::Services;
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
    // The shell's tabs load from the database on their own tokio runtime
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
