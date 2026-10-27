//! A change-notification storm must not grow the process
//! (`docs/spec/08-ui.md` §Async & state rules: "Every view reloads when it
//! receives a relevant `DataChanged`").
//!
//! Reloading, and every database query a UI test makes, has to run as a *task*
//! on the runtime the app was built with. Starting a runtime per call is what
//! this guards against: `runtime::start()` builds a multi-thread tokio runtime
//! on a thread that parks forever, so a helper that started one per query
//! inside a polling loop leaked a runtime (and its worker threads) per
//! iteration — one test binary reached ~148 000 threads, enough to exhaust the
//! machine's process table and take the desktop with it.
//!
//! This test runs in a binary of its own: `/proc/self/task` counts the threads
//! of the whole process, so a shared binary would report the runtimes of the
//! tests running beside it.

#![cfg(feature = "test-support")]

use std::time::{Duration, Instant};

use autosched_app::demo;
use autosched_app::services::{DataChanged, Services};
use autosched_app::testing::open_demo_app;
use autosched_db::repo;
use gpui_kit::TestAppContext;

/// How many notifications the storm sends.
const STORM: usize = 200;

/// Threads the process may hold once the storm is over: the runtime the app was
/// built with (one thread plus one per core), GPUI's, and this test's.
const BOUND: usize = 128;

/// How long the test waits for the tab to catch up.
const TIMEOUT: Duration = Duration::from_secs(10);

#[gpui_kit::test]
async fn a_change_notification_storm_stays_bounded_and_keeps_reloading(cx: &mut TestAppContext) {
    let (_handle, app_view) = open_demo_app(cx);
    cx.executor().allow_parking();
    let services = cx.read(|cx| app_view.read(cx).services().clone());

    // Warm up everything that starts once: the runtime and its workers, the
    // GPUI executor, the tab's first load and its watcher.
    for _ in 0..10 {
        clients_weight(&services);
    }
    let before = threads();

    for round in 0..STORM {
        services.notify(DataChanged::Buckets);
        // The database helpers of the UI suite, on the same runtime.
        if round % 10 == 0 {
            clients_weight(&services);
        }
        // Let the tab's own task drain the notifications it received.
        if round % 50 == 0 {
            cx.run_until_parked();
        }
    }
    cx.run_until_parked();

    let after = threads();
    assert!(
        after < BOUND,
        "{after} threads in the process after {STORM} notifications ({before} before): \
         a reload or a query started a tokio runtime of its own"
    );

    // The storm did not deafen the watcher: a change after it still reloads.
    create_bucket(&services, "Storm");
    services.notify(DataChanged::Buckets);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        cx.run_until_parked();
        let shown = cx.read(|cx| {
            app_view
                .read(cx)
                .buckets_view()
                .read(cx)
                .model()
                .is_some_and(|model| model.buckets().iter().any(|bucket| bucket.name == "Storm"))
        });
        if shown {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the tab did not reload after the storm: its subscription ended"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The threads this process runs.
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .expect("the tests run on Linux, where a process lists its threads")
        .count()
}

/// The weight of the demo's `Clients` bucket, read on the app's own runtime.
fn clients_weight(services: &Services) -> i32 {
    let database = services.database().clone();
    let receiver = services.spawn(async move {
        Ok::<_, anyhow::Error>(
            repo::buckets::list(&database)
                .await?
                .into_iter()
                .find(|bucket| bucket.name == "Clients")
                .expect("the demo dataset has Clients")
                .weight,
        )
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the bucket list loads")
}

/// Write a bucket from outside the tab, as a background job would.
fn create_bucket(services: &Services, name: &str) {
    let database = services.database().clone();
    let name = name.to_owned();
    let now = demo::now();
    let receiver = services.spawn(async move {
        Ok::<_, anyhow::Error>(repo::buckets::create(&database, None, &name, now).await?)
    });
    futures::executor::block_on(receiver)
        .expect("the write task runs")
        .expect("the bucket is created");
}
