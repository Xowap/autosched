//! The composition root of the UI integration tests (`docs/spec/09-testing.md`
//! §UI integration tests).
//!
//! UI tests drive the *production* [`AppView`] on services built exactly the
//! way the binary builds them — the only difference is that the database is a
//! seeded in-memory one and the clock is frozen at the demo instant. Nothing
//! here is compiled unless the `test-support` feature is on.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, Window};

use autosched_core::clock::FixedClock;
use autosched_db::Settings;
use autosched_db::secrets::{MemorySecrets, Secrets as _};

use crate::app_view::{self, AppView};
use crate::connections::FakeConnections;
use crate::demo;
use crate::runtime;
use crate::services::DataChanged;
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
/// `--demo`, with the test doubles.
///
/// The seeded accounts have a demo API key in the in-memory store, so the
/// screenshots can show a connection that works: the keys never leave this
/// process, and the live `--demo` app starts without one (its store is its own).
/// The fake connections report the demo account's own viewer and workspace, so
/// a Test connection leaves the seeded database alone.
///
/// The background jobs are attached to fakes too — a local Linear endpoint, the
/// offline estimator, an in-memory bucket, and the demo's
/// [`FakeEverhour`](autosched_everhour::FakeEverhour) — and to a timer only a
/// test releases, so nothing here reaches a network or runs behind a test's
/// back.
pub fn demo_services() -> Services {
    demo_services_with(Arc::new(
        crate::jobs::FakeJobClients::new(
            "http://127.0.0.1:9/graphql",
            Arc::new(crate::jobs::FakeBackup::new(
                std::path::PathBuf::from("/nonexistent/autosched.db"),
                Arc::new(FixedClock::new(demo::now())),
            )),
        )
        .with_everhour(Arc::new(demo::everhour()))
        // The demo machine holds the plugin this build installs, so the Work
        // reports section has an installed state to show (spec 05 §3).
        .with_machines(Arc::new(crate::machines::FakeMachines::demo(&config_dir()))),
    ))
}

/// The services of a seeded demo database whose jobs reach `clients`.
///
/// The demo keys of both services are in the in-memory store (spec 12 §2): the
/// Everhour export preview of spec 11 §3b only exists while an account is
/// configured, so the screenshots and the UI tests need one.
pub fn demo_services_with(clients: Arc<dyn crate::jobs::JobClients>) -> Services {
    demo_services_in(data_dir(), clients)
}

/// The services of a seeded demo database whose **work-report tree** is
/// `data_dir`.
///
/// A test that *writes* work reports — the manual Start/Stop markers of
/// `docs/spec/08-ui.md` §Quick actions — owns the tree it writes in: the shared
/// test directory is read by every other test's pages, which would then see the
/// markers of a test that has nothing to do with them.
pub fn demo_services_in(
    data_dir: std::path::PathBuf,
    clients: Arc<dyn crate::jobs::JobClients>,
) -> Services {
    let runtime = runtime::start().expect("start the tokio runtime");
    let database = runtime.block_on(async {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED)
            .await
            .expect("seed the demo dataset");
        db
    });
    let secrets = Arc::new(MemorySecrets::new());
    for name in [
        autosched_db::settings::secret::linear(demo::ACCOUNT_ID),
        autosched_db::settings::secret::everhour(demo::EVERHOUR_ACCOUNT_ID),
    ] {
        futures::executor::block_on(secrets.set(&name, "demo-key"))
            .expect("the in-memory store accepts a secret");
    }
    let process = crate::services::Process::with_jobs(
        None,
        home(),
        data_dir,
        config_dir(),
        clients,
        Arc::new(crate::jobs::ManualTimer::new()),
    );
    Services::new(
        runtime,
        database,
        Arc::new(FixedClock::new(demo::now())),
        demo::settings(),
        secrets as Arc<dyn autosched_db::secrets::Secrets>,
        Arc::new(FakeConnections::demo()),
        process,
    )
}

/// The services of `database` on `clock` with `settings`, plus the test
/// doubles: an in-memory secret store (a test never touches the user's
/// keyring) and fake connections (no Test button reaches a network).
pub fn services(
    runtime: tokio::runtime::Handle,
    database: sea_orm::DatabaseConnection,
    clock: Arc<FixedClock>,
    settings: Settings,
    secrets: Arc<dyn autosched_db::secrets::Secrets>,
    connections: Arc<dyn crate::connections::Connections>,
) -> Services {
    let clients = Arc::new(crate::jobs::FakeJobClients::new(
        // A Linear account whose endpoint answers nothing: no test may
        // reach a real service, and a job never runs unless a test
        // releases the timer.
        "http://127.0.0.1:9/graphql",
        Arc::new(crate::jobs::FakeBackup::new(
            std::path::PathBuf::from("/nonexistent/autosched.db"),
            Arc::clone(&clock) as Arc<dyn autosched_core::clock::Clock>,
        )),
    ));
    file_less_services(
        runtime,
        database,
        clock,
        settings,
        secrets,
        connections,
        clients,
    )
}

/// The services of `database` whose background jobs reach `clients`.
///
/// A test that has to see what a job did — the fake machines the work-report
/// actions run on (`crate::machines::FakeMachines`) — builds its clients itself
/// and passes them here.
pub fn services_with_clients(
    runtime: tokio::runtime::Handle,
    database: sea_orm::DatabaseConnection,
    clock: Arc<FixedClock>,
    settings: Settings,
    secrets: Arc<dyn autosched_db::secrets::Secrets>,
    connections: Arc<dyn crate::connections::Connections>,
    clients: Arc<dyn crate::jobs::JobClients>,
) -> Services {
    file_less_services(
        runtime,
        database,
        clock,
        settings,
        secrets,
        connections,
        clients,
    )
}

/// The services of an in-memory database whose jobs reach `clients`.
fn file_less_services(
    runtime: tokio::runtime::Handle,
    database: sea_orm::DatabaseConnection,
    clock: Arc<FixedClock>,
    settings: Settings,
    secrets: Arc<dyn autosched_db::secrets::Secrets>,
    connections: Arc<dyn crate::connections::Connections>,
    clients: Arc<dyn crate::jobs::JobClients>,
) -> Services {
    let process = crate::services::Process::with_jobs(
        None,
        home(),
        data_dir(),
        config_dir(),
        clients,
        Arc::new(crate::jobs::ManualTimer::new()),
    );
    Services::new(
        runtime,
        database,
        clock,
        settings,
        secrets,
        connections,
        process,
    )
}

/// The services of a database that lives in a **file**, with `clients` as the
/// background jobs' port.
///
/// The Backup actions of `docs/spec/12-application.md` §2 need a WAL shipper,
/// and a shipper needs the database's file (spec 07): the in-memory database
/// [`services`] builds has nothing to ship, so its backup can never be
/// configured and the two actions would not exist.
pub fn file_services(
    runtime: tokio::runtime::Handle,
    database: sea_orm::DatabaseConnection,
    database_path: std::path::PathBuf,
    clock: Arc<FixedClock>,
    settings: Settings,
    secrets: Arc<dyn autosched_db::secrets::Secrets>,
    clients: Arc<dyn crate::jobs::JobClients>,
) -> Services {
    let process = crate::services::Process::with_jobs(
        Some(database_path),
        home(),
        data_dir(),
        config_dir(),
        clients,
        Arc::new(crate::jobs::ManualTimer::new()),
    );
    Services::new(
        runtime,
        database,
        clock,
        settings,
        secrets,
        Arc::new(crate::connections::FakeConnections::default()),
        process,
    )
}

/// The home directory a test process reports: `/tmp`, so `~` expansion of the
/// settings never reaches the user's files.
fn home() -> std::path::PathBuf {
    std::env::temp_dir()
}

/// The data directory of a test fixture: one of its own under `/tmp`.
///
/// The ingestion job of a fresh runner reads whatever
/// `<data_dir>/autosched/work-reports/<machine>` holds (spec 05 §5) and the
/// work-report actions write there, so a fixture must own its directory: a
/// shared one lets a report one test wrote — or a leftover of an earlier run
/// — feed the work events of an unrelated fixture, which then fails on data it
/// never created.
fn data_dir() -> std::path::PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let directory = std::env::temp_dir().join(format!(
        "autosched-tests-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // A recycled process id could meet the directory of an earlier run: the
    // fixture starts from an empty one.
    let _ = std::fs::remove_dir_all(&directory);
    directory
}

/// The config directory of a test: the plugin installer must never reach the
/// user's `~/.config/opencode` (spec 05 §3).
fn config_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("autosched-tests/config")
}

/// The services of a database on the demo clock, with the standard test
/// doubles.
pub fn demo_clock_services(
    runtime: tokio::runtime::Handle,
    database: sea_orm::DatabaseConnection,
    settings: Settings,
) -> Services {
    services(
        runtime,
        database,
        Arc::new(FixedClock::new(demo::now())),
        settings,
        Arc::new(MemorySecrets::new()),
        Arc::new(FakeConnections::default()),
    )
}

/// Apply `settings` to a running shell, the way the Settings window's Save
/// does: the store holds them and the pages are told to reload
/// (`docs/spec/12-application.md` §2, "applied live").
pub fn apply_settings(cx: &mut TestAppContext, app_view: &Entity<AppView>, settings: Settings) {
    app_view.read_with(cx, |view, _| {
        view.services().settings_store().replace(settings);
        view.services().notify(DataChanged::Settings);
    });
}

/// Show `page` the way a user does: click its row in the sidebar (spec 12 §1).
///
/// The row dispatches the page's action and GPUI answers it in the next effect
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
