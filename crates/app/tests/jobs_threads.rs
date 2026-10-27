//! The background jobs must not grow the process
//! (`docs/spec/12-application.md` §5, `docs/spec/08-ui.md` §Async & state
//! rules).
//!
//! Every job body runs as a task on the runtime the app was built with, and
//! the runner is one task of its own: a burst of manual triggers and settings
//! changes must not leak a task, a thread or a connection. This test runs in a
//! binary of its own because `/proc/self/task` counts the threads of the whole
//! process.

#![cfg(feature = "test-support")]

use std::time::{Duration, Instant};

use autosched_app::services::{DataChanged, Services};
use autosched_app::testing::demo_services;
use autosched_db::repo;

/// How many times the test triggers the runner.
const BURST: usize = 40;

/// Threads the process may hold once the burst is over: the runtime the app
/// was built with (one thread plus one per core), GPUI's, and this test's.
const BOUND: usize = 128;

/// How long the test waits for a run to be recorded.
const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn a_burst_of_triggers_stays_bounded_and_keeps_the_jobs_running() {
    let services = demo_services();

    // Warm up: the runtime and its workers, and the runner's first job set.
    services.jobs().reconcile();
    let before = threads();

    for round in 0..BURST {
        // What the shell does: **Sync now** and a settings change that rebuilds
        // the job set.
        services.jobs().sync_now();
        if round % 5 == 0 {
            services.notify(DataChanged::Settings);
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    // Wait for the runner to have worked through the queue.
    let recorded = wait_for_runs(&services, BURST);
    let after = threads();
    assert!(
        after < BOUND,
        "{after} threads in the process after {BURST} triggers ({before} before): \
         a run or a status update started a runtime of its own"
    );
    assert!(
        recorded > 0,
        "the runner recorded nothing after the burst: its task ended"
    );
}

/// The threads this process runs.
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .expect("the tests run on Linux, where a process lists its threads")
        .count()
}

/// Wait for the runner to have recorded some runs, and return how many.
fn wait_for_runs(services: &Services, at_least: usize) -> usize {
    let database = services.database().clone();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let query = database.clone();
        let runs =
            futures::executor::block_on(services.spawn(async move {
                repo::jobs::list(&query, &repo::jobs::RunFilter::new()).await
            }))
            .expect("the query task runs")
            .expect("the runs load")
            .len();
        if runs >= at_least {
            return runs;
        }
        assert!(
            Instant::now() < deadline,
            "the runner recorded only {runs} runs"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
