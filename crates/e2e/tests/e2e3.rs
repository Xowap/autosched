//! E2E-3: disaster recovery — the backup, the crash and the restore
//! (`docs/spec/10-e2e.md` §E2E-3).
//!
//! One scenario crosses replication (`docs/spec/07-replication.md`), the
//! Settings window's Backup section and Activity (`docs/spec/12-application.md`
//! §2, §3) with the real pieces: the **real** `autosched` binary shipping its
//! WAL to a **real** S3 API (the SeaweedFS gateway of the harness, standing in
//! for DO Spaces) and restoring from it, a real SQLite file, and the real
//! window driven through the accessibility tree.
//!
//! ```text
//! app on the demo database, Backup configured to the gateway
//!   → a bucket and a placement written while it runs → Back up now
//!   → kill -9 (the database is lost with it)
//!   → app on a new empty database → Settings › Backup › Restore…
//!   → the app reopens on the restored database: the changes are back
//! ```
//!
//! **Step 3 and "the latest generation".** The new database is a process start
//! of its own, and `docs/spec/07-replication.md` §Shipping makes *every*
//! process start begin a new generation: the fresh (empty) database therefore
//! has a generation in the same bucket, and the restore has to name the one the
//! lost database shipped — the newest generation *that holds the changes*. The
//! scenario clicks exactly that row of the dialog.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use autosched_app::jobs::JobId;
use autosched_db::repo;
use autosched_e2e::app::App;
use autosched_e2e::prereq;
use autosched_e2e::scenario::Scenario;
use autosched_e2e::seaweed::Seaweed;
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};

/// How long one UI step may take.
const STEP: Duration = Duration::from_secs(30);

/// How long a background job of the app may take (a shipping cycle uploads a
/// snapshot to the gateway).
const JOB: Duration = Duration::from_secs(180);

/// The prefix the scenario's backup lives under, in the gateway's bucket.
const PREFIX: &str = "autosched-e2e";

/// The bucket the scenario creates while the app runs, and the ticket it places
/// in it: the two changes of step 1 that have to survive the crash.
const BUCKET: &str = "Disaster recovery";
const TICKET: &str = "REMY-6";

#[test]
fn a_crash_is_recovered_from_the_backup() -> Result<()> {
    prereq::require(&prereq::display_and_accessibility())?;
    prereq::require(&prereq::docker())?;
    prereq::built_binary()?;

    // ---------------------------------------------------------------- world
    // S3 is real (`docs/spec/10-e2e.md`): a SeaweedFS gateway whose bucket is
    // created through the S3 API, with the credentials the app is configured
    // with.
    let gateway = Seaweed::start(&prereq::artifacts_root().join("e2e3-seaweed"), "e2e3")?;
    let backup = gateway.backup_settings(PREFIX);

    let scenario = Scenario::new("e2e3")?;
    // The demo workspace, so the buckets page has real content, and a Backup
    // configured to the gateway — what **Settings › Backup** writes (the two
    // keys go to the test keyring, spec 12 §2).
    scenario.seed_demo()?;
    scenario.use_backup(
        scenario.db_path(),
        &backup,
        gateway.access_key(),
        gateway.secret_key(),
    )?;

    // ------------------------------------------------------ step 1 (backup)
    let mut app = scenario.launch(&[])?;
    let ui = scenario.ui();
    let frame = ui.wait_for("frame", autosched_app::window::TITLE, STEP)?;
    assert!(frame.is_showing(), "the window is not shown: {frame:?}");

    // The status panel shows a recent backup (spec 12 §1). The demo dataset
    // records a backup run of its own (`docs/spec/09-testing.md`), so this is a
    // *display* check: that the shipper really ships is what **Back up now** and
    // the restore that follows prove.
    let row = ui.wait_for("push button", "Backup: just now", STEP)?;
    assert!(
        !row.name.contains("not configured"),
        "the backup is not configured: {row:?}"
    );
    scenario.screenshot(&app, 1, "shell", app.window())?;

    // The changes of step 1. They are written *while the app runs* — through
    // the repositories, the way the buckets page writes them — so they are not
    // in the generation's snapshot: they only reach the bucket as WAL frames
    // (spec 07 §Shipping step 2), which is what makes the restore prove
    // something. The connection is closed before the crash: what is left of
    // this database is whatever the bucket holds.
    let now = autosched_app::demo::now();
    let ticket = autosched_app::demo::issue_id(TICKET);
    let before = {
        let database = scenario.database()?;
        let bucket = scenario.block_on(repo::buckets::create(&database, None, BUCKET, now))?;
        scenario.block_on(repo::buckets::set_weight(&database, bucket.id, 0, now))?;
        scenario.block_on(repo::placements::append(
            &database,
            &ticket,
            Some(bucket.id),
            now,
        ))?;
        // The demo dataset records runs of its own, backup included
        // (`docs/spec/09-testing.md`): remember the newest one, so the wait
        // below names the run *this click* makes.
        scenario.latest_run(scenario.db_path(), &JobId::Backup.key())?
    };

    // Settings › Backup, and **Back up now** (spec 12 §2): the run ships what
    // is pending — the three writes above — and names the generation it is in,
    // which is the one a restore has to name.
    ui.click("push button", "Settings…")?;
    ui.wait_for("frame", autosched_app::settings::window::TITLE, STEP)?;
    let settings_window = app.window_titled(autosched_app::settings::window::TITLE, STEP)?;
    ui.click("tree item", "Backup")?;
    ui.wait_for("push button", "Back up now", STEP)?;
    // The action is disabled while the shipper of the start-up cycle runs
    // (spec 12 §2), so the click waits for its action to come back.
    ui.click_when_ready("push button", "Back up now", STEP)?;
    let shipped =
        scenario.wait_for_run(scenario.db_path(), &JobId::Backup.key(), Some(before), JOB)?;
    let generation = shipped_generation(&shipped)?;
    scenario.screenshot(&app, 2, "settings-backup", settings_window)?;
    app.close_window(settings_window, STEP)?;

    // The shipper inspects the WAL once a second (spec 07 §Shipping): two ticks
    // put the run's own outcome — written after the cycle that ran it had read
    // the WAL — in the bucket before the crash.
    std::thread::sleep(Duration::from_millis(2500));

    // ----------------------------------------------------------- step 2 (crash)
    // `kill -9`: the application dies mid-flight, without shipping what came
    // after the last cycle, and its database is lost with it (the user's
    // disaster; the bucket is all that is left).
    let pid = app.pid();
    app.kill();
    let status = app.wait_exit(STEP)?;
    assert_eq!(
        status.signal(),
        Some(9),
        "the application of pid {pid} was not killed: {status}"
    );
    remove_database(scenario.db_path())?;

    // --------------------------------------------------------- step 3 (restore)
    // A new, empty database path: what a user who lost their database opens.
    // The configuration of the recovery — the Backup section and the two keys —
    // is step 1 of `docs/spec/07-replication.md` §Restore ("Restore from
    // backup… on first start"); there is nothing else in it.
    let fresh = scenario.dir().join("fresh.db");
    scenario.use_backup(&fresh, &backup, gateway.access_key(), gateway.secret_key())?;

    let mut app = scenario.launch_at(&fresh, &[])?;
    let ui = scenario.ui();
    ui.wait_for("frame", autosched_app::window::TITLE, STEP)?;

    ui.click("push button", "Settings…")?;
    ui.wait_for("frame", autosched_app::settings::window::TITLE, STEP)?;
    let settings_window = app.window_titled(autosched_app::settings::window::TITLE, STEP)?;
    ui.click("tree item", "Backup")?;
    ui.wait_for("push button", "Restore…", STEP)?;
    scenario.screenshot(&app, 3, "settings-fresh", settings_window)?;

    // The fresh database is a process start too (`docs/spec/07-replication.md`
    // §Shipping): the shipper is already uploading a generation of its own,
    // which is the trap of spec 10 §E2E-3 ("the newest one *that holds the
    // changes*"). **Back up now** names it in a run of this database, the way
    // step 1 named the lost one, so the scenario knows which generation is the
    // replaced database's — and can prove that none of its rows came back.
    ui.click_when_ready("push button", "Back up now", STEP)?;
    let fresh_generation =
        shipped_generation(&scenario.wait_for_run(&fresh, &JobId::Backup.key(), None, JOB)?)?;
    assert_ne!(
        fresh_generation, generation,
        "the two databases shipped the same generation"
    );

    // **Restore…** is disabled while the run of **Back up now** is still
    // reported as running in this window (spec 12 §2: the buttons of an action
    // that is running are disabled), so the click waits for its action.
    ui.click_when_ready("push button", "Restore…", STEP)?;

    // The dialog offers the generations the bucket holds; the scenario restores
    // the one the lost database shipped. Each row names the generation, when its
    // newest object was written and how big its snapshot is (spec 07 §Restore),
    // so the lookup is on the generation it restores — the facts beside it are
    // the bucket's and not the scenario's to spell out.
    let row = ui.wait_for_name(
        "push button",
        &format!("the row restoring {generation}"),
        STEP,
        |name| name.starts_with(&format!("Restore {generation} ")),
    )?;
    scenario.screenshot(&app, 4, "restore-dialog", settings_window)?;
    ui.click("push button", &row.name)?;

    // The app restores and *reopens*: it replaces itself on the restored
    // database (`exec`, spec 12 §2), so the window of the app that ran the
    // restore dies with it and the new one opens on the restored data.
    let window = wait_for_restored_window(&app, &ui, JOB)?;
    ui.wait_for("push button", "Backup: just now", STEP)?;
    scenario.screenshot(&app, 5, "reopened", window)?;

    // The restored database is a sound database (spec 07 §Restore step 4, and
    // the acceptance criterion of §E2E-3).
    assert_eq!(
        integrity_check(&scenario, &fresh)?,
        "ok",
        "the restored database is not intact"
    );

    // It holds the changes of step 1: the bucket, its weight, and the placement
    // of the ticket that was in triage.
    let restored = scenario.database_at(&fresh)?;
    let buckets = scenario.block_on(repo::buckets::list(&restored))?;
    let bucket = buckets
        .iter()
        .find(|bucket| bucket.name == BUCKET)
        .with_context(|| format!("the restored database has no {BUCKET:?} bucket: {buckets:?}"))?;
    assert_eq!(bucket.weight, 0, "the bucket's weight did not survive");
    let placements = scenario.block_on(repo::placements::in_bucket(&restored, Some(bucket.id)))?;
    assert!(
        placements
            .iter()
            .any(|placement| placement.issue_id == ticket),
        "the place of {TICKET} did not survive: {placements:?}"
    );

    // And none of the *replaced* database's rows are in there: the run **Back up
    // now** recorded in it names the fresh database's generation, and the
    // restored database's runs never do. A WAL left beside the file would have
    // mixed exactly that row into the restored database
    // (`docs/spec/07-replication.md` §Restore).
    let replaced_runs = scenario.block_on(repo::jobs::list(
        &restored,
        &repo::jobs::RunFilter::new().job(JobId::Backup.key()),
    ))?;
    assert!(
        !replaced_runs.iter().any(|run| run
            .summary()
            .unwrap_or_default()
            .contains(&fresh_generation)),
        "the restored database carries the replaced database's run: {replaced_runs:?}"
    );

    // And in the window: the buckets page (already open — it is what proved the
    // reopen) shows the bucket and the ticket in it, and triage no longer lists
    // the ticket: it is placed now (`DataChanged` is what reloads a page,
    // spec 12 §5, and this window loaded after the restore).
    ui.wait_for("heading", "Work buckets", STEP)?;
    ui.wait_for("tree item", BUCKET, STEP)?;
    ui.wait_for_name("tree item", "the placed ticket", STEP, |name| {
        name.starts_with(TICKET)
    })?;
    scenario.screenshot(&app, 6, "buckets", window)?;
    ui.click("tree item", "Triage")?;
    ui.wait_for("heading", "Triage", STEP)?;
    assert!(
        !ui.has_containing("list item", TICKET)?,
        "the restored placement did not take {TICKET} out of triage: {:?}",
        ui.nodes()?
            .into_iter()
            .filter(|node| node.role == "list item" && node.name.contains(TICKET))
            .collect::<Vec<_>>()
    );

    // Activity (spec 12 §3) knows the restore: the run is in the restored
    // database, where the app that reopened on it reads it.
    let run = scenario.wait_for_run(&fresh, &JobId::Restore.key(), None, STEP)?;
    assert_eq!(run.trigger, "manual");
    assert!(
        run.summary()
            .as_deref()
            .unwrap_or_default()
            .contains(&generation),
        "the restore run does not name the generation: {:?}",
        run.summary()
    );
    // The rows the restored snapshot carried: a run that was in flight when the
    // backup took it is closed, never left claiming to be running
    // (`repo::jobs::abandon_running`).
    let backup_run = scenario
        .block_on(repo::jobs::latest(&restored, &JobId::Backup.key()))?
        .context("the restored database holds no backup run")?;
    assert!(
        !backup_run.is_running(),
        "a run of the restored database still claims to be running: {backup_run:?}"
    );
    ui.click("tree item", "Activity")?;
    ui.wait_for("heading", "Activity", STEP)?;
    // The row carries the state in the page's own words (`ok` is *Succeeded*
    // on screen, spec 12 §3).
    let succeeded = autosched_app::views::activity::status_label(repo::jobs::OK);
    ui.wait_for_name("push button", "the restore run", STEP, |name| {
        name.starts_with(&format!("Restore {succeeded} restored generation"))
    })?;
    scenario.screenshot(&app, 7, "activity", window)?;

    app.close_window(window, STEP)?;
    let status = app.wait_exit(STEP)?;
    assert!(status.success(), "the application exited with {status}");

    // Nothing of the recovery went wrong: the app that staged the restore and
    // reopened on it logged no error (`docs/spec/12-application.md` §4 — the
    // first app's log is truncated by the `SIGKILL`, this one exited cleanly).
    let errors = app.log_lines("ERROR")?;
    assert!(
        errors.is_empty(),
        "the application logged errors: {errors:?}"
    );
    Ok(())
}

/// The generation a **Back up now** run shipped, from the line Activity shows
/// for it (`docs/spec/12-application.md` §3: "shipped generation `<id>`").
fn shipped_generation(run: &autosched_db::row::JobRunRow) -> Result<String> {
    let summary = run
        .summary()
        .with_context(|| format!("the backup run reported no summary: {run:?}"))?;
    summary
        .strip_prefix("shipped generation ")
        .map(str::to_owned)
        .with_context(|| format!("the backup run reported {summary:?}"))
}

/// Wait until the app that answers is the one that reopened on the restored
/// database, and return its window.
///
/// A restore replaces the process (`exec`, spec 12 §2): the window of the app
/// that ran it goes away, and the new one opens on the restored database. The
/// scenario does not guess which window is which — it asks the app for the one
/// thing only the restored database has, the bucket the lost database held.
/// The same click is what a window that is going away drops, so the loop also
/// carries the page click the steps below rely on.
fn wait_for_restored_window(
    app: &App,
    ui: &autosched_e2e::ui::UiDriver,
    timeout: Duration,
) -> Result<u32> {
    let deadline = Instant::now() + timeout;
    loop {
        if ui.click("tree item", "Work buckets").is_ok()
            && ui.has("tree item", BUCKET).unwrap_or(false)
        {
            return app.window_titled(autosched_app::window::TITLE, STEP);
        }
        if Instant::now() >= deadline {
            bail!(
                "the app did not reopen on the restored database within {timeout:?}: the \
                 work buckets are {:?}",
                ui.nodes()?
                    .into_iter()
                    .filter(|node| node.role == "tree item")
                    .map(|node| node.name)
                    .collect::<Vec<_>>()
            );
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// The database of the crashed application, gone the way a lost disk is:
/// `docs/spec/10-e2e.md` §E2E-3 step 2 leaves the bucket and nothing else.
fn remove_database(path: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let file = PathBuf::from(format!("{}{suffix}", path.display()));
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing {}", file.display()));
            }
        }
    }
    Ok(())
}

/// `PRAGMA integrity_check` on the database at `path` (spec 07 §Restore
/// step 4): a restored database that is not intact is not a recovery.
fn integrity_check(scenario: &Scenario, path: &Path) -> Result<String> {
    let database = scenario.database_at(path)?;
    let statement = Statement::from_string(DbBackend::Sqlite, "PRAGMA integrity_check".to_owned());
    let row = scenario
        .block_on(database.query_one_raw(statement))?
        .context("integrity_check returned no rows")?;
    row.try_get("", "integrity_check")
        .context("reading the integrity_check answer")
}
