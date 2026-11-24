//! E2E-1: from conversations to the Work log and Everhour
//! (`docs/spec/10-e2e.md` §E2E-1).
//!
//! One scenario crosses the whole work-report path with the real pieces: the
//! **real** `opencode` on two machines (the local one and a remote one served
//! over a real `sshd`), the **real** work-report plugin writing the JSONL of
//! spec 05 §1, the **real** `autosched` binary ingesting it through the work
//! reports of spec 05 §5, the real Work log page, and the real Everhour export
//! posting to two `FakeEverhour` accounts — the only faked things in the whole
//! run are the three SaaS endpoints (Linear GraphQL, inference, Everhour REST),
//! each a local HTTP server the real client code talks to through its normal
//! settings.
//!
//! The scenario runs in two passes over the same database, which is what makes
//! it honest about time: the conversations happen **now**, and
//! `docs/spec/11-everhour-export.md` §3 never exports the current day, so the
//! second pass starts the app inside a later week — exactly where a user would
//! be when they report last week's time.
//!
//! ```text
//! conversations (real opencode + plugin, two machines)
//!   → Sync now → ingestion → Work log page (KFF-310, KFF-300, GAZ-120)
//!   → Export to Everhour… → preview → Export 1 day → both FakeEverhour accounts
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use autosched_app::jobs::JobId;
use autosched_db::repo;
use autosched_db::settings::RemoteMachine;
use autosched_e2e::fake::everhour::FakeEverhour;
use autosched_e2e::fake::linear::FakeLinear;
use autosched_e2e::fake::llm::FakeLlm;
use autosched_e2e::opencode::{OpenCode, UploadOptions};
use autosched_e2e::prereq;
use autosched_e2e::scenario::Scenario;
use autosched_e2e::seaweed::Seaweed;
use autosched_e2e::sshd::Sshd;
use chrono::{DateTime, Datelike as _, Duration as ChronoDuration, NaiveDate, Utc};

/// How long one UI step may take.
const STEP: Duration = Duration::from_secs(30);

/// How long a background job of the app may take (a run of a few seconds, plus
/// the ingestion of two machines).
const JOB: Duration = Duration::from_secs(180);

/// The API key the fake endpoints accept.
const LINEAR_KEY: &str = "linear-test-key";

/// The ticket only the **second** Everhour account holds (`docs/spec/13-multi-account.md`:
/// a ticket is exported only to the accounts whose task it is).
const KFF_300: &str = "KFF-300";

/// The ticket **no** account holds: its time is reported as dropped, never
/// posted (`docs/spec/11-everhour-export.md` §3 step 3).
const GAZ_120: &str = "GAZ-120";

/// This machine's report directory name (spec 05 §1).
const MACHINE: &str = "zbook";

/// The remote machine's name (the other `TempHome` of the scenario).
const REMOTE: &str = "remote1";

/// The backup prefix the work reports live under, in the same bucket the WAL is
/// shipped to (spec 05 §1, §3a).
const PREFIX: &str = "e2e1";

/// How often the plugin uploads a chunk in the scenario (spec 05 §3a): low, so
/// the events are on S3 as soon as a run ends.
const FLUSH_SECONDS: u64 = 1;

#[test]
fn conversations_become_a_work_log_and_everhour_time() -> Result<()> {
    prereq::require(&prereq::display_and_accessibility())?;
    prereq::require(&prereq::conversations())?;
    prereq::built_binary()?;

    // ---------------------------------------------------------------- world
    let linear = FakeLinear::start()?;
    let llm = FakeLlm::start()?;
    let everhour = FakeEverhour::start()?;
    let second = FakeEverhour::start()?;

    let mut scenario = Scenario::new("e2e1")?;
    let sshd = Sshd::start(scenario.dir())?;
    // The **real** S3 gateway the plugin uploads to and the app reads the live
    // events from (spec 05 §3a, §5; spec 10: S3 is never faked).
    let seaweed = Seaweed::start(scenario.dir(), "e2e1")?;
    let upload = UploadOptions {
        endpoint: seaweed.endpoint().to_owned(),
        region: "us-east-1".to_owned(),
        bucket: seaweed.bucket().to_owned(),
        prefix: PREFIX.to_owned(),
        access_key_id: seaweed.access_key().to_owned(),
        secret_access_key: seaweed.secret_key().to_owned(),
        flush_seconds: FLUSH_SECONDS,
    };
    // The local machine's reports go where the app reads them
    // (`$XDG_DATA_HOME/autosched/work-reports/<machine>`); the remote machine's
    // are any directory the ssh login can read.
    let machine_root = scenario
        .home_data_dir()
        .join("autosched")
        .join("work-reports");
    let local_reports = machine_root.join(MACHINE);
    let remote_reports = scenario
        .dir()
        .join("remote-reports")
        .join("autosched")
        .join("work-reports")
        .join(REMOTE);

    let local = OpenCode::with_upload(
        scenario.dir(),
        "local",
        MACHINE,
        &local_reports,
        &llm.base_url(),
        &upload,
    )?;
    let remote = OpenCode::with_upload(
        scenario.dir(),
        "remote",
        REMOTE,
        &remote_reports,
        &llm.base_url(),
        &upload,
    )?;

    // ------------------------------------------------------- step 1 (settings)
    // The three connections of E2E-1 step 1, with the values the Settings
    // window would write: the Linear account added on an empty database, the
    // Everhour account whose keyring holds the key the fake checks, and the
    // remote machine of the work reports.
    let linear_account =
        scenario.create_linear_account("Demo workspace", &linear.base_url(), LINEAR_KEY)?;
    let everhour_account = scenario.use_fake_everhour(&everhour)?;
    scenario.use_work_reports(
        MACHINE,
        Some(RemoteMachine {
            name: REMOTE.to_owned(),
            ssh: sshd.destination(),
            path: remote_reports.display().to_string(),
            ssh_args: sshd.ssh_args(),
        }),
    )?;
    // Settings › Backups points at the gateway, and Settings › Work reports
    // holds the upload key the plugin writes to each machine (spec 05 §3a).
    scenario.use_backup(
        scenario.db_path(),
        &seaweed.backup_settings(PREFIX),
        seaweed.access_key(),
        seaweed.secret_key(),
    )?;
    scenario.use_work_report_upload(seaweed.access_key(), seaweed.secret_key())?;

    // The Everhour side of step 6: `KFF-310` is a Linear task of the first
    // account (`li:<issue id>`, spec 11 §2) and `KFF-300` is one of the second,
    // which the first does not hold; `GAZ-120` is in neither.
    let kff_task =
        everhour.add_linear_task("KFF-310", "KFF-310 · l'export CSV sort un fichier vide");
    let second_task = second.add_linear_task(KFF_300, "KFF-300 · Kerfufoo : moteur de recherche");

    // ------------------------------------------------- step 3 (conversations)
    // Each run: the model asks for `git switch -c <branch>`, the real opencode
    // runs it in the fixture's repository, and the plugin turns the prompt and
    // the tool call into work-report markers.
    llm.push_shell_call("git switch -c feature/kff-310-csv-export");
    local.run("Implement KFF-310, the CSV export regression")?;
    llm.push_shell_call("git switch -c feature/kff-300-search");
    remote.run("Fix KFF-300, the internal search engine")?;
    llm.push_shell_call("git switch -c feature/gaz-120-sepa");
    local.run("Implement GAZ-120, the SEPA payment gateway")?;

    // The two machines really uploaded their own reports to the bucket
    // (spec 05 §3a): the live objects are what the app will read.
    let local_events = wait_machine_events(&seaweed, PREFIX, MACHINE, JOB)?;
    let remote_events = wait_machine_events(&seaweed, PREFIX, REMOTE, JOB)?;
    assert!(
        local_events
            .iter()
            .any(|event| event["ticket"] == "KFF-310"),
        "the local run uploaded no KFF-310 marker"
    );
    assert!(
        local_events.iter().any(|event| event["ticket"] == GAZ_120),
        "the local run uploaded no {GAZ_120} marker"
    );
    assert!(
        remote_events.iter().any(|event| event["ticket"] == KFF_300),
        "the remote run uploaded no KFF-300 marker"
    );
    assert!(
        remote_events.iter().all(|event| event["machine"] == REMOTE),
        "the remote plugin wrote another machine's name"
    );

    // The day the conversations belong to (`04:00` boundary, spec 11 §1): the
    // export range and the app clock are built from it. Both machines must
    // have run on the same day for the export to have one day to post.
    let first = first_timestamp(&local_events)?;
    let boundary = day_boundary(&scenario)?;
    let tz = timezone(&scenario)?;
    let work_day = autosched_core::day::day_of(first, boundary, tz);
    let remote_day = autosched_core::day::day_of(first_timestamp(&remote_events)?, boundary, tz);
    if work_day != remote_day {
        bail!("the two machines ran on different work days ({work_day} and {remote_day})");
    }

    // One day of the week the work belongs to is already filled in Everhour —
    // never the work day itself, which has to stay exportable (spec 11 §3).
    let filled_day = other_day_of_week(work_day);
    everhour.fill(filled_day, kff_task.clone(), 5400);

    // ------------------------------------------------------- step 2 and 4
    // The app starts on the day of the work: the startup sync runs against
    // `FakeLinear`, **Sync now** ingests both machines' reports, and the Work
    // log shows the day.
    scenario.set_now(&(first + ChronoDuration::minutes(5)).to_rfc3339());
    let mut app = scenario.launch(&[])?;
    let ui = scenario.ui();

    let frame = ui.wait_for("frame", autosched_app::window::TITLE, STEP)?;
    assert!(frame.is_showing(), "the window is not shown: {frame:?}");
    ui.wait_for_name("push button", "the Linear status row", STEP, |name| {
        name.starts_with("Linear · Demo workspace:") && !name.contains("not configured")
    })?;
    scenario.screenshot(&app, 1, "shell", app.window())?;

    // Step 1 in the UI: the Settings window is a second window of the same
    // application, and its **Test connection** buttons run the real clients
    // against the three endpoints this scenario configured (Linear GraphQL,
    // the remote machine over ssh, Everhour REST). What they detected is
    // written to the account rows, which is how the scenario checks that the
    // buttons really called them.
    ui.click("push button", "Settings…")?;
    ui.wait_for("frame", autosched_app::settings::window::TITLE, STEP)?;
    let settings_window = app.window_titled(autosched_app::settings::window::TITLE, STEP)?;
    let section = ui.find("tree item", "Linear")?;
    assert!(
        section.is_selected(),
        "Settings did not open on the Linear section: {section:?}"
    );
    ui.click("push button", "Test connection")?;
    // What the button wrote is on the account row (`docs/spec/12-application.md`
    // §2): the workspace the endpoint answered with.
    scenario.wait_for(
        scenario.db_path(),
        &format!("the workspace of the Linear account {linear_account}"),
        JOB,
        |database| {
            Ok(scenario
                .block_on(repo::accounts::linear_by_id(database, linear_account))?
                .workspace_url_key
                .filter(|key| !key.is_empty())
                .map(|_| ()))
        },
    )?;

    ui.click("tree item", "Work reports")?;
    ui.wait_for("push button", "Test", STEP)?;
    ui.click("push button", "Test")?;

    ui.click("tree item", "Everhour")?;
    ui.wait_for("push button", "Test connection", STEP)?;
    ui.click("push button", "Test connection")?;
    scenario.wait_for(
        scenario.db_path(),
        &format!("the user of the Everhour account {everhour_account}"),
        JOB,
        |database| {
            Ok(scenario
                .block_on(repo::accounts::everhour_by_id(database, everhour_account))?
                .user_id
                .filter(|user| !user.is_empty())
                .map(|_| ()))
        },
    )?;
    scenario.screenshot(&app, 2, "settings", settings_window)?;
    app.close_window(settings_window, STEP)?;

    // Step 2: the sync filled the cache, so triage lists the fixture's
    // sequences.
    ui.click("tree item", "Triage")?;
    ui.wait_for("heading", "Triage", STEP)?;
    ui.wait_for_name("list item", "a triage sequence", STEP, |name| {
        name.contains("FAH-60")
    })?;

    // Step 4: Sync now runs the work-report ingestion (local and remote), and
    // the run is recorded as a success. The button is disabled while a job of
    // the sync set runs, so the click waits for it.
    ui.click_when_ready("push button", "Sync now", STEP)?;
    wait_for_idle(&scenario, &JobId::WorkReports.key(), JOB)?;
    ui.click("tree item", "Work log")?;
    ui.wait_for("heading", "Work log", STEP)?;

    // The day is there, with a row per ticket and one per machine. The work
    // day is named exactly: a run that starts minutes before the 04:00
    // boundary pads its last interval into the next work day, which then has
    // a card of its own.
    let work_day_label = autosched_app::text::day_label(work_day);
    ui.wait_for_name("list item", "the day of the conversations", STEP, |name| {
        name.starts_with(&work_day_label)
    })?;
    ui.wait_for_name("push button", "the KFF-310 ticket row", STEP, |name| {
        name.starts_with("KFF-310 ")
    })?;
    ui.wait_for_name("push button", "the KFF-300 ticket row", STEP, |name| {
        name.starts_with("KFF-300 ")
    })?;
    scenario.screenshot(&app, 3, "worklog", app.window())?;
    // Selecting a ticket shows where its time came from: the sessions of both
    // machines, with the machine and the directory (`docs/spec/14-work-log.md`
    // Ticket detail).
    let remote_row = ui.wait_for_name("push button", "the KFF-300 ticket row", STEP, |name| {
        name.starts_with("KFF-300 ")
    })?;
    ui.click("push button", &remote_row.name)?;
    // The detail pane is only in the screenshot once it is there: the click is
    // asynchronous, so the wait comes first.
    wait_for_session(&ui, REMOTE, STEP)?;
    scenario.screenshot(&app, 4, "worklog-detail", app.window())?;
    let local_row = ui.wait_for_name("push button", "the KFF-310 ticket row", STEP, |name| {
        name.starts_with("KFF-310 ")
    })?;
    ui.click("push button", &local_row.name)?;
    wait_for_session(&ui, MACHINE, STEP)?;

    // The ingestion is in the database, from both machines (spec 05 §5, §6).
    let database = scenario.database()?;
    let intervals = scenario.block_on(repo::worklog::intervals_between(
        &database,
        first - ChronoDuration::days(1),
        first + ChronoDuration::days(1),
    ))?;
    assert!(
        intervals
            .iter()
            .any(|interval| interval.ticket == "KFF-310")
            && intervals
                .iter()
                .any(|interval| interval.ticket == "KFF-300"),
        "the intervals of both tickets are not in the database: {intervals:?}"
    );
    assert!(
        intervals.iter().any(|interval| interval.machine == REMOTE),
        "no interval came from the remote machine: {intervals:?}"
    );
    app.close_window(app.window(), STEP)?;
    let status = app.wait_exit(STEP)?;
    assert!(status.success(), "the application exited with {status}");

    // ------------------------------------------------------- step 6 (export)
    // The export of last week's time: the app starts inside the week after the
    // work, which is where the "Last week" range of the preview lands (spec 11
    // §3b) and where the day of the work is no longer the current one.
    //
    // The second Everhour account (spec 13) is created here, just before the
    // pass it takes part in: it holds `KFF-300`, which the first one does not.
    scenario.use_everhour("Second Everhour", &second.base_url(), &second.api_key())?;
    scenario.set_now(&after_week(work_day)?.to_rfc3339());
    let mut app = scenario.launch(&[])?;
    let ui = scenario.ui();
    ui.wait_for("frame", autosched_app::window::TITLE, STEP)?;
    wait_for_job_row(&ui, "Everhour")?;
    ui.click("push button", "Export to Everhour…")?;
    let preview = ui.wait_for("frame", autosched_app::export::TITLE, STEP)?;
    assert!(
        preview.is_showing(),
        "the preview is not shown: {preview:?}"
    );

    // The day of the work: "Will export", with the minutes of the tickets each
    // account holds, and the ticket no account holds reported as dropped.
    let day_label = autosched_app::text::day_label(work_day);
    let day_row = ui.wait_for_name("list item", "the day to export", STEP, |name| {
        name.starts_with(&day_label) && name.contains("Will export")
    })?;
    assert!(
        day_row.name.contains("KFF-310"),
        "the day does not list KFF-310: {day_row:?}"
    );
    assert!(
        day_row.name.contains(KFF_300),
        "the day does not list {KFF_300}: {day_row:?}"
    );
    assert!(
        day_row
            .name
            .contains(&format!("not in Everhour: {GAZ_120}")),
        "the ticket no account holds is not reported: {day_row:?}"
    );
    // The day the scenario pre-filled is skipped.
    let filled_label = autosched_app::text::day_label(filled_day);
    let filled_row = ui.wait_for_name("list item", "the pre-filled day", STEP, |name| {
        name.starts_with(&filled_label) && name.contains("Already in Everhour")
    })?;
    assert!(
        !filled_row.name.contains("Will export"),
        "the pre-filled day would be exported: {filled_row:?}"
    );
    let preview_window = app.window_titled(autosched_app::export::TITLE, STEP)?;
    scenario.screenshot(&app, 5, "export-preview", preview_window)?;

    // Apply: one day, through the job runner, recorded in Activity.
    let apply = ui.wait_for_name("push button", "the apply button", STEP, |name| {
        name.starts_with("Export ") && name.ends_with(" to Everhour")
    })?;
    assert!(
        apply.name.starts_with("Export 1 day"),
        "the plan exports more than the one empty day: {}",
        apply.name
    );
    ui.click("push button", &apply.name)?;
    wait_for_idle(&scenario, &JobId::EverhourExport.key(), JOB)?;

    // Each account received exactly what it holds, on the day of the work,
    // with the comment of spec 11 §2 — and nothing else (spec 13).
    let posts = everhour.posts();
    assert_eq!(posts.len(), 1, "the first account received {posts:#?}");
    assert_eq!(posts[0]["task"], kff_task);
    assert_eq!(posts[0]["date"], work_day.to_string());
    assert_eq!(posts[0]["comment"], "autosched: KFF-310");
    let minutes = posts[0]["time"].as_u64().expect("a number of seconds");
    assert!(
        (60..=3600).contains(&minutes) && minutes % 60 == 0,
        "posted {minutes} seconds, which is not whole minutes of a short run"
    );
    let second_posts = second.posts();
    assert_eq!(
        second_posts.len(),
        1,
        "the second account received {second_posts:#?}"
    );
    assert_eq!(second_posts[0]["task"], second_task);
    assert_eq!(second_posts[0]["date"], work_day.to_string());
    assert_eq!(second_posts[0]["comment"], "autosched: KFF-300");
    assert!(
        everhour
            .times()
            .iter()
            .all(|record| record.task == kff_task),
        "the first account holds something else: {:?}",
        everhour.times()
    );
    assert!(
        second
            .times()
            .iter()
            .all(|record| record.task == second_task),
        "the second account holds something else: {:?}",
        second.times()
    );

    // Reopening the preview shows nothing to do: the day is no longer empty
    // (spec 11 §3 step 4, §3b). A fresh window also re-reads the account, so
    // this is not just a view of the finished run.
    // `close_window` only returns once the X window is really gone, so the
    // window found below is a new one — the old one's accessibility node can
    // outlive it for a moment, and closing *that* id would leave the new
    // window behind.
    app.close_window(preview_window, STEP)?;
    ui.click("push button", "Export to Everhour…")?;
    ui.wait_for("frame", autosched_app::export::TITLE, STEP)?;
    let preview_window = app.window_titled(autosched_app::export::TITLE, STEP)?;
    let exported_row = ui.wait_for_name("list item", "the day of the work", STEP, |name| {
        name.starts_with(&day_label) && name.contains("Already in Everhour")
    })?;
    assert!(
        !exported_row.name.contains("Will export") && !exported_row.name.contains("KFF-310"),
        "the reopened preview still offers the day of the work: {exported_row:?}"
    );
    assert!(
        !has_any(&ui, "Will export")?,
        "the reopened preview still offers days to export: {:?}",
        ui.nodes()?
            .into_iter()
            .filter(|node| node.name.contains("Will export"))
            .collect::<Vec<_>>()
    );
    scenario.screenshot(&app, 6, "export-after", preview_window)?;
    app.close_window(preview_window, STEP)?;
    app.close_window(app.window(), STEP)?;
    let status = app.wait_exit(STEP)?;
    assert!(status.success(), "the application exited with {status}");

    // The application logged no error anywhere in the scenario.
    let errors = app.log_lines("ERROR")?;
    assert!(
        errors.is_empty(),
        "the application logged errors: {errors:?}"
    );
    Ok(())
}

/// The day the scenario pre-fills in Everhour: the Monday of the week the work
/// falls in, or the following day when the work *is* the Monday.
///
/// It is inside the export range of the preview — "last week" of the pass that
/// exports — and it carries no work, so the only thing it can be is a day the
/// account already holds (spec 11 §3 step 2).
fn other_day_of_week(day: NaiveDate) -> NaiveDate {
    let monday = day - ChronoDuration::days(i64::from(day.weekday().num_days_from_monday()));
    if monday == day {
        monday + ChronoDuration::days(1)
    } else {
        monday
    }
}

/// An instant in the week **after** the one `day` falls in, so that `day` is in
/// the "Last week" range of the export preview (spec 11 §3b).
fn after_week(day: NaiveDate) -> Result<DateTime<Utc>> {
    let monday = day - ChronoDuration::days(i64::from(day.weekday().num_days_from_monday()));
    let target = monday + ChronoDuration::days(9);
    Ok(target
        .and_hms_opt(12, 0, 0)
        .context("noon of the target day")?
        .and_utc())
}

/// The `ts` of the first captured event.
fn first_timestamp(events: &[serde_json::Value]) -> Result<DateTime<Utc>> {
    let text = events
        .iter()
        .filter_map(|event| event["ts"].as_str())
        .min()
        .context("the plugin wrote no event with a timestamp")?;
    Ok(DateTime::parse_from_rfc3339(text)?.with_timezone(&Utc))
}

/// Every event a machine uploaded under the backup prefix, read from the
/// bucket (spec 05 §1, §3a).
fn machine_events(
    seaweed: &Seaweed,
    prefix: &str,
    machine: &str,
) -> Result<Vec<serde_json::Value>> {
    use futures::TryStreamExt as _;
    use object_store::path::Path as ObjectPath;
    use object_store::{ObjectStore as _, ObjectStoreExt as _};

    let store = object_store::aws::AmazonS3Builder::new()
        .with_endpoint(seaweed.endpoint())
        .with_region("us-east-1")
        .with_bucket_name(seaweed.bucket())
        .with_virtual_hosted_style_request(false)
        .with_allow_http(true)
        .with_access_key_id(seaweed.access_key())
        .with_secret_access_key(seaweed.secret_key())
        .build()
        .context("building the S3 client of the scenario bucket")?;

    let runtime = tokio::runtime::Runtime::new().context("a tokio runtime for the bucket read")?;
    runtime.block_on(async {
        let live = ObjectPath::from(format!("{prefix}/work-reports/{machine}/live"));
        let objects: Vec<object_store::ObjectMeta> = store.list(Some(&live)).try_collect().await?;
        let mut events = Vec::new();
        for object in objects {
            let bytes = store.get(&object.location).await?.bytes().await?;
            let text = String::from_utf8_lossy(&bytes);
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                events.push(serde_json::from_str(line)?);
            }
        }
        Ok::<_, anyhow::Error>(events)
    })
}

/// Wait until a machine has uploaded at least one live event (spec 05 §3a: a
/// chunk is uploaded when it is sealed, and the cleanup seals the last one
/// when OpenCode stops). The run has ended by the time this is called, so the
/// wait only covers the final `PUT`.
fn wait_machine_events(
    seaweed: &Seaweed,
    prefix: &str,
    machine: &str,
    timeout: Duration,
) -> Result<Vec<serde_json::Value>> {
    let deadline = Instant::now() + timeout;
    loop {
        let events = machine_events(seaweed, prefix, machine)?;
        if !events.is_empty() {
            return Ok(events);
        }
        if Instant::now() >= deadline {
            bail!("{machine} uploaded no live event to the bucket within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The scenario's time zone and day boundary, as the app reads them.
fn timezone(scenario: &Scenario) -> Result<chrono_tz::Tz> {
    let database = scenario.database()?;
    let settings = scenario.block_on(repo::settings::load_settings(&database))?;
    settings.timezone().context("the settings' time zone")
}

fn day_boundary(scenario: &Scenario) -> Result<autosched_core::day::DayBoundary> {
    let database = scenario.database()?;
    let settings = scenario.block_on(repo::settings::load_settings(&database))?;
    settings
        .day_boundary()
        .context("the settings' day boundary")
}

/// Wait until the latest run of `job` is a success and none of its runs is
/// still in flight (`docs/spec/12` §4).
///
/// A run that is still running republishes `DataChanged::Work` when it
/// finishes, and the pages reload on that; a scenario that wants the window to
/// settle waits for the runs, not just for one of them.
///
/// The run itself comes from the harness (`Scenario::wait_for_run`).
fn wait_for_idle(scenario: &Scenario, job: &str, timeout: Duration) -> Result<()> {
    scenario.wait_for_run(scenario.db_path(), job, None, timeout)?;
    let database = scenario.database()?;
    let deadline = Instant::now() + timeout;
    loop {
        let running = scenario.block_on(repo::jobs::list(
            &database,
            &repo::jobs::RunFilter::new()
                .job(job)
                .status("running")
                .limit(50),
        ))?;
        if running.is_empty() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("the {job} job still has {} runs in flight", running.len());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Wait until the status panel carries the row of a job.
fn wait_for_job_row(ui: &autosched_e2e::ui::UiDriver, label: &str) -> Result<()> {
    ui.wait_for_name("push button", "the status row", STEP, |name| {
        name.starts_with(&format!("{label}:"))
    })?;
    Ok(())
}

/// Whether any node of the tree has a name containing `needle`.
fn has_any(ui: &autosched_e2e::ui::UiDriver, needle: &str) -> Result<bool> {
    Ok(ui.nodes()?.iter().any(|node| node.name.contains(needle)))
}

/// Wait until the ticket detail lists a session of `machine`: the row that
/// names the machine and the session id (`docs/spec/14-work-log.md` Ticket
/// detail).
///
/// The row is a **`list item`**, and that is the point of the lookup: a node
/// the app gives only an `aria_label` is a `GenericContainer`, which
/// `docs/spec/10-e2e.md` records as invisible to this driver and to a screen
/// reader, so finding it here is what proves the Work log's session rows are
/// reachable and named.
fn wait_for_session(
    ui: &autosched_e2e::ui::UiDriver,
    machine: &str,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let found = ui.nodes()?.into_iter().any(|node| {
            node.role == "list item" && node.name.contains(machine) && node.name.contains("ses_")
        });
        if found {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("the ticket detail lists no session of {machine} after {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
