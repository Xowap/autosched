//! The `JobRunner` on fakes (`docs/spec/09-testing.md`, spec 12 §5).
//!
//! The runner is exercised end to end, but never against a network: the Linear
//! accounts point at a local `wiremock` server that answers like Linear
//! (spec 02 §Testability), the estimation pipeline runs offline
//! (`FakeExtractor`/`FakeEmbedder`), and the backup is either the fake shipper
//! or the real one over an `object_store::memory::InMemory` bucket (spec 09
//! §Replication).
//!
//! Nothing runs behind the test's back: the runner waits on a
//! [`ManualTimer`](crate::jobs::ManualTimer), which the test releases, so a
//! five-minute period is exercised in milliseconds and deterministically.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use autosched_core::clock::{Clock, FixedClock};
use autosched_db::repo;
use autosched_db::row::JobRunRow;
use autosched_db::secrets::{MemorySecrets, Secrets as _};
use autosched_db::settings::{Settings, secret};
use chrono::{DateTime, TimeDelta, TimeZone as _, Utc};
use futures::TryStreamExt as _;
use object_store::ObjectStore as _;
use object_store::ObjectStoreExt as _;
use sea_orm::{ConnectionTrait as _, DatabaseConnection};
use tokio::sync::{broadcast, watch};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::jobs::backup::{FakeBackup, Generation};
use crate::jobs::clients::{BackupSpecRef, Estimation, FakeJobClients, JobClients};
use crate::jobs::id::JobId;
use crate::jobs::runner::{JobDeps, JobRunner, ReopenRequest, start};
use crate::jobs::status::{JobEvent, JobState, Outcome, StatusSnapshot};
use crate::jobs::timer::ManualTimer;
use crate::jobs::{Backup, LiveBackup};
use crate::services::{DataChanged, SettingsStore};
use crate::settings::SettingsSection;

/// The Linear user the fake workspace belongs to.
const ME: &str = "00000000-0000-4000-8000-000000000001";
/// The Linear workspace of the fake server.
const WORKSPACE: &str = "aaaaaaaa-0000-4000-8000-000000000001";
/// The one issue of mine the fake server returns.
const ISSUE: &str = "11111111-0000-4000-8000-000000000001";

/// How long a test waits for the runner to get somewhere.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The instant every test runs at.
fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
        .single()
        .expect("a valid instant")
}

/// The `viewer` answer of the fake server.
fn viewer() -> serde_json::Value {
    serde_json::json!({
        "data": {
            "viewer": { "id": ME, "name": "Test", "organization": { "id": WORKSPACE, "urlKey": "test" } }
        }
    })
}

/// One page of mine issues, with no neighbours: one page ends the sync.
fn mine_page() -> serde_json::Value {
    let page_info = serde_json::json!({
        "hasNextPage": false, "hasPreviousPage": false, "startCursor": null, "endCursor": null
    });
    serde_json::json!({
        "data": { "issues": { "pageInfo": page_info.clone(), "nodes": [issue_node(ISSUE, "KFF-1", "Ship the sync")]}}
    })
}

/// The workflow states of a fake workspace's team, as `team(id:)` answers:
/// one `completed` state, one `canceled` one, and the state the issues are in
/// (`docs/spec/02-linear-sync.md` §Mutations).
fn team_states(team_key: &str) -> serde_json::Value {
    let state = |slug: &str, name: &str, kind: &str, position: f64| {
        serde_json::json!({
            "id": format!("{team_key}-{slug}"),
            "name": name,
            "type": kind,
            "position": position,
        })
    };
    serde_json::json!({
        "data": { "team": {
            "id": format!("team-{team_key}"),
            "key": team_key,
            "name": "Kerfufoo",
            "states": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [
                    state("todo", "Todo", "unstarted", 1.0),
                    state("in-progress", "In Progress", "started", 2.0),
                    state("done", "Done", "completed", 3.0),
                    state("canceled", "Canceled", "canceled", 4.0),
                ]
            }
        } }
    })
}

/// The fake Linear GraphQL server: `viewer`, one page of issues — or, when
/// `fail_status` is set, that HTTP status for every request.
async fn fake_linear(fail_status: Option<u16>) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(move |request: &wiremock::Request| {
            if let Some(status) = fail_status {
                return ResponseTemplate::new(status)
                    .set_body_string(r#"{"errors":[{"message":"Unauthorized"}]}"#);
            }
            let body: serde_json::Value = request.body_json().unwrap_or_default();
            let query = body["query"].as_str().unwrap_or_default();
            if query.contains("viewer") {
                ResponseTemplate::new(200).set_body_json(viewer())
            } else if query.contains("TeamStates") {
                // The workflow states of the workspace's team (spec 02
                // §Mutations), which every sync caches.
                ResponseTemplate::new(200).set_body_json(team_states("KFF"))
            } else {
                ResponseTemplate::new(200).set_body_json(mine_page())
            }
        })
        .mount(&server)
        .await;
    server
}

/// A fake Linear server of one workspace: the `viewer` user it belongs to and
/// its own single page of mine issues.
///
/// The viewer and the assignee are separate arguments: two workspaces can
/// disagree about who "me" is, which is exactly what spec 13 requires the sync
/// to respect.
async fn fake_workspace(viewer: &str, assignee: &str, name: &str, identifier: &str) -> MockServer {
    let server = MockServer::start().await;
    let issue = format!("issue-{name}");
    let viewer = viewer.to_owned();
    let assignee = assignee.to_owned();
    let name = name.to_owned();
    let identifier = identifier.to_owned();
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(move |request: &wiremock::Request| {
            let body: serde_json::Value = request.body_json().unwrap_or_default();
            let query = body["query"].as_str().unwrap_or_default();
            if query.contains("viewer") {
                return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": { "viewer": {
                        "id": viewer, "name": name,
                        "organization": { "id": WORKSPACE, "urlKey": name }
                    }}
                }));
            }
            if query.contains("TeamStates") {
                return ResponseTemplate::new(200).set_body_json(team_states(
                    &body["variables"]["id"]
                        .as_str()
                        .unwrap_or("KFF")
                        .replace("team-", ""),
                ));
            }
            let page_info = serde_json::json!({
                "hasNextPage": false, "hasPreviousPage": false,
                "startCursor": null, "endCursor": null
            });
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "issues": { "pageInfo": page_info.clone(), "nodes": [{
                    "id": issue,
                    "identifier": identifier,
                    "title": format!("Ticket {identifier}"),
                    "description": null,
                    "url": format!("https://linear.app/{identifier}"),
                    "priority": 3.0,
                    "estimate": null,
                    "dueDate": null,
                    "sortOrder": 1.0,
                    "subIssueSortOrder": null,
                    "createdAt": "2026-10-01T08:00:00.000Z",
                    "updatedAt": "2026-10-26T10:00:00.000Z",
                    "startedAt": null,
                    "completedAt": null,
                    "canceledAt": null,
                    "archivedAt": null,
                    "team": { "id": "team-KFF", "key": "KFF" },
                    "project": null,
                    "state": { "id": "state-todo", "name": "Todo", "type": "unstarted" },
                    "labels": { "nodes": [] },
                    "parent": null,
                    "creator": { "id": assignee },
                    "assignee": { "id": assignee },
                    "children": { "pageInfo": page_info.clone(), "nodes": [] },
                    "relations": { "pageInfo": page_info.clone(), "nodes": [] },
                    "inverseRelations": { "pageInfo": page_info, "nodes": [] }
                }]}}
            }))
        })
        .mount(&server)
        .await;
    server
}

/// The clients a test runs with: FakeLinear (a local server), the offline
/// estimator, and `backup`.
fn clients_for(server: &MockServer, backup: Arc<dyn Backup>) -> Arc<dyn JobClients> {
    Arc::new(FakeJobClients::new(
        format!("{}/graphql", server.uri()),
        backup,
    ))
}

/// A fake shipper that never ships anything (the jobs other than Backup).
fn no_backup(clock: Arc<dyn Clock>) -> Arc<dyn Backup> {
    Arc::new(FakeBackup::new("/nonexistent/autosched.db", clock))
}

/// The runner under test, on its own runtime task.
struct Harness {
    runner: Arc<JobRunner>,
    status: watch::Receiver<StatusSnapshot>,
    events: broadcast::Receiver<JobEvent>,
    changes: broadcast::Sender<DataChanged>,
    config: watch::Sender<u64>,
    timer: Arc<ManualTimer>,
    reopen: Arc<ReopenRequest>,
    secrets: Arc<MemorySecrets>,
    database: DatabaseConnection,
}

impl Harness {
    /// Start a runner on `database`, with `clients` and the standard test
    /// doubles.
    fn start(
        database: DatabaseConnection,
        database_path: Option<PathBuf>,
        settings: Settings,
        clients: Arc<dyn JobClients>,
        secrets: Arc<MemorySecrets>,
    ) -> Self {
        let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
        let settings = Arc::new(SettingsStore::new(settings));
        let (changes, _) = broadcast::channel(64);
        let (config, config_receiver) = watch::channel(0_u64);
        let reopen = Arc::new(ReopenRequest::new());
        let timer = Arc::new(ManualTimer::new());

        let runner = start(
            JobDeps {
                database: database.clone(),
                database_path,
                home: std::env::temp_dir(),
                data_dir: std::env::temp_dir(),
                config_dir: std::env::temp_dir().join("autosched-tests/config"),
                settings: Arc::clone(&settings),
                secrets: secrets.clone(),
                clock,
                changes: changes.clone(),
                config: config_receiver,
                clients,
                timer: Arc::clone(&timer) as Arc<dyn crate::jobs::Timer>,
                reopen: Arc::clone(&reopen),
            },
            &tokio::runtime::Handle::current(),
        );

        Self {
            status: runner.status(),
            events: runner.subscribe(),
            runner,
            changes,
            config,
            timer,
            reopen,
            secrets,
            database,
        }
    }

    /// Add a Linear account pointed at `base_url` and return its id.
    async fn add_account(&self, name: &str, base_url: &str) -> i32 {
        repo::accounts::create_linear(&self.database, name, base_url, now())
            .await
            .expect("the account is created")
            .id
    }

    /// Store a secret, as the Settings window does.
    async fn set_secret(&self, name: &str, value: &str) {
        self.secrets
            .set(name, value)
            .await
            .expect("the secret store accepts a value");
    }

    /// Wake the runner, as its timer would.
    fn release(&self) {
        self.timer.release();
    }

    /// Announce a configuration change, as a Settings save does
    /// (`Services::notify(DataChanged::Settings)`).
    fn settings_changed(&self) {
        self.config
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }

    /// Wait for the status to say `what`.
    async fn wait_status(
        &mut self,
        what: &str,
        ready: impl Fn(&StatusSnapshot) -> bool,
    ) -> StatusSnapshot {
        let deadline = std::time::Instant::now() + TIMEOUT;
        loop {
            let current = self.status.borrow_and_update().clone();
            if ready(&current) {
                return current;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the status never said {what}; it says {current:?}"
            );
            let _ = tokio::time::timeout(TIMEOUT, self.status.changed()).await;
        }
    }

    /// Wait for an event satisfying `ready`.
    async fn wait_event(&mut self, what: &str, ready: impl Fn(&JobEvent) -> bool) -> JobEvent {
        let deadline = std::time::Instant::now() + TIMEOUT;
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "no job event ever {what}"
            );
            match tokio::time::timeout(Duration::from_millis(50), self.events.recv()).await {
                Ok(Ok(event)) if ready(&event) => return event,
                Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) | Err(_) => {}
                Ok(Err(broadcast::error::RecvError::Closed)) => panic!("the runner stopped"),
            }
        }
    }

    /// The stored runs, newest first.
    async fn runs(&self) -> Vec<JobRunRow> {
        repo::jobs::list(&self.database, &repo::jobs::RunFilter::new())
            .await
            .expect("the runs are readable")
    }

    /// Wait for a run of `job` satisfying `ready`.
    async fn wait_run(
        &self,
        job: &str,
        what: &str,
        ready: impl Fn(&JobRunRow) -> bool,
    ) -> JobRunRow {
        let deadline = std::time::Instant::now() + TIMEOUT;
        loop {
            let run = repo::jobs::latest(&self.database, job)
                .await
                .expect("the runs are readable");
            if let Some(latest) = run.as_ref()
                && ready(latest)
            {
                return latest.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{job} never {what}; the last run is {run:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// The state of `job` right now.
    fn state_of(&self, job: JobId) -> JobState {
        self.status
            .borrow()
            .get(job)
            .expect("the runner knows the job")
            .state()
            .clone()
    }

    /// Whether the registry has a row for `job`.
    fn knows(&self, job: JobId) -> bool {
        self.status.borrow().get(job).is_some()
    }
}

/// An in-memory database whose machine has a name, so the reports job is
/// configured.
async fn database() -> (DatabaseConnection, Settings) {
    let db = autosched_db::testing::memory_db().await;
    let mut settings = Settings::default();
    settings.work_reports.machine_name = "testmachine".to_owned();
    (db, settings)
}

/// A harness with one account, no keys and no backup: the "not configured"
/// state of spec 12 §1.
async fn unconfigured_harness() -> (Harness, MockServer) {
    let server = fake_linear(None).await;
    let (db, settings) = database().await;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let harness = Harness::start(
        db,
        None,
        settings,
        clients_for(&server, no_backup(clock)),
        Arc::new(MemorySecrets::new()),
    );
    harness
        .add_account("work", &format!("{}/graphql", server.uri()))
        .await;
    (harness, server)
}

/// A harness whose Linear account and OpenRouter key are configured, so every
/// job of spec 12 §5 is.
async fn configured_harness(fail_status: Option<u16>) -> (Harness, MockServer) {
    let server = fake_linear(fail_status).await;
    let (db, settings) = database().await;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let secrets = Arc::new(MemorySecrets::new());
    let account =
        repo::accounts::create_linear(&db, "work", &format!("{}/graphql", server.uri()), now())
            .await
            .expect("the account is created")
            .id;
    secrets
        .set(&secret::linear(account), "test-key")
        .await
        .expect("the key is stored");
    secrets
        .set(secret::OPENROUTER, "test-key")
        .await
        .expect("the key is stored");
    let harness = Harness::start(
        db,
        None,
        settings,
        clients_for(&server, no_backup(clock)),
        secrets,
    );
    (harness, server)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_background_job_has_a_row_and_says_why_it_cannot_run() {
    let (mut harness, _server) = unconfigured_harness().await;

    let status = harness
        .wait_status("the job set", |status| !status.is_empty())
        .await;

    assert_eq!(
        status.rows().len(),
        4,
        "one row per background job: {:?}",
        status.rows()
    );

    // The account exists but has no API key, and neither OpenRouter nor the
    // backup is configured: three rows link to the Settings that would fix
    // them (spec 12 §1).
    assert_eq!(
        harness.state_of(JobId::LinearSync { account_id: 1 }),
        JobState::NotConfigured {
            section: SettingsSection::Linear
        }
    );
    assert_eq!(
        harness.state_of(JobId::Estimates),
        JobState::NotConfigured {
            section: SettingsSection::Estimation
        }
    );
    assert_eq!(
        harness.state_of(JobId::Backup),
        JobState::NotConfigured {
            section: SettingsSection::Backup
        }
    );
    assert_eq!(
        harness.state_of(JobId::WorkReports),
        JobState::Idle { last_ok_at: None },
        "the reports job is configured: this machine has a name"
    );

    // A restore is an action, not a background job: its runs are in Activity,
    // but it carries no row.
    assert!(!harness.knows(JobId::Restore));

    // Nothing that is not configured runs: releasing the timer runs the
    // reports job (this machine has a name) and nothing else.
    harness.release();
    let reports = harness
        .wait_run("work-reports", "ran", |run| !run.is_running())
        .await;
    assert_eq!(reports.trigger, "startup");
    assert_eq!(harness.runs().await.len(), 1, "only the configured job ran");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_configured_account_syncs_at_the_startup_tick() {
    let (mut harness, _server) = configured_harness(None).await;
    let mut changes = harness.changes.subscribe();
    harness
        .wait_status("the configured account", |status| {
            status.get(JobId::LinearSync { account_id: 1 }).is_some()
        })
        .await;

    harness.release();
    let run = harness
        .wait_run("linear-sync:1", "finished", |run| !run.is_running())
        .await;

    assert_eq!(run.status, repo::jobs::OK, "{run:?}");
    assert_eq!(run.trigger, "startup", "the first run of the process");
    assert_eq!(
        run.summary().as_deref(),
        Some("synced 1 issues, 0 relations")
    );

    // The issue landed, stamped with the account it came from (spec 13), and
    // the pages were told to reload.
    let issues = repo::issues::list(&harness.database).await.unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].identifier, "KFF-1");
    assert_eq!(issues[0].account_id, Some(1));
    assert_eq!(
        changes.try_recv().ok(),
        Some(DataChanged::Sync),
        "a sync announces that it happened"
    );
    assert_eq!(changes.try_recv().ok(), Some(DataChanged::Issues));

    // The panel shows the success.
    harness
        .wait_status("the last success", |status| {
            matches!(
                status
                    .get(JobId::LinearSync { account_id: 1 })
                    .map(|row| row.state()),
                Some(JobState::Idle {
                    last_ok_at: Some(_)
                })
            )
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_startup_run_happens_on_the_injected_timer() {
    let (mut harness, _server) = configured_harness(None).await;
    harness
        .wait_status("the job set", |status| !status.is_empty())
        .await;

    // The startup run is due, but nothing runs until the test releases the
    // timer: no period of a background job is wall-clock bound.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        harness.runs().await.is_empty(),
        "the timer was not released"
    );
    assert!(
        harness.timer.waits() > 0,
        "the runner waits on the injected timer"
    );

    harness.release();
    harness
        .wait_run("linear-sync:1", "ran", |run| !run.is_running())
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_now_runs_the_accounts_and_the_work_reports() {
    let (mut harness, _server) = configured_harness(None).await;
    harness
        .wait_status("the job set", |status| !status.is_empty())
        .await;

    harness.runner.sync_now();

    let reports = harness
        .wait_run("work-reports", "finished", |run| !run.is_running())
        .await;
    let sync = harness
        .wait_run("linear-sync:1", "finished", |run| !run.is_running())
        .await;

    assert_eq!(sync.trigger, "manual", "the user asked for it");
    assert_eq!(reports.trigger, "manual");
    assert_eq!(reports.status, repo::jobs::OK, "{reports:?}");
    assert_eq!(
        reports.summary().as_deref(),
        Some(
            "no work reports to ingest yet; S3 live events not read (Settings › Backup is \
             not configured)"
        ),
        "this machine has written no report yet (spec 05 §1), and no backup is \
         configured to read live events from (spec 05 §5)"
    );

    let runs = harness.runs().await;
    let jobs: Vec<String> = runs.iter().map(|run| run.job.clone()).collect();
    assert_eq!(
        jobs,
        vec!["work-reports", "linear-sync:1"],
        "**Sync now** runs the accounts first, then the reports; Activity lists \
         the newest first"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sync_that_changed_issues_makes_the_estimation_run_after_it() {
    let (mut harness, _server) = configured_harness(None).await;
    harness
        .wait_status("the job set", |status| !status.is_empty())
        .await;

    harness.runner.sync_now();
    harness
        .wait_run("linear-sync:1", "finished", |run| !run.is_running())
        .await;

    // The estimation is due; the runner picks it up on its next tick
    // (spec 06 §6).
    harness.release();
    let estimates = harness
        .wait_run("estimates", "finished", |run| !run.is_running())
        .await;
    assert_eq!(estimates.status, repo::jobs::OK, "{estimates:?}");
    assert_eq!(estimates.trigger, "schedule");

    let stored = repo::estimates::estimates(&harness.database).await.unwrap();
    assert_eq!(stored.len(), 1, "the issue the sync found is estimated");
    assert_eq!(stored[0].issue_id, ISSUE);
    assert!(stored[0].hours > 0.0, "{:?}", stored[0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_run_is_recorded_notified_and_hinted() {
    let (mut harness, _server) = configured_harness(Some(401)).await;
    harness
        .wait_status("the job set", |status| !status.is_empty())
        .await;

    harness.release();
    let event = harness
        .wait_event("reported the failure", |event| {
            matches!(event.outcome(), Outcome::Failed { .. })
        })
        .await;
    let run = harness
        .wait_run("linear-sync:1", "failed", |run| {
            run.status == repo::jobs::ERROR
        })
        .await;

    assert_eq!(event.run_id(), run.id, "the notification points at the run");
    assert_eq!(event.job(), JobId::LinearSync { account_id: 1 });
    let Outcome::Failed { message, hint } = event.outcome() else {
        panic!("a failure");
    };
    assert!(
        message.contains("401"),
        "one line names the failure: {message}"
    );
    assert!(
        hint.as_deref()
            .is_some_and(|hint| hint.contains("Settings › Linear")),
        "spec 12 §4: a 401 points at the key, got {hint:?}"
    );
    let chain = run.error_chain.as_deref().unwrap_or_default();
    assert!(chain.contains("401"), "{chain}");
    assert!(matches!(
        harness.state_of(JobId::LinearSync { account_id: 1 }),
        JobState::Failing { .. }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_panel_remembers_what_a_previous_process_did() {
    let (db, settings) = database().await;
    // The account is configured, so it carries a row; the previous process
    // left it failing and the reports job succeeding.
    let account = repo::accounts::create_linear(&db, "work", "http://localhost:9/graphql", now())
        .await
        .unwrap()
        .id;
    let secrets = Arc::new(MemorySecrets::new());
    secrets
        .set(&secret::linear(account), "test-key")
        .await
        .unwrap();
    let succeeded = repo::jobs::start(
        &db,
        "work-reports",
        "schedule",
        now() - TimeDelta::minutes(3),
    )
    .await
    .unwrap();
    repo::jobs::finish_ok(&db, succeeded, now() - TimeDelta::minutes(2), None)
        .await
        .unwrap();
    let failed = repo::jobs::start(
        &db,
        "linear-sync:1",
        "schedule",
        now() - TimeDelta::minutes(3),
    )
    .await
    .unwrap();
    repo::jobs::finish_error(
        &db,
        failed,
        now() - TimeDelta::minutes(2),
        "S3 error: 403 Forbidden",
        None,
    )
    .await
    .unwrap();

    let server = fake_linear(None).await;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let mut harness = Harness::start(
        db,
        None,
        settings,
        clients_for(&server, no_backup(clock)),
        secrets,
    );

    harness
        .wait_status("what the previous process did", |status| {
            matches!(
                status.get(JobId::WorkReports).map(|row| row.state()),
                Some(JobState::Idle { last_ok_at: Some(at) })
                    if *at == now() - TimeDelta::minutes(2)
            ) && matches!(
                status
                    .get(JobId::LinearSync { account_id: 1 })
                    .map(|row| row.state()),
                Some(JobState::Failing { message, .. }) if message.contains("403")
            )
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_left_running_by_a_previous_process_is_closed_at_startup() {
    let (db, settings) = database().await;
    let stale = repo::jobs::start(&db, "work-reports", "schedule", now())
        .await
        .unwrap();

    let server = fake_linear(None).await;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let harness = Harness::start(
        db,
        None,
        settings,
        clients_for(&server, no_backup(clock)),
        Arc::new(MemorySecrets::new()),
    );

    let run = harness
        .wait_run("work-reports", "was closed", |run| !run.is_running())
        .await;
    assert_eq!(run.id, stale);
    assert_eq!(run.status, repo::jobs::ERROR);
    assert!(run.error_chain.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_account_is_its_own_job_and_runs_when_it_becomes_configured() {
    let (mut harness, server) = configured_harness(None).await;
    harness
        .wait_status("the first account", |status| {
            status.get(JobId::LinearSync { account_id: 1 }).is_some()
        })
        .await;

    // A second account, added the way the Settings window adds one: a row, a
    // key, and the change announcement (spec 12 §2: applied live).
    let second = harness
        .add_account("second", &format!("{}/graphql", server.uri()))
        .await;
    harness
        .set_secret(&secret::linear(second), "test-key")
        .await;
    harness.settings_changed();

    harness
        .wait_status("the second account", |status| {
            status
                .get(JobId::LinearSync { account_id: second })
                .is_some()
        })
        .await;

    // It became configured, so it runs at once (trigger `settings`).
    harness.release();
    let run = harness
        .wait_run(&format!("linear-sync:{second}"), "finished", |run| {
            !run.is_running()
        })
        .await;
    assert_eq!(run.status, repo::jobs::OK, "{run:?}");
    assert_eq!(run.trigger, "settings");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_accounts_run_two_jobs_against_their_own_workspace() {
    let work = fake_workspace(ME, ME, "Work", "KFF-1").await;
    // The second workspace's viewer is someone else, and its KFF-1 is assigned
    // to the *first* account's viewer: it is not mine there.
    let personal_viewer = "00000000-0000-4000-8000-000000000009";
    let personal = fake_workspace(personal_viewer, ME, "Personal", "KFF-1").await;

    let (db, settings) = database().await;
    let first =
        repo::accounts::create_linear(&db, "Work", &format!("{}/graphql", work.uri()), now())
            .await
            .expect("the first account")
            .id;
    let second = repo::accounts::create_linear(
        &db,
        "Personal",
        &format!("{}/graphql", personal.uri()),
        now(),
    )
    .await
    .expect("the second account")
    .id;

    let secrets = Arc::new(MemorySecrets::new());
    for account in [first, second] {
        secrets
            .set(&secret::linear(account), "test-key")
            .await
            .expect("the key is stored");
    }

    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let mut harness = Harness::start(
        db,
        None,
        settings,
        // No redirect: each account talks to its own workspace (spec 13).
        Arc::new(FakeJobClients::own_linear_endpoints(no_backup(clock))),
        secrets,
    );

    harness
        .wait_status("one row per account", |status| {
            status
                .get(JobId::LinearSync { account_id: first })
                .is_some()
                && status
                    .get(JobId::LinearSync { account_id: second })
                    .is_some()
        })
        .await;

    harness.release();
    for (account, name) in [(first, "Work"), (second, "Personal")] {
        let run = harness
            .wait_run(&format!("linear-sync:{account}"), "finished", |run| {
                !run.is_running()
            })
            .await;
        assert_eq!(run.status, repo::jobs::OK, "{name}: {run:?}");
        assert!(
            run.summary_json
                .as_deref()
                .is_some_and(|summary| summary.contains(name)),
            "the run says which account it synced: {run:?}"
        );
    }

    // Each ticket landed with its own account, and each account kept its own
    // viewer: the two workspaces use the same team key, so their tickets share
    // an identifier (spec 13).
    let cached = repo::issues::list(&harness.database)
        .await
        .expect("the cached tickets");
    assert_eq!(cached.len(), 2, "one ticket per workspace: {cached:?}");
    let accounts: Vec<Option<i32>> = cached.iter().map(|row| row.account_id).collect();
    assert_eq!(accounts, vec![Some(first), Some(second)]);
    assert_eq!(
        cached
            .iter()
            .map(|row| (row.account_id, row.is_mine))
            .collect::<Vec<_>>(),
        vec![(Some(first), true), (Some(second), false)],
        "\"mine\" is per account: the second workspace's viewer is not me, so its \
         ticket assigned to the first account's user is not mine there"
    );

    let index = repo::issues::IdentifierIndex::load(&harness.database)
        .await
        .expect("the identifier index");
    assert_eq!(
        index.unique("KFF-1"),
        None,
        "the identifier two workspaces use resolves to neither"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_is_not_configured_is_never_run_by_sync_now() {
    let (mut harness, _server) = unconfigured_harness().await;
    harness
        .wait_status("the job set", |status| !status.is_empty())
        .await;

    harness.runner.sync_now();
    harness.release();
    harness
        .wait_run("work-reports", "ran", |run| !run.is_running())
        .await;

    assert!(
        repo::jobs::latest(&harness.database, "linear-sync:1")
            .await
            .unwrap()
            .is_none(),
        "the account has no key: **Sync now** skips it"
    );
    assert_eq!(
        harness.state_of(JobId::LinearSync { account_id: 1 }),
        JobState::NotConfigured {
            section: SettingsSection::Linear
        },
        "and the row still says so"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn back_up_now_ships_through_the_real_shipper() {
    // The real WAL shipper (spec 07) over an in-memory bucket: a file
    // database, so there is a WAL to ship (spec 09 §Replication).
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("autosched.db");
    let db = autosched_db::connect(&path).await.unwrap();
    let store = Arc::new(object_store::memory::InMemory::new());

    let mut settings = Settings::default();
    settings.work_reports.machine_name = "testmachine".to_owned();
    settings.backup.enabled = true;
    settings.backup.bucket = "autosched-test".to_owned();
    settings.backup.endpoint = "http://localhost:8333".to_owned();
    settings.backup.prefix = "autosched".to_owned();

    let secrets = Arc::new(MemorySecrets::new());
    secrets
        .set(secret::BACKUP_ACCESS_KEY, "access")
        .await
        .unwrap();
    secrets
        .set(secret::BACKUP_SECRET_KEY, "secret")
        .await
        .unwrap();

    let server = fake_linear(None).await;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let clients: Arc<dyn JobClients> = Arc::new(ReplicatorClients {
        clients: FakeJobClients::new(
            format!("{}/graphql", server.uri()),
            no_backup(Arc::clone(&clock)),
        ),
        store: Arc::clone(&store),
        clock,
    });

    let mut harness = Harness::start(db, Some(path.clone()), settings, clients, secrets);

    // The shipper starts with the job set and reports its first cycle: the row
    // shows the shipping task's own status (spec 12 §1, spec 07 §Shipping).
    harness
        .wait_status("the shipper's first cycle", |status| {
            matches!(
                status.get(JobId::Backup).map(|row| row.state()),
                Some(JobState::Idle {
                    last_ok_at: Some(_)
                })
            )
        })
        .await;

    // **Back up now** goes through the runner, so it is in Activity too.
    harness.runner.run_now(JobId::Backup);
    let run = harness
        .wait_run("backup", "finished", |run| !run.is_running())
        .await;
    assert_eq!(run.status, repo::jobs::OK, "{run:?}");
    assert_eq!(run.trigger, "manual");
    assert!(
        run.summary()
            .as_deref()
            .unwrap_or_default()
            .contains("shipped"),
        "{:?}",
        run.summary()
    );

    // The bucket holds what the shipper uploaded.
    let objects: Vec<String> = store
        .list(None)
        .map_ok(|object| object.location.to_string())
        .try_collect()
        .await
        .unwrap();
    assert!(
        objects.iter().any(|key| key.contains("/generations/")),
        "the snapshot is in the bucket: {objects:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_is_staged_beside_the_database_in_use_and_the_next_start_applies_it() {
    // The database that gets backed up, and the one a user restores into: two
    // files, two connections — what `docs/spec/10-e2e.md` §E2E-3 stages.
    let directory = tempfile::tempdir().unwrap();
    let lost = directory.path().join("lost.db");
    let lost_db = autosched_db::connect(&lost).await.unwrap();
    repo::buckets::create(&lost_db, None, "Lost", now())
        .await
        .unwrap();

    let store = Arc::new(object_store::memory::InMemory::new());
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let shipper = autosched_replicate::Replicator::start(
        &lost,
        lost_db.clone(),
        Arc::clone(&store) as Arc<dyn object_store::ObjectStore>,
        "autosched",
        autosched_replicate::ReplicationConfig {
            clock: Arc::clone(&clock),
            // The tests drive the cycles by hand.
            tick_interval: Duration::from_secs(3600),
            ..autosched_replicate::ReplicationConfig::default()
        },
    );
    shipper.ship_now().await.unwrap();
    let generation = shipper
        .status()
        .borrow()
        .generation
        .clone()
        .expect("the shipper started a generation");

    // The app runs on another database whose backup is configured: that one is
    // what **Restore…** replaces.
    let in_use = directory.path().join("autosched.db");
    let db = autosched_db::connect(&in_use).await.unwrap();
    repo::buckets::create(&db, None, "In use", now())
        .await
        .unwrap();

    let mut settings = Settings::default();
    settings.work_reports.machine_name = "testmachine".to_owned();
    settings.backup.enabled = true;
    settings.backup.bucket = "autosched-test".to_owned();
    settings.backup.endpoint = "http://localhost:8333".to_owned();
    settings.backup.prefix = "autosched".to_owned();
    let secrets = Arc::new(MemorySecrets::new());
    secrets
        .set(secret::BACKUP_ACCESS_KEY, "access")
        .await
        .unwrap();
    secrets
        .set(secret::BACKUP_SECRET_KEY, "secret")
        .await
        .unwrap();

    let server = fake_linear(None).await;
    let clients: Arc<dyn JobClients> = Arc::new(ReplicatorClients {
        clients: FakeJobClients::new(
            format!("{}/graphql", server.uri()),
            no_backup(Arc::clone(&clock)),
        ),
        store: Arc::clone(&store),
        clock: Arc::clone(&clock),
    });
    let mut harness = Harness::start(db, Some(in_use.clone()), settings, clients, secrets);
    harness
        .wait_status("the shipper's first cycle", |status| {
            matches!(
                status.get(JobId::Backup).map(|row| row.state()),
                Some(JobState::Idle {
                    last_ok_at: Some(_)
                })
            )
        })
        .await;

    // The listing the **Restore…** dialog reads carries the facts of each
    // generation — the size of its snapshot and the time of its newest object —
    // not only its id (spec 07 §Restore: the id of a generation ends in a
    // random suffix, so it is nothing to choose on).
    let generations = harness
        .runner
        .generations()
        .await
        .expect("the query runs")
        .expect("the generations are listed");
    let listed = generations
        .iter()
        .find(|listed| listed.id == generation)
        .expect("the generation the shipper started is listed");
    assert!(
        listed.snapshot_bytes.is_some_and(|bytes| bytes > 0),
        "the snapshot's size comes from the listing: {listed:?}"
    );
    assert!(
        listed.newest_at.timestamp() > 0,
        "the newest object's time comes from the listing: {listed:?}"
    );

    // **Restore…** the generation of the lost database.
    harness.runner.restore(Some(generation.clone()));
    let event = harness
        .wait_event("finished the restore", |event| {
            event.job() == JobId::Restore
        })
        .await;
    assert!(matches!(event.outcome(), Outcome::Ok { .. }), "{event:?}");
    assert!(
        harness.reopen.is_requested(),
        "spec 12 §2: a restore reopens the restored database"
    );

    // The run is recorded in the database *this* process used, and the restored
    // file waits beside it: the database in use was not replaced under it.
    let run = harness
        .wait_run("restore", "finished", |run| !run.is_running())
        .await;
    assert_eq!(run.status, repo::jobs::OK);
    assert!(run.summary().unwrap_or_default().contains(&generation));
    assert!(
        autosched_replicate::marker_path(&in_use).is_file(),
        "the restore waits as a marker"
    );
    assert!(
        autosched_replicate::staged_path(&in_use).is_file(),
        "the staged file waits beside the database"
    );
    let in_use_buckets: Vec<String> = repo::buckets::list(&harness.database)
        .await
        .unwrap()
        .into_iter()
        .map(|bucket| bucket.name)
        .collect();
    assert_eq!(in_use_buckets, vec!["In use"], "the staging left it alone");

    // The start that follows — the composition root, before it opens the
    // database — swaps the staged file in and records the restore in it.
    let report = crate::jobs::finish_pending_restore(&in_use)
        .await
        .unwrap()
        .expect("a pending restore");
    assert_eq!(report.generation, generation);

    let restored = autosched_db::connect(&in_use).await.unwrap();
    let buckets: Vec<String> = repo::buckets::list(&restored)
        .await
        .unwrap()
        .into_iter()
        .map(|bucket| bucket.name)
        .collect();
    assert_eq!(
        buckets,
        vec!["Lost"],
        "the restored database is the backed-up one, and not the replaced one: \
         its WAL was taken away with it"
    );
    assert_eq!(integrity(&restored).await, "ok");
    assert!(
        !autosched_replicate::marker_path(&in_use).exists(),
        "the marker is gone once it is applied"
    );

    // Activity of the app that reopens on it: the restore is the run it was
    // (started and finished when it happened, spec 12 §3).
    let run = repo::jobs::latest(&restored, &JobId::Restore.key())
        .await
        .unwrap()
        .expect("the restored database knows the restore");
    assert_eq!(run.status, repo::jobs::OK);
    assert_eq!(run.trigger, "manual");
    assert_eq!(
        run.summary().as_deref(),
        Some(format!("restored generation {generation} into {}", in_use.display()).as_str())
    );

    // The database that was in use is kept beside it, with its rows.
    let kept = autosched_replicate::kept_path(&in_use, now());
    let backup = autosched_db::connect(&kept).await.unwrap();
    let backup_buckets: Vec<String> = repo::buckets::list(&backup)
        .await
        .unwrap()
        .into_iter()
        .map(|bucket| bucket.name)
        .collect();
    assert_eq!(backup_buckets, vec!["In use"]);

    shipper.shutdown().await;
}

/// `PRAGMA integrity_check` on `db` (`docs/spec/07-replication.md` §Restore).
async fn integrity(db: &DatabaseConnection) -> String {
    let statement = sea_orm::Statement::from_string(
        sea_orm::DbBackend::Sqlite,
        "PRAGMA integrity_check".to_owned(),
    );
    db.query_one_raw(statement)
        .await
        .unwrap()
        .expect("integrity_check answers")
        .try_get("", "integrity_check")
        .unwrap()
}

/// The clients of the backup test: the real shipper over an in-memory store,
/// and the fake Linear and estimation pair for everything else.
struct ReplicatorClients {
    clients: FakeJobClients,
    store: Arc<object_store::memory::InMemory>,
    clock: Arc<dyn Clock>,
}

#[async_trait::async_trait]
impl JobClients for ReplicatorClients {
    fn linear(
        &self,
        base_url: &str,
        api_key: &str,
    ) -> anyhow::Result<autosched_linear::LinearClient> {
        self.clients.linear(base_url, api_key)
    }

    fn estimation(
        &self,
        base_url: &str,
        api_key: &str,
        chat_model: &str,
        embedding_model: &str,
    ) -> anyhow::Result<Estimation> {
        self.clients
            .estimation(base_url, api_key, chat_model, embedding_model)
    }

    fn everhour(
        &self,
        base_url: &str,
        api_key: &str,
    ) -> anyhow::Result<Arc<dyn autosched_everhour::ExportApi>> {
        self.clients.everhour(base_url, api_key)
    }

    fn machine(&self, machine: &crate::machines::Machine) -> Arc<dyn autosched_worklog::Shell> {
        crate::machines::live_shell(machine)
    }

    fn backup(&self, request: &BackupSpecRef<'_>) -> anyhow::Result<Arc<dyn Backup>> {
        Ok(Arc::new(LiveBackup::new(
            request.database_path.to_path_buf(),
            request.database.clone(),
            Arc::clone(&self.store) as Arc<dyn object_store::ObjectStore>,
            request.spec.settings().prefix.clone(),
            Arc::clone(&self.clock),
            Duration::from_millis(20),
        )))
    }

    fn object_store(
        &self,
        _backup: &autosched_db::settings::Backup,
        _access_key: &str,
        _secret_key: &str,
    ) -> anyhow::Result<Arc<dyn object_store::ObjectStore>> {
        Ok(Arc::clone(&self.store) as Arc<dyn object_store::ObjectStore>)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_is_a_run_and_asks_the_process_to_reopen() {
    let (mut harness, _backup, _directory) = configured_backup_harness().await;

    // The dialog's list, newest first.
    let generations = harness
        .runner
        .generations()
        .await
        .expect("the query runs")
        .expect("the generations are listed");
    assert_eq!(generations.len(), 2);
    assert_eq!(generations[0].id, "20261027T090000-bbbbbbbb");
    assert_eq!(
        generations[0].snapshot_bytes,
        Some(1_048_576),
        "the dialog names the size of the snapshot it would restore"
    );

    harness
        .runner
        .restore(Some("20261027T080000-aaaaaaaa".to_owned()));
    let event = harness
        .wait_event("finished the restore", |event| {
            event.job() == JobId::Restore
        })
        .await;
    assert!(matches!(event.outcome(), Outcome::Ok { .. }), "{event:?}");
    assert!(
        harness.reopen.is_requested(),
        "spec 12 §2: a restore reopens the restored database"
    );

    let run = harness
        .wait_run("restore", "finished", |run| !run.is_running())
        .await;
    assert_eq!(run.status, repo::jobs::OK);
    assert_eq!(run.trigger, "manual");
    assert!(
        run.summary()
            .as_deref()
            .unwrap_or_default()
            .contains("20261027T080000-aaaaaaaa"),
        "{:?}",
        run.summary()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_restore_is_recorded_and_does_not_ask_for_a_reopen() {
    let (db, mut settings) = database().await;
    settings.backup.enabled = true;
    settings.backup.bucket = "autosched-test".to_owned();

    let server = fake_linear(None).await;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("autosched.db");
    let backup = Arc::new(
        FakeBackup::new(&target, clock).with_restore_failure("the snapshot object is missing"),
    );
    let secrets = Arc::new(MemorySecrets::new());
    secrets
        .set(secret::BACKUP_ACCESS_KEY, "access")
        .await
        .unwrap();
    secrets
        .set(secret::BACKUP_SECRET_KEY, "secret")
        .await
        .unwrap();
    let clients = clients_for(&server, backup as Arc<dyn Backup>);

    let mut harness = Harness::start(db, Some(target.clone()), settings, clients, secrets);
    harness
        .wait_status("the configured backup", |status| {
            status
                .get(JobId::Backup)
                .is_some_and(|row| !matches!(row.state(), JobState::NotConfigured { .. }))
        })
        .await;

    harness.runner.restore(None);
    let run = harness
        .wait_run("restore", "failed", |run| !run.is_running())
        .await;
    assert_eq!(run.status, repo::jobs::ERROR);
    assert!(
        run.error_chain
            .as_deref()
            .unwrap_or_default()
            .contains("missing")
    );
    assert!(
        !harness.reopen.is_requested(),
        "a failed restore must not restart the app"
    );
    assert!(
        !target.exists(),
        "a failed restore must not produce a database"
    );
}

/// A harness whose configured backup is the fake shipper with two
/// generations.
async fn configured_backup_harness() -> (Harness, Arc<FakeBackup>, tempfile::TempDir) {
    let (db, mut settings) = database().await;
    settings.backup.enabled = true;
    settings.backup.bucket = "autosched-test".to_owned();

    let server = fake_linear(None).await;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    // The database the fake shipper restores into is a path of its own: the
    // restore records its run *there* (the restored file is the one the app
    // opens again, spec 12 §3), so it must not be a path shared with another
    // test.
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("autosched.db");
    let backup = Arc::new(FakeBackup::new(&target, clock).with_generations(&[
        Generation::new("20261027T090000-bbbbbbbb", now(), Some(1_048_576)),
        Generation::new("20261027T080000-aaaaaaaa", now(), Some(512)),
    ]));
    let secrets = Arc::new(MemorySecrets::new());
    secrets
        .set(secret::BACKUP_ACCESS_KEY, "access")
        .await
        .unwrap();
    secrets
        .set(secret::BACKUP_SECRET_KEY, "secret")
        .await
        .unwrap();
    let clients = clients_for(&server, Arc::clone(&backup) as Arc<dyn Backup>);

    let mut harness = Harness::start(db, Some(target), settings, clients, secrets);
    harness
        .wait_status("the configured backup", |status| {
            status.get(JobId::Backup).is_some_and(|row| {
                !matches!(row.state(), JobState::NotConfigured { .. }) || backup.is_started()
            })
        })
        .await;
    (harness, backup, directory)
}

// ----- the work-report actions (spec 05 §3, §4; spec 06 §7) ----------------

/// The `config.work_reports.remote` entry `name`.
fn remote_machine(name: &str) -> autosched_db::settings::RemoteMachine {
    autosched_db::settings::RemoteMachine {
        name: name.to_owned(),
        ssh: format!("remys@{name}"),
        path: format!("~/.local/share/autosched/work-reports/{name}"),
        ssh_args: Vec::new(),
    }
}

/// A harness whose work-report actions run on fake machines the test can read,
/// with no Linear account (nothing here needs one).
///
/// Backup endpoint and bucket are set and both **backup keys** are in the
/// secret store, so **Install plugin** can follow the install with the
/// credentials file of spec 05 §3a — the plugin uploads with the backup key.
async fn machines_harness(
    machine: &str,
    remotes: Vec<autosched_db::settings::RemoteMachine>,
) -> (Harness, Arc<crate::machines::FakeMachines>) {
    let server = fake_linear(None).await;
    let (db, mut settings) = database().await;
    settings.work_reports.machine_name = machine.to_owned();
    settings.work_reports.remote = remotes;
    settings.backup.bucket = "autosched-test".to_owned();
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let clients = Arc::new(FakeJobClients::new(
        format!("{}/graphql", server.uri()),
        no_backup(clock),
    ));
    let machines = clients.machines();
    let secrets = Arc::new(MemorySecrets::with([
        (
            secret::BACKUP_ACCESS_KEY.to_owned(),
            "backup-key-id".to_owned(),
        ),
        (
            secret::BACKUP_SECRET_KEY.to_owned(),
            "backup-secret-key".to_owned(),
        ),
    ]));
    let harness = Harness::start(db, None, settings, clients, secrets);
    (harness, machines)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_plugin_install_reaches_the_machine_it_was_asked_for() {
    let (mut harness, machines) =
        machines_harness("testmachine", vec![remote_machine("laptop")]).await;
    let laptop = crate::machines::Machine::Remote(remote_machine("laptop"));
    let local = crate::machines::Machine::Local;

    // An action, not a background job: no row in the status panel, but its run
    // is in Activity (spec 12 §1, §3).
    assert!(!harness.knows(JobId::PluginInstall));
    harness.runner.install_plugin(laptop.clone());

    let event = harness
        .wait_event("the plugin was installed", |event| {
            event.job() == JobId::PluginInstall
        })
        .await;
    let Outcome::Ok { summary } = event.outcome() else {
        panic!("the install failed: {event:?}");
    };
    let version = autosched_worklog::PluginSource::bundled()
        .version()
        .expect("the bundled plugin has a version");
    assert!(summary.contains("configured"), "{summary}");
    assert!(summary.contains("laptop"), "{summary}");
    // The user has to restart OpenCode there for the new files to be loaded
    // (spec 05 §3, the real case of 2026-10-28).
    assert!(
        summary.contains("restart OpenCode on laptop"),
        "the install says what the machine needs: {summary}"
    );

    // The plugin really landed on that machine: its OpenCode config enables the
    // package and the backfill sources are there — and this machine was never
    // touched.
    let config = format!(
        "{}/.config/opencode/opencode.json",
        crate::machines::FAKE_HOME
    );
    let shell = machines.shell(&laptop);
    let written = shell.read(&config).expect("the config is on the machine");
    let written: serde_json::Value = serde_json::from_slice(&written).unwrap();
    assert_eq!(
        written["plugins"][0]["package"],
        autosched_worklog::PLUGIN_PACKAGE
    );
    assert_eq!(written["plugins"][0]["options"]["machine"], "laptop");
    assert!(
        shell
            .read(&format!(
                "{}/.local/share/autosched/backfill/{version}/src/backfill.ts",
                crate::machines::FAKE_HOME
            ))
            .is_some(),
        "the backfill sources are on the machine"
    );
    let commands = shell.commands();
    assert!(
        commands
            .iter()
            .all(|command| !command.contains("bun install")),
        "the application runs no package manager: {commands:?}"
    );
    // The credentials file of spec 05 §3a went with it, carrying the Backup
    // settings and the backup key — and only through the shell's stdin.
    let credentials = shell
        .read("/home/fake/.config/autosched/work-report-upload.json")
        .expect("the upload credentials were written on that machine");
    let credentials: serde_json::Value =
        serde_json::from_slice(&credentials).expect("the credentials are JSON");
    assert_eq!(credentials["bucket"], "autosched-test");
    assert_eq!(credentials["access_key_id"], "backup-key-id");
    assert_eq!(credentials["secret_access_key"], "backup-secret-key");
    assert_eq!(
        credentials["region"], "ams3",
        "the backup's region goes with the rest"
    );
    assert!(
        commands
            .iter()
            .any(|command| command.starts_with("umask 077")),
        "the credentials were written by the documented script: {commands:?}"
    );
    assert!(
        machines.shell(&local).commands().is_empty(),
        "only the machine the user asked for is touched"
    );

    // The run is in Activity under its own job key (spec 12 §3).
    let run = harness
        .wait_run("plugin-install", "finished", |run| !run.is_running())
        .await;
    assert_eq!(run.status, repo::jobs::OK);
    assert_eq!(run.trigger, "manual");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installing_without_the_backup_key_is_refused() {
    let server = fake_linear(None).await;
    let (db, mut settings) = database().await;
    settings.work_reports.machine_name = "refuse-key".to_owned();
    settings.backup.bucket = "autosched-test".to_owned();
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let clients = Arc::new(FakeJobClients::new(
        format!("{}/graphql", server.uri()),
        no_backup(clock),
    ));
    let machines = clients.machines();
    let mut harness = Harness::start(db, None, settings, clients, Arc::new(MemorySecrets::new()));

    let laptop = crate::machines::Machine::Remote(remote_machine("laptop"));
    harness.runner.install_plugin(laptop.clone());
    let event = harness
        .wait_event("the install was refused", |event| {
            event.job() == JobId::PluginInstall
        })
        .await;
    let Outcome::Failed { message, .. } = event.outcome() else {
        panic!("an install without a backup key must be refused: {event:?}");
    };
    assert!(message.contains("Settings › Backup"), "{message}");
    assert!(message.contains("access key"), "{message}");

    // The plugin did not land: an install that cannot be followed by the
    // credentials of §3a is refused whole.
    let config = format!(
        "{}/.config/opencode/opencode.json",
        crate::machines::FAKE_HOME
    );
    assert!(
        machines.shell(&laptop).read(&config).is_none(),
        "the plugin was configured without its upload credentials"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installing_without_a_bucket_is_refused() {
    let server = fake_linear(None).await;
    let (db, settings) = database().await;
    // The bucket is empty (the default); the backup key is there, so the
    // refusal is about Backup, not the key.
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let clients = Arc::new(FakeJobClients::new(
        format!("{}/graphql", server.uri()),
        no_backup(clock),
    ));
    let secrets = Arc::new(MemorySecrets::with([
        (
            secret::BACKUP_ACCESS_KEY.to_owned(),
            "backup-key-id".to_owned(),
        ),
        (
            secret::BACKUP_SECRET_KEY.to_owned(),
            "backup-secret-key".to_owned(),
        ),
    ]));
    let mut harness = Harness::start(db, None, settings, clients, secrets);

    harness
        .runner
        .install_plugin(crate::machines::Machine::Remote(remote_machine("laptop")));
    let event = harness
        .wait_event("the install was refused", |event| {
            event.job() == JobId::PluginInstall
        })
        .await;
    let Outcome::Failed { message, .. } = event.outcome() else {
        panic!("an install without a bucket must be refused: {event:?}");
    };
    assert!(message.contains("Backup"), "{message}");
    assert!(message.contains("bucket"), "{message}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_work_reports_job_reads_the_live_events_on_s3() {
    let server = fake_linear(None).await;
    let (db, mut settings) = database().await;
    settings.work_reports.machine_name = "s3-local".to_owned();
    settings.backup.bucket = "autosched-test".to_owned();

    // A machine's live object, under the backup prefix (spec 05 §1, §3a).
    let store = Arc::new(object_store::memory::InMemory::new());
    let key = object_store::path::Path::from(
        "autosched/work-reports/zbook/live/2026/10/27/09/20261027T090000.000Z-1-1.jsonl",
    );
    let line = "{\"v\":1,\"id\":\"s3a\",\"kind\":\"activity\",\
                \"ts\":\"2026-10-27T09:00:00Z\",\"machine\":\"zbook\",\
                \"session_id\":\"ses_s3\",\"role\":\"user\",\"message_id\":\"m1\"}\n";
    store
        .put(&key, line.as_bytes().to_vec().into())
        .await
        .expect("the object is staged");

    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let clients = Arc::new(
        FakeJobClients::new(format!("{}/graphql", server.uri()), no_backup(clock))
            .with_object_store(store),
    );
    // The backup credentials are what s3_store() needs (spec 05 §5).
    let secrets = Arc::new(MemorySecrets::with([
        (secret::BACKUP_ACCESS_KEY.to_owned(), "bk".to_owned()),
        (secret::BACKUP_SECRET_KEY.to_owned(), "bks".to_owned()),
    ]));
    let harness = Harness::start(db, None, settings, clients, secrets);

    harness.runner.run_now(JobId::WorkReports);
    let run = harness
        .wait_run("work-reports", "finished", |run| !run.is_running())
        .await;
    assert_eq!(run.status, repo::jobs::OK, "{run:?}");
    let summary = run.summary().unwrap_or_default();
    assert!(summary.contains("ingested 1 events"), "{summary}");
    assert!(
        !summary.contains("S3 live events not read"),
        "S3 is configured here: {summary}"
    );

    let stored = repo::worklog::events(&harness.database)
        .await
        .expect("the events are readable");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].machine, "zbook");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn importing_the_history_backfills_every_machine_then_ingests() {
    let machine = "t16-import";
    let (mut harness, machines) = machines_harness(machine, vec![remote_machine("laptop")]).await;
    // The remote cannot be reached: its backfill fails, and the run says so
    // without dying (spec 05 §5).
    machines
        .shell(&crate::machines::Machine::Remote(remote_machine("laptop")))
        .unreachable("connect refused");

    // This machine's reports are real files on this machine's disk: the script
    // writes them, the test stages what it would have written.
    let root = std::env::temp_dir()
        .join("autosched/work-reports")
        .join(machine);
    std::fs::create_dir_all(root.join("backfill")).expect("a report directory");
    std::fs::write(root.join("backfill/2026-10-26.jsonl"), report_lines()).expect("a report file");

    harness.runner.import_history();
    let event = harness
        .wait_event("the history was imported", |event| {
            event.job() == JobId::HistoryImport
        })
        .await;
    let Outcome::Ok { summary } = event.outcome() else {
        panic!("the import failed: {event:?}");
    };
    assert!(summary.contains("1200 messages"), "{summary}");
    assert!(summary.contains("96 markers"), "{summary}");
    assert!(summary.contains("laptop"), "{summary}");
    assert!(summary.contains("ingested 2 events"), "{summary}");

    // What the backfill wrote is in the database, and the intervals were
    // recomputed from it.
    let stored = repo::worklog::events(&harness.database)
        .await
        .expect("the events are readable");
    assert_eq!(stored.len(), 2);
    let run = harness
        .wait_run("history-import", "finished", |run| !run.is_running())
        .await;
    assert_eq!(run.status, repo::jobs::OK);
    assert_eq!(run.trigger, "manual");

    std::fs::remove_dir_all(&root).expect("the report directory is removed again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn importing_the_history_replaces_the_markers_of_an_older_detector() {
    let machine = "t30-reimport";
    let (mut harness, _machines) = machines_harness(machine, vec![]).await;

    let root = std::env::temp_dir()
        .join("autosched/work-reports")
        .join(machine);
    std::fs::create_dir_all(root.join("backfill")).expect("a report directory");
    std::fs::write(root.join("backfill/2026-10-26.jsonl"), report_lines()).expect("a report file");

    // What an older detector wrote for the same session before the rules
    // changed: a marker of a Linear *write* call (spec 05 §2 S4), which the
    // regenerated report no longer contains.
    let stale = autosched_core::worklog::WorkEvent::from_jsonl_line(&stale_marker_line(machine))
        .expect("a marker line");
    repo::worklog::insert_events(&harness.database, &[stale])
        .await
        .expect("the stale marker is stored");
    assert_eq!(
        repo::worklog::events(&harness.database)
            .await
            .expect("events")
            .len(),
        1
    );

    harness.runner.import_history();
    harness
        .wait_event("the history was imported", |event| {
            event.job() == JobId::HistoryImport
        })
        .await;

    // The stale marker is gone, the two events of the regenerated report are
    // there, and they are the ones the intervals were recomputed from.
    let stored = repo::worklog::events(&harness.database)
        .await
        .expect("the events are readable");
    assert!(
        stored
            .iter()
            .all(|event| event.ticket.as_deref() != Some("GAZ-286")),
        "the marker an older detector wrote survived the re-import: {stored:?}"
    );
    assert_eq!(stored.len(), 2, "{stored:?}");
    // The tree was read from byte 0 again: its cursor names the file with its
    // whole length (the intervals of the replaced events are recomputed by the
    // same run, `autosched_worklog::recompute_intervals`).
    let cursor = repo::cursors::get(&harness.database, "local")
        .await
        .expect("cursor")
        .expect("cursor row");
    assert!(cursor.contains("backfill/2026-10-26.jsonl"), "{cursor}");

    std::fs::remove_dir_all(&root).expect("the report directory is removed again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn importing_the_history_without_a_report_tree_imports_nothing() {
    let machine = "t30-no-tree";
    let root = std::env::temp_dir()
        .join("autosched/work-reports")
        .join(machine);
    if root.is_dir() {
        std::fs::remove_dir_all(&root).expect("the stale report directory is removed");
    }
    let (mut harness, _machines) = machines_harness(machine, vec![]).await;
    assert!(!root.is_dir(), "this machine has no report tree");

    harness.runner.import_history();
    let event = harness
        .wait_event("the history was imported", |event| {
            event.job() == JobId::HistoryImport
        })
        .await;
    let Outcome::Ok { summary } = event.outcome() else {
        panic!("a machine with no report tree yet failed the import: {event:?}");
    };
    assert!(
        summary.contains("no work reports to ingest yet"),
        "{summary}"
    );
}

/// The marker of a Linear write call, as the detector before S4 wrote it
/// (research §12): a ticket that is only ever *managed*.
fn stale_marker_line(machine: &str) -> String {
    use autosched_core::worklog::{EventKind, MarkerSource, WORK_EVENT_VERSION, WorkEvent};
    let marker = WorkEvent {
        v: WORK_EVENT_VERSION,
        id: "stale1".to_owned(),
        kind: EventKind::Marker,
        ts: now() - TimeDelta::days(1),
        machine: machine.to_owned(),
        session_id: "ses_t16".to_owned(),
        parent_session_id: None,
        directory: Some("/home/remys/dev/pizagram".to_owned()),
        role: None,
        message_id: Some("msg_t16".to_owned()),
        ticket: Some("GAZ-286".to_owned()),
        source: Some(MarkerSource::LinearTool),
        confidence: Some(0.9),
        evidence: Some("linear_save_issue GAZ-286".to_owned()),
    };
    serde_json::to_string(&marker).expect("a marker line")
}

/// Two JSONL events of spec 05 §1: a marker and the activity that follows it.
fn report_lines() -> String {
    use autosched_core::worklog::{EventKind, MarkerSource, Role, WORK_EVENT_VERSION, WorkEvent};
    let event = |id: &str, kind| WorkEvent {
        v: WORK_EVENT_VERSION,
        id: id.to_owned(),
        kind,
        ts: now() - TimeDelta::days(1),
        machine: "t16-import".to_owned(),
        session_id: "ses_t16".to_owned(),
        parent_session_id: None,
        directory: Some("/home/remys/dev/kff".to_owned()),
        role: None,
        message_id: Some("msg_t16".to_owned()),
        ticket: None,
        source: None,
        confidence: None,
        evidence: None,
    };
    let mut marker = event("m1", EventKind::Marker);
    marker.ticket = Some("KFF-129".to_owned());
    marker.source = Some(MarkerSource::UserIntent);
    marker.confidence = Some(0.9);

    let mut activity = event("a1", EventKind::Activity);
    activity.role = Some(Role::User);

    format!(
        "{}\n{}\n",
        serde_json::to_string(&marker).expect("a marker line"),
        serde_json::to_string(&activity).expect("an activity line"),
    )
}

/// One issue of the fake workspace, as Linear returns it.
fn issue_node(id: &str, identifier: &str, title: &str) -> serde_json::Value {
    let page_info = serde_json::json!({
        "hasNextPage": false, "hasPreviousPage": false, "startCursor": null, "endCursor": null
    });
    serde_json::json!({
        "id": id,
        "identifier": identifier,
        "title": title,
        "description": "One issue.",
        "url": format!("https://linear.app/test/issue/{identifier}"),
        "priority": 3,
        "estimate": null,
        "dueDate": null,
        "sortOrder": 1.0,
        "subIssueSortOrder": null,
        "createdAt": "2026-10-01T08:00:00.000Z",
        "updatedAt": "2026-10-26T10:00:00.000Z",
        "startedAt": null,
        "completedAt": null,
        "canceledAt": null,
        "archivedAt": null,
        "team": {
            "id": format!("team-{}", identifier.split('-').next().unwrap_or("KFF")),
            "key": identifier.split('-').next().unwrap_or("KFF"),
        },
        "project": null,
        "state": { "id": "state-todo", "name": "Todo", "type": "unstarted" },
        "labels": { "nodes": [] },
        "parent": null,
        "creator": { "id": ME },
        "assignee": { "id": ME },
        "children": { "pageInfo": page_info.clone(), "nodes": [] },
        "relations": { "pageInfo": page_info.clone(), "nodes": [] },
        "inverseRelations": { "pageInfo": page_info, "nodes": [] }
    })
}

/// The fake Linear server of the history backfill: `viewer`, one page of mine
/// issues, and the aliased `issue(id:)` lookups of spec 02 §5 — the query the
/// app sends for the tickets the markers name (spec 06 §7).
async fn fake_linear_with_identifiers() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(|request: &wiremock::Request| {
            let body: serde_json::Value = request.body_json().unwrap_or_default();
            let query = body["query"].as_str().unwrap_or_default();
            if query.contains("viewer") {
                return ResponseTemplate::new(200).set_body_json(viewer());
            }
            if query.contains("query Issues(") {
                let mut data = serde_json::Map::new();
                for (alias, value) in body["variables"].as_object().cloned().unwrap_or_default() {
                    let identifier = value.as_str().unwrap_or_default();
                    // Linear knows one ticket per team key: anything else
                    // comes back as an error, the way spec 02 §5 expects.
                    if !identifier.starts_with("KFF-") {
                        continue;
                    }
                    data.insert(
                        alias,
                        issue_node(
                            &format!("uuid-{identifier}"),
                            identifier,
                            &format!("Ticket {identifier}"),
                        ),
                    );
                }
                return ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": data }));
            }
            ResponseTemplate::new(200).set_body_json(mine_page())
        })
        .mount(&server)
        .await;
    server
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn training_on_the_history_fetches_what_the_markers_name_first() {
    let server = fake_linear_with_identifiers().await;
    let (db, settings) = database().await;
    let account =
        repo::accounts::create_linear(&db, "work", &format!("{}/graphql", server.uri()), now())
            .await
            .expect("the account is created")
            .id;
    let secrets = Arc::new(MemorySecrets::new());
    secrets
        .set(&secret::linear(account), "test-key")
        .await
        .expect("the key is stored");
    secrets
        .set(secret::OPENROUTER, "test-key")
        .await
        .expect("the key is stored");

    // A marker naming a ticket that is not cached: exactly what the history
    // backfill has to fetch before it can train on it (spec 06 §7).
    let marker = {
        use autosched_core::worklog::{EventKind, MarkerSource, WORK_EVENT_VERSION, WorkEvent};
        WorkEvent {
            v: WORK_EVENT_VERSION,
            id: "history-marker".to_owned(),
            kind: EventKind::Marker,
            ts: now() - TimeDelta::days(30),
            machine: "testmachine".to_owned(),
            session_id: "ses_history".to_owned(),
            parent_session_id: None,
            directory: Some("/home/remys/dev/kff".to_owned()),
            role: None,
            message_id: Some("msg_history".to_owned()),
            ticket: Some("KFF-129".to_owned()),
            source: Some(MarkerSource::UserIntent),
            confidence: Some(0.9),
            evidence: Some("Implement KFF-129".to_owned()),
        }
    };
    repo::worklog::insert_events(&db, &[marker])
        .await
        .expect("the marker is stored");

    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let clients = Arc::new(FakeJobClients::new(
        format!("{}/graphql", server.uri()),
        no_backup(clock),
    ));
    let mut harness = Harness::start(db.clone(), None, settings, clients, secrets);

    harness.runner.train_on_history();
    let event = harness
        .wait_event("the history was trained on", |event| {
            event.job() == JobId::TrainOnHistory
        })
        .await;
    let Outcome::Ok { summary } = event.outcome() else {
        panic!("the training failed: {event:?}");
    };
    assert!(summary.contains("1 tickets named by markers"), "{summary}");
    // The startup ingestion may have fetched it first (it fetches what the
    // markers name too); either way it is cached before the estimation.
    assert!(
        summary.contains("1 not cached (1 fetched from Linear") || summary.contains("0 not cached"),
        "{summary}"
    );
    assert!(summary.contains("estimated"), "{summary}");

    // The fetched ticket is cached under the account, and the run is in
    // Activity (spec 06 §7).
    let fetched = repo::issues::get_by_identifier(&db, "KFF-129")
        .await
        .expect("the issue is readable")
        .expect("the ticket the marker named was fetched");
    assert_eq!(fetched.account_id, Some(account));
    let run = harness
        .wait_run("train-on-history", "finished", |run| !run.is_running())
        .await;
    assert_eq!(run.status, repo::jobs::OK);
    assert_eq!(run.trigger, "manual");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ingesting_fetches_the_tickets_the_markers_name() {
    let server = fake_linear_with_identifiers().await;
    let (db, settings) = database().await;
    let account =
        repo::accounts::create_linear(&db, "work", &format!("{}/graphql", server.uri()), now())
            .await
            .expect("the account is created")
            .id;
    let secrets = Arc::new(MemorySecrets::new());
    secrets
        .set(&secret::linear(account), "test-key")
        .await
        .expect("the key is stored");
    let marker = {
        use autosched_core::worklog::{EventKind, MarkerSource, WORK_EVENT_VERSION, WorkEvent};
        WorkEvent {
            v: WORK_EVENT_VERSION,
            id: "old-marker".to_owned(),
            kind: EventKind::Marker,
            ts: now() - TimeDelta::days(400),
            machine: "testmachine".to_owned(),
            session_id: "ses_old".to_owned(),
            parent_session_id: None,
            directory: Some("/home/remys/dev/kff".to_owned()),
            role: None,
            message_id: Some("msg_old".to_owned()),
            ticket: Some("KFF-129".to_owned()),
            source: Some(MarkerSource::UserIntent),
            confidence: Some(0.9),
            evidence: Some("Implement KFF-129".to_owned()),
        }
    };
    repo::worklog::insert_events(&db, &[marker])
        .await
        .expect("the marker is stored");

    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let clients = Arc::new(FakeJobClients::new(
        format!("{}/graphql", server.uri()),
        no_backup(clock),
    ));
    let harness = Harness::start(db.clone(), None, settings, clients, secrets);

    // A ticket worked on long ago is neither open nor mine any more: the
    // sync never cached it, so the ingestion fetches it (spec 05 §5).
    harness.runner.run_now(JobId::WorkReports);
    let run = harness
        .wait_run("work-reports", "finished", |run| {
            !run.is_running() && run.summary().is_some_and(|text| text.contains("fetched"))
        })
        .await;
    assert_eq!(run.status, repo::jobs::OK, "{run:?}");
    assert!(
        run.summary()
            .is_some_and(|text| text.contains("1 fetched from Linear")),
        "{run:?}"
    );
    repo::issues::get_by_identifier(&db, "KFF-129")
        .await
        .expect("the issue is readable")
        .expect("the ticket the marker named was fetched");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn training_on_the_history_without_an_account_fails_loudly() {
    let (db, settings) = database().await;
    let marker = {
        use autosched_core::worklog::{EventKind, MarkerSource, WORK_EVENT_VERSION, WorkEvent};
        WorkEvent {
            v: WORK_EVENT_VERSION,
            id: "history-marker".to_owned(),
            kind: EventKind::Marker,
            ts: now() - TimeDelta::days(30),
            machine: "testmachine".to_owned(),
            session_id: "ses_history".to_owned(),
            parent_session_id: None,
            directory: None,
            role: None,
            message_id: None,
            ticket: Some("KFF-129".to_owned()),
            source: Some(MarkerSource::UserIntent),
            confidence: Some(0.9),
            evidence: None,
        }
    };
    repo::worklog::insert_events(&db, &[marker])
        .await
        .expect("the marker is stored");

    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let secrets = Arc::new(MemorySecrets::new());
    secrets
        .set(secret::OPENROUTER, "test-key")
        .await
        .expect("the key is stored");
    let server = fake_linear(None).await;
    let mut harness = Harness::start(
        db,
        None,
        settings,
        clients_for(&server, no_backup(clock)),
        secrets,
    );

    harness.runner.train_on_history();
    let event = harness
        .wait_event("the training failed", |event| {
            event.job() == JobId::TrainOnHistory
        })
        .await;
    let Outcome::Failed { message, .. } = event.outcome() else {
        panic!("training without an account cannot work: {event:?}");
    };
    assert!(
        message.contains("no Linear account is enabled"),
        "{message}"
    );
    assert!(message.contains("Settings › Linear"), "{message}");
}

// ------------------------------------------- the estimation and the pages

/// Tickets the responsiveness corpus holds: enough that the cross-validation
/// and the fit of spec 06 §5 take seconds, which is what a page load has to
/// live through.
const SLOW_CORPUS: usize = 200;

/// Dimensions of the corpus embeddings: the per-fold PCA is the expensive part
/// of a fit, and its cost grows with the square of this.
const SLOW_EMBED_DIM: usize = 256;

/// What one page load may take while the estimation runs.
///
/// A page load of this corpus reads a few hundred rows and is served in
/// milliseconds; the budget is orders of magnitude above that, so it can only
/// be missed by a load that *waits* on the job.
const PAGE_DEADLINE: Duration = Duration::from_secs(3);

/// Store `count` completed tickets with the intervals that make them labels
/// (spec 06 §3).
///
/// The text of every ticket carries a word of the shared vocabulary and its
/// hours follow it, so the corpus has something to learn and its embeddings
/// are not degenerate.
async fn seed_labelled_corpus(db: &DatabaseConnection, count: usize) {
    const WORDS: [&str; 8] = [
        "validation",
        "export",
        "table",
        "pipeline",
        "deploy",
        "billing",
        "rewrite",
        "tooltip",
    ];
    let mut issues = Vec::with_capacity(count);
    let mut intervals = Vec::with_capacity(count);
    for index in 0..count {
        let identifier = format!("KFF-{}", 1000 + index);
        let word = WORDS[index % WORDS.len()];
        let hours = 0.5 + (index % 20) as f64 / 2.0;
        let start = now() - TimeDelta::hours(3 * index as i64 + 1);
        issues.push(autosched_db::row::IssueRow {
            id: format!("issue-{index}"),
            identifier: identifier.clone(),
            title: format!("{word} the {word} of the {word} page"),
            description: Some(format!(
                "The {word} of the {word} must work; the current {word} is broken. \
                 Reproduce the {word}, then fix the {word} of the {word}."
            )),
            url: format!("https://linear.app/autosched/issue/{identifier}"),
            team_key: "KFF".to_owned(),
            project_name: Some("Portal".to_owned()),
            state_name: "Done".to_owned(),
            state_id: Some("KFF-done".to_owned()),
            state_type: "completed".to_owned(),
            priority: 3,
            linear_estimate: None,
            due_date: None,
            labels_json: "[]".to_owned(),
            parent_id: None,
            sort_order: index as f64,
            sub_issue_sort_order: None,
            creator_id: None,
            assignee_id: None,
            created_at: now() - TimeDelta::days(30),
            updated_at: now() - TimeDelta::days(2),
            started_at: None,
            completed_at: Some(now() - TimeDelta::days(1)),
            canceled_at: None,
            archived_at: None,
            is_mine: true,
            account_id: None,
            raw_json: "{}".to_owned(),
            synced_at: now(),
        });
        intervals.push(autosched_core::worklog::WorkInterval {
            ticket: identifier,
            start,
            end: start + TimeDelta::minutes((hours * 60.0) as i64),
            session_id: format!("session-{index}"),
            machine: "testmachine".to_owned(),
        });
    }
    repo::issues::upsert_many(db, &issues)
        .await
        .expect("the corpus tickets");
    repo::worklog::replace_intervals(db, &intervals, now())
        .await
        .expect("the corpus intervals");
}

/// The Scheduling page (spec 08, "Scheduling tab") is served while a slow
/// estimation runs (spec 06 §6, spec 08 §Async): the cross-validation, the fit
/// and the predictions run on the blocking pool, so the async workers — and
/// with them sqlx, whose release of a pooled connection is a spawned task —
/// keep running.
///
/// A page load that *waits* on the job is what the user saw: `Failed to
/// acquire connection from pool: Connection pool timed out` on the Scheduling
/// page, because the one pooled connection was never given back while the
/// estimation held a worker in its fit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_load_is_served_while_a_slow_estimation_runs() {
    let server = fake_linear(None).await;
    let (db, mut settings) = database().await;
    // This machine has no work report: the ingestion job is not configured and
    // never runs, so the labels of the corpus stay what they are (spec 05, 12
    // §5: an unconfigured job does not run).
    settings.work_reports.machine_name = String::new();
    seed_labelled_corpus(&db, SLOW_CORPUS).await;

    let secrets = Arc::new(MemorySecrets::new());
    secrets
        .set(secret::OPENROUTER, "test-key")
        .await
        .expect("the key is stored");
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(now()));
    let clients = Arc::new(
        FakeJobClients::new(
            format!("{}/graphql", server.uri()),
            no_backup(Arc::clone(&clock)),
        )
        .with_estimation(
            Arc::new(autosched_estimate::FakeExtractor::new()),
            Arc::new(autosched_estimate::FakeEmbedder::with_dim(SLOW_EMBED_DIM)),
        ),
    );
    let mut harness = Harness::start(db, None, settings.clone(), clients, secrets);
    harness
        .wait_status("the job set", |status| !status.is_empty())
        .await;

    harness.runner.run_now(JobId::Estimates);
    harness
        .wait_run("estimates", "started", |run| run.is_running())
        .await;

    // Until the run is over, every page load must be served — and none of them
    // may wait for the job.
    let params = settings.default_strategy().expect("the strategy").params();
    let mut loads = 0usize;
    loop {
        let loaded = tokio::time::timeout(
            PAGE_DEADLINE,
            crate::data::scheduling(&harness.database, &settings, &params, now()),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the Scheduling page waited more than {PAGE_DEADLINE:?} on the estimation \
                 ({loads} loads served before)"
            )
        });
        loaded.expect("the Scheduling page loads");
        loads += 1;

        let finished = repo::jobs::latest(&harness.database, "estimates")
            .await
            .expect("the runs are readable")
            .is_some_and(|run| !run.is_running());
        if finished {
            break;
        }
    }

    let run = harness
        .wait_run("estimates", "finished", |run| !run.is_running())
        .await;
    assert_eq!(run.status, repo::jobs::OK, "{run:?}");
    let summary = run.summary_json.as_deref().unwrap_or_default();
    assert!(
        summary.contains("\"trained\":true"),
        "the corpus was cross-validated and fitted: {summary}"
    );
    assert!(
        loads > 1,
        "the page loads are served while the job runs: {loads}"
    );
    assert_eq!(
        repo::estimates::estimates(&harness.database)
            .await
            .expect("the estimates are readable")
            .len(),
        SLOW_CORPUS,
        "every ticket of the corpus is estimated"
    );
}
