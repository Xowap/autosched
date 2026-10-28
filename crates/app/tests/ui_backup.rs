//! The Backup actions of `docs/spec/12-application.md` §2 driven through the
//! real Settings window: **Back up now** runs the shipper through the job
//! runner (so the run is in Activity and on the status panel too), and
//! **Restore…** asks the runner which generations the bucket holds and offers
//! them one by one.
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_backup
//! ```
//!
//! Nothing here reaches a network or the user's keyring: the shipper is the
//! fake of `autosched_app::jobs` (which keeps a status channel, a manual cycle
//! and a list of generations), the secret store is in-memory, and the database
//! is a throwaway file (a backup of an in-memory database has nothing to ship).

#![cfg(feature = "test-support")]

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use autosched_app::jobs::backup::Generation;
use autosched_app::jobs::{Backup, FakeBackup, FakeJobClients, JobClients, JobId, JobState};
use autosched_app::runtime;
use autosched_app::services::Services;
use autosched_app::settings::window::{
    BACKUP_NOW_ID, RESTORE_ID, Status, StatusKey, restore_generation_id,
};
use autosched_app::settings::{SettingsSection, SettingsWindow};
use autosched_app::testing::{file_services, wait_for_ui};
use autosched_core::clock::{Clock, FixedClock};
use autosched_db::secrets::{MemorySecrets, Secrets as _};
use autosched_db::settings::secret;
use autosched_db::{Settings, repo};
use chrono::{DateTime, TimeZone as _, Utc};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, Entity, TestAppContext};
use sea_orm::DatabaseConnection;

/// How long a test waits for the runner to record a run.
const TIMEOUT: Duration = Duration::from_secs(15);

/// The three generations the fake bucket holds, newest first: two runs of the
/// same second, told apart by their random suffix — which is why a row names
/// the facts beside the id (spec 07 §Restore) — and one whose snapshot the
/// listing does not hold, so a row never invents a size for it.
fn generations() -> [Generation; 3] {
    [
        Generation::new("20261027T090000-bbbbbbbb", fixed_now(), Some(1_048_576)),
        Generation::new(
            "20261027T080000-aaaaaaaa",
            fixed_now() - chrono::TimeDelta::hours(1),
            Some(512),
        ),
        Generation::new("20261027T070000-cccccccc", fixed_now(), None),
    ]
}

/// The ids of [`generations`], newest first.
fn generation_ids() -> [&'static str; 3] {
    [
        "20261027T090000-bbbbbbbb",
        "20261027T080000-aaaaaaaa",
        "20261027T070000-cccccccc",
    ]
}

/// A file-backed database whose backup is configured and whose shipper is the
/// fake one.
struct Fixture {
    services: Services,
    database: DatabaseConnection,
    backup: Arc<FakeBackup>,
    /// The directory the database file lives in, kept for the test's lifetime.
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let runtime = runtime::start().expect("a tokio runtime");
        let directory = tempfile::Builder::new()
            .prefix("autosched-ui-backup-")
            .tempdir()
            .expect("a temporary directory");
        let path = directory.path().join("autosched.db");
        let database = runtime
            .block_on(autosched_db::connect(&path))
            .expect("the database opens");
        let clock: Arc<FixedClock> = Arc::new(FixedClock::new(fixed_now()));
        let backup = Arc::new(
            FakeBackup::new(&path, Arc::clone(&clock) as Arc<dyn Clock>)
                .with_generations(&generations()),
        );

        let mut settings = Settings::default();
        settings.work_reports.machine_name = "testmachine".to_owned();
        settings.backup.enabled = true;
        settings.backup.bucket = "autosched-test".to_owned();
        settings.backup.endpoint = "http://localhost:8333".to_owned();
        settings.backup.prefix = "autosched".to_owned();

        let secrets = Arc::new(MemorySecrets::new());
        futures::executor::block_on(async {
            secrets
                .set(secret::BACKUP_ACCESS_KEY, "access")
                .await
                .expect("the in-memory store accepts a value");
            secrets
                .set(secret::BACKUP_SECRET_KEY, "secret")
                .await
                .expect("the in-memory store accepts a value");
        });

        let clients: Arc<dyn JobClients> = Arc::new(FakeJobClients::new(
            // Nothing answers there: no test reaches a real service.
            "http://127.0.0.1:9/graphql",
            Arc::clone(&backup) as Arc<dyn Backup>,
        ));

        let services = file_services(
            runtime,
            database.clone(),
            path,
            clock,
            settings,
            secrets as Arc<dyn autosched_db::secrets::Secrets>,
            clients,
        );
        Self {
            services,
            database,
            backup,
            _directory: directory,
        }
    }
}

/// A fixed instant, so nothing in these tests depends on the clock.
fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
        .single()
        .expect("a valid instant")
}

/// Run one database task on the app's runtime and wait for its result.
fn run<T: Send + 'static>(
    services: &Services,
    work: impl Future<Output = T> + Send + 'static,
) -> T {
    futures::executor::block_on(services.spawn(work)).expect("the task runs to the end")
}

/// Run the test executor until `check` holds, in real time.
fn wait_until(cx: &mut TestAppContext, mut check: impl FnMut(&mut TestAppContext) -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if check(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the expected state never arrived"
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Open the Settings window on the Backup section, in a test window.
///
/// The window is the production one (960×680): the section's actions belong
/// above its fields, so a test — like the user — reaches them without a taller
/// window and without scrolling.
fn open_backup_settings(
    cx: &mut TestAppContext,
    services: &Services,
) -> (AnyWindowHandle, Entity<SettingsWindow>) {
    cx.executor().allow_parking();
    cx.update(gpui_kit::init);
    let (handle, view) = cx
        .update(|cx| {
            gpui_kit::open_window(autosched_app::settings::options(), cx, |window, cx| {
                cx.new(|cx| {
                    SettingsWindow::new(services.clone(), SettingsSection::Backup, window, cx)
                })
            })
        })
        .expect("open the Settings window");
    wait_for_ui(cx, handle, "the settings load", |window, cx| {
        window.render_frame(cx);
        view.read(cx).is_loaded()
    });
    (handle, view)
}

/// Click `id` in a window.
fn click(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    cx.update_window(handle, |_, window, cx| window.click(id, cx))
        .expect("window update");
}

/// The runs the database holds, newest first.
fn runs(fixture: &Fixture) -> Vec<autosched_db::row::JobRunRow> {
    let database = fixture.database.clone();
    run(&fixture.services, async move {
        repo::jobs::list(&database, &repo::jobs::RunFilter::new()).await
    })
    .expect("the runs load")
}

#[gpui_kit::test]
fn back_up_now_runs_the_shipper_and_records_the_run(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let (handle, view) = open_backup_settings(cx, &fixture.services);

    // With the backup on, the section offers the two actions of spec 12 §2 —
    // above its fields, so the production window shows them (they are what the
    // section is opened for).
    wait_for_ui(cx, handle, "the two actions", |window, cx| {
        window.render_frame(cx);
        window.try_find(BACKUP_NOW_ID).is_some() && window.try_find(RESTORE_ID).is_some()
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.find(BACKUP_NOW_ID).visible(),
            "Back up now is below the fold of the production Settings window"
        );
        assert!(
            window.find(RESTORE_ID).visible(),
            "Restore… is below the fold of the production Settings window"
        );
    })
    .expect("window update");
    assert!(
        fixture.backup.is_started(),
        "the configured backup is shipping"
    );

    click(cx, handle, BACKUP_NOW_ID);

    // The action goes through the runner, so it is a `job_run` row that
    // Activity lists — not a silent side effect of the button.
    wait_until(cx, |_| {
        runs(&fixture)
            .iter()
            .any(|run| run.job == JobId::Backup.key())
    });
    let recorded = runs(&fixture);
    let manual = recorded
        .iter()
        .find(|run| run.job == JobId::Backup.key())
        .expect("the backup run is recorded");
    assert_eq!(manual.trigger, "manual", "the user asked for it");
    assert_eq!(manual.status, repo::jobs::OK, "{manual:?}");
    assert!(
        manual
            .summary()
            .as_deref()
            .unwrap_or_default()
            .contains("shipped"),
        "the run says what it shipped: {:?}",
        manual.summary()
    );

    // The section reports the outcome, and the status panel keeps showing the
    // shipper's own cycle (spec 12 §1, §2).
    let key = StatusKey::Section(SettingsSection::Backup);
    wait_until(cx, |cx| {
        matches!(
            view.read_with(cx, |view, _| view.status(key).cloned()),
            Some(Status::Done(message)) if message.contains("shipped")
        )
    });
    let backup_row = fixture
        .services
        .jobs()
        .status()
        .borrow()
        .get(JobId::Backup)
        .map(|row| row.state().clone());
    assert!(
        matches!(
            backup_row,
            Some(JobState::Idle {
                last_ok_at: Some(_)
            })
        ),
        "the panel shows the shipper's last cycle: {backup_row:?}"
    );
}

#[gpui_kit::test]
fn restore_offers_the_generations_the_bucket_holds(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let (handle, view) = open_backup_settings(cx, &fixture.services);
    wait_for_ui(cx, handle, "the Restore… button", |window, cx| {
        window.render_frame(cx);
        window.try_find(RESTORE_ID).is_some()
    });

    click(cx, handle, RESTORE_ID);

    // One row per generation, each naming the verb and the object it restores.
    wait_for_ui(cx, handle, "the generations", |window, cx| {
        window.render_frame(cx);
        generation_ids()
            .iter()
            .all(|generation| window.try_find(restore_generation_id(generation)).is_some())
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog").is_some(), "the dialog is open");
        // Each row names the generation, when its newest object was written
        // and how big its snapshot is: the id alone carries a random suffix, so
        // it is nothing to choose on.
        assert_eq!(
            window
                .find(restore_generation_id("20261027T090000-bbbbbbbb"))
                .label()
                .unwrap_or_default(),
            "Restore 20261027T090000-bbbbbbbb · 27 Oct 10:00 · 1.0 MB"
        );
        assert_eq!(
            window
                .find(restore_generation_id("20261027T080000-aaaaaaaa"))
                .label()
                .unwrap_or_default(),
            "Restore 20261027T080000-aaaaaaaa · 27 Oct 09:00 · 512 B"
        );
        // A generation the listing holds without its snapshot names the facts
        // there are: the row does not invent a size for it.
        assert_eq!(
            window
                .find(restore_generation_id("20261027T070000-cccccccc"))
                .label()
                .unwrap_or_default(),
            "Restore 20261027T070000-cccccccc · 27 Oct 10:00"
        );
    })
    .expect("window update");

    // The section says what the runner read, so the dialog is not the only
    // place the answer appears.
    let key = StatusKey::Section(SettingsSection::Backup);
    wait_until(cx, |cx| {
        matches!(
            view.read_with(cx, |view, _| view.status(key).cloned()),
            Some(Status::Done(message)) if message.contains("3 generations")
        )
    });
}
