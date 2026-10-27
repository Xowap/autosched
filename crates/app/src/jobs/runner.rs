//! The `JobRunner` (`docs/spec/12-application.md` §5).
//!
//! One task, one place, owns every background and manual job of the
//! application: it decides when a job is due, runs it — recording the run in
//! `job_run` first, so a run that never finishes stays visible — publishes the
//! job's status for the status panel and announces the data it changed so the
//! pages reload.
//!
//! It is *orchestration* (Command for the manual triggers, Observer for
//! `DataChanged`), not a second implementation of anything: each job body
//! calls the library crate that owns the work (`autosched-linear`,
//! `autosched-worklog`, `autosched-estimate`, `autosched-replicate`) and
//! reports one summary line back.
//!
//! Jobs are **rebuilt from the settings and the accounts** whenever those
//! change (spec 12 §2: "jobs restart with the new values; no restart of the
//! app"): a job that is not configured gets its row with the Settings section
//! that would fix it, and a job that becomes configured runs at once.
//!
//! Everything it needs — the database, the settings, the secrets, the clock,
//! the timer, the job clients — is injected by the composition root; there is
//! no global state and no environment read here.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use autosched_core::clock::Clock;
use autosched_db::repo::{accounts, jobs as runs};
use autosched_db::secrets::Secrets;
use autosched_db::settings::{Settings, secret};
use autosched_everhour::ExportPlan;
use autosched_linear::SyncMode;
use chrono::{DateTime, TimeDelta, Utc};
use futures::channel::oneshot;
use sea_orm::DatabaseConnection;
use tokio::sync::{broadcast, mpsc, watch};
use tracing::Instrument as _;

use crate::jobs::backup::{Backup, BackupSpec};
use crate::jobs::clients::{BackupSpecRef, JobClients};
use crate::jobs::diagnose::diagnose;
use crate::jobs::id::{JobId, Trigger};
use crate::jobs::status::{JobEvent, JobState, JobStatus, Outcome, StatusSnapshot};
use crate::jobs::timer::Timer;
use crate::services::{DataChanged, SettingsStore};
use crate::settings::SettingsSection;

/// How often Linear is synced (spec 12 §5).
pub const LINEAR_SYNC_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// How often the work reports are ingested (spec 12 §5).
pub const WORK_REPORTS_INTERVAL: Duration = Duration::from_secs(2 * 60);

/// How many job events the shell may fall behind by.
const EVENT_CAPACITY: usize = 64;

/// Whether the process was asked to reopen its database and start again, which
/// is what a restore ends with (spec 12 §2, spec 07 §Restore).
///
/// The composition root owns the process: it creates the flag, hands it to the
/// runner and reads it back when the window loop ends.
#[derive(Debug, Default)]
pub struct ReopenRequest {
    requested: AtomicBool,
}

impl ReopenRequest {
    /// A request that has not been made.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask for a reopen (a restore succeeded).
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
    }

    /// Whether a reopen was requested.
    pub fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }
}

/// Everything the runner needs from the composition root.
pub struct JobDeps {
    pub(crate) database: DatabaseConnection,
    /// The file the database lives in; `None` for an in-memory database (a
    /// test), which cannot be shipped.
    pub(crate) database_path: Option<PathBuf>,
    /// The user's home directory: `~` in the settings is expanded against it.
    pub(crate) home: PathBuf,
    /// The XDG data directory the work reports live under (spec 05 §1).
    pub(crate) data_dir: PathBuf,
    pub(crate) settings: Arc<SettingsStore>,
    pub(crate) secrets: Arc<dyn Secrets>,
    pub(crate) clock: Arc<dyn Clock>,
    /// What the runner announces: what a run changed (spec 12 §5).
    pub(crate) changes: broadcast::Sender<DataChanged>,
    /// The configuration generation: it moves whenever a settings section or
    /// an account is saved, which is when the job set has to be rebuilt
    /// (spec 12 §2: "jobs restart with the new values").
    ///
    /// A separate channel from `changes` on purpose: the runner announces on
    /// `changes`, so watching it would make every run rebuild the job set it
    /// is running.
    pub(crate) config: watch::Receiver<u64>,
    pub(crate) clients: Arc<dyn JobClients>,
    pub(crate) timer: Arc<dyn Timer>,
    pub(crate) reopen: Arc<ReopenRequest>,
}

/// The handle the shell and the composition root keep.
pub struct JobRunner {
    commands: mpsc::UnboundedSender<Command>,
    status: watch::Receiver<StatusSnapshot>,
    events: broadcast::Sender<JobEvent>,
}

/// Start the runner on `handle` and hand back its handle.
pub fn start(deps: JobDeps, handle: &tokio::runtime::Handle) -> Arc<JobRunner> {
    let (commands_tx, commands) = mpsc::unbounded_channel();
    let (status, status_rx) = watch::channel(StatusSnapshot::default());
    let (events, _) = broadcast::channel(EVENT_CAPACITY);
    let config = deps.config.clone();

    let runner = Runner {
        deps: Arc::new(deps),
        jobs: Vec::new(),
        status,
        events: events.clone(),
        commands,
        config,
        backup: None,
    };
    handle.spawn(runner.run());

    Arc::new(JobRunner {
        commands: commands_tx,
        status: status_rx,
        events,
    })
}

impl JobRunner {
    /// The status of every job, as the panel draws it.
    pub fn status(&self) -> watch::Receiver<StatusSnapshot> {
        self.status.clone()
    }

    /// Listen for finished runs (the shell raises the notifications of
    /// spec 12 §1 from these).
    pub fn subscribe(&self) -> broadcast::Receiver<JobEvent> {
        self.events.subscribe()
    }

    /// **Sync now** (spec 12 §1): every Linear account and the work reports.
    pub fn sync_now(&self) {
        self.send(Command::RunNow {
            jobs: None,
            trigger: Trigger::Manual,
        });
    }

    /// **Export N days to Everhour** (spec 11 §3b): post `plan` now.
    ///
    /// The preview window asks for the run through the same path as every
    /// other manual job, so the export appears in Activity with its summary
    /// (spec 12 §1, §5).
    pub fn export(&self, plan: ExportPlan) {
        self.send(Command::Export { plan });
    }

    /// Run one job now — **Back up now** (spec 12 §2).
    pub fn run_now(&self, job: JobId) {
        self.send(Command::RunNow {
            jobs: Some(vec![job]),
            trigger: Trigger::Manual,
        });
    }

    /// **Restore…** (spec 12 §2): restore `generation` (the newest when
    /// `None`) over the current database and ask for a reopen.
    pub fn restore(&self, generation: Option<String>) {
        self.send(Command::Restore { generation });
    }

    /// The generations the bucket holds, newest first (the **Restore…**
    /// dialog's list).
    pub fn generations(&self) -> oneshot::Receiver<Result<Vec<String>>> {
        let (reply, answer) = oneshot::channel();
        self.send(Command::Generations { reply });
        answer
    }

    /// Rebuild the job set now (a settings change already does this).
    pub fn reconcile(&self) {
        self.send(Command::Reconcile);
    }

    /// Send a command, tolerating a runner that is already gone (the process
    /// is shutting down).
    fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            tracing::warn!("the job runner is not running any more");
        }
    }
}

/// What the shell asks the runner to do.
enum Command {
    /// Run the named jobs now, or — when `jobs` is `None` — what **Sync now**
    /// covers.
    RunNow {
        jobs: Option<Vec<JobId>>,
        trigger: Trigger,
    },
    /// Post the days of `plan` to Everhour (spec 11 §3).
    Export { plan: ExportPlan },
    /// Restore a generation.
    Restore { generation: Option<String> },
    /// The generations of the bucket.
    Generations {
        reply: oneshot::Sender<Result<Vec<String>>>,
    },
    /// Rebuild the job set.
    Reconcile,
}

/// One job the runner knows.
struct Job {
    id: JobId,
    /// The name the status panel shows.
    label: String,
    /// The Settings section that configures it, when it is not configured and
    /// therefore does not run (spec 12 §1).
    unconfigured: Option<SettingsSection>,
    /// Its interval; `None` for the jobs nothing schedules periodically
    /// (estimates run after a changed sync, the backup shipper runs on its
    /// own, a restore is asked for).
    interval: Option<Duration>,
    /// When it is next due; `None` when nothing scheduled it.
    next_due: Option<DateTime<Utc>>,
    /// What its body needs.
    kind: Kind,
    /// What the panel shows.
    state: JobState,
    /// The trigger of a run that was asked for, if one was (`Sync now`).
    requested: Option<Trigger>,
}

/// The body of a job.
#[derive(Clone)]
enum Kind {
    /// Sync one account (spec 02, spec 13).
    LinearSync { account_id: i32 },
    /// Ingest this machine's work reports and every remote one (spec 05 §5).
    WorkReports,
    /// The estimation pipeline (spec 06 §6).
    Estimates,
    /// Ship what is pending (spec 07).
    Backup,
    /// Restore a generation (manual only).
    Restore { generation: Option<String> },
    /// Post the days of `plan` to Everhour (manual only, spec 11 §3).
    EverhourExport { plan: ExportPlan },
}

/// What one job body reports: the line Activity shows, plus the facts the
/// health cards read.
struct Report {
    text: String,
    facts: serde_json::Map<String, serde_json::Value>,
}

impl Report {
    /// A report whose summary line is `text`.
    fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            facts: serde_json::Map::new(),
        }
    }

    /// Add a structured fact for the health cards.
    fn fact(mut self, key: &str, value: serde_json::Value) -> Self {
        self.facts.insert(key.to_owned(), value);
        self
    }

    /// A fact, when it is there.
    fn get(&self, key: &str) -> Option<&serde_json::Value> {
        self.facts.get(key)
    }

    /// `summary_json`: the line, plus the facts.
    fn json(&self) -> String {
        let mut map = self.facts.clone();
        map.insert(
            "text".to_owned(),
            serde_json::Value::String(self.text.clone()),
        );
        serde_json::Value::Object(map).to_string()
    }
}

/// The work of one job: the library call, plus the summary of what it did.
///
/// These run on [`JobDeps`] alone, so the future they produce does not borrow
/// the runner task — which is what lets the task be spawned.
impl JobDeps {
    /// The body of one job: the library call, plus the summary of what it did.
    async fn execute(
        &self,
        kind: Kind,
        backup: Option<Arc<dyn Backup>>,
        now: DateTime<Utc>,
    ) -> Result<Report> {
        match kind {
            Kind::LinearSync { account_id } => self.sync_account(account_id, now).await,
            Kind::WorkReports => self.ingest_work_reports(now).await,
            Kind::Estimates => self.estimate(now).await,
            Kind::Backup => self.back_up_now(backup).await,
            Kind::EverhourExport { plan } => self.export_to_everhour(&plan).await,
            Kind::Restore { generation } => self.restore(generation, backup).await,
        }
    }

    /// Sync one Linear account (spec 02, spec 13).
    async fn sync_account(&self, account_id: i32, now: DateTime<Utc>) -> Result<Report> {
        let database = &self.database;
        // The account is re-read: it may have been renamed, re-pointed at
        // another endpoint, or removed since the runner last looked.
        let account = accounts::linear_by_id(database, account_id)
            .await
            .with_context(|| format!("the Linear account {account_id} of this sync"))?;
        let api_key = self.secret(&secret::linear(account_id)).await?;
        let client = self.clients.linear(&account.base_url, &api_key)?;

        let report =
            autosched_linear::sync(database, &client, account_id, SyncMode::Incremental, now)
                .await
                .with_context(|| format!("Linear sync of {}", account.name))?;

        Ok(Report::new(format!(
            "synced {} issues, {} relations",
            report.issues, report.relations
        ))
        .fact("issues", serde_json::json!(report.issues))
        .fact("relations", serde_json::json!(report.relations))
        .fact("account", serde_json::json!(account.name)))
    }

    /// Ingest the work reports of this machine and of every remote one
    /// (spec 05 §5).
    async fn ingest_work_reports(&self, now: DateTime<Utc>) -> Result<Report> {
        let database = &self.database;
        let settings = self.settings.current();
        let tuning = settings
            .interval_tuning(&self.home)
            .context("the work-report tuning")?;
        let machine = settings.work_reports.machine_name.trim().to_owned();
        let root = autosched_worklog::work_reports_root(&self.data_dir, &machine);

        // A machine that has never written a report has no directory at all
        // (the plugin creates it, spec 05 §1): that is "nothing to ingest
        // yet", not a failure — the job would otherwise fail every two
        // minutes on a fresh install. A root that exists but cannot be read is
        // still an error, and comes back from `ingest_local`.
        let mut events = 0;
        let mut invalid = 0;
        let mut machines = 0;
        if root.is_dir() {
            let local = autosched_worklog::ingest_local(database, &root, now)
                .await
                .with_context(|| format!("ingesting {}", root.display()))?;
            events = local.events;
            invalid = local.invalid;
            machines = 1;
        }
        let mut failed = 0;
        for remote in &settings.work_reports.remote {
            let shell = autosched_worklog::SshShell::for_remote(remote);
            let summary = autosched_worklog::ingest_remote(database, &shell, remote, now)
                .await
                .with_context(|| format!("ingesting {} over ssh", remote.name))?;
            events += summary.events;
            invalid += summary.invalid;
            machines += 1;
            failed += summary.failures.len();
        }

        let intervals = autosched_worklog::recompute_intervals(database, tuning, now)
            .await
            .context("recomputing the work intervals")?;

        let mut text = match (machines, events) {
            (0, 0) => "no work reports to ingest yet".to_owned(),
            _ => format!("ingested {events} events from {machines} machines"),
        };
        if failed > 0 {
            text.push_str(&format!(", {failed} remote failed"));
        }
        if invalid > 0 {
            text.push_str(&format!(", {invalid} invalid lines"));
        }
        Ok(Report::new(text)
            .fact("events", serde_json::json!(events))
            .fact("machines", serde_json::json!(machines))
            .fact("invalid", serde_json::json!(invalid))
            .fact("remote_failures", serde_json::json!(failed))
            .fact("intervals", serde_json::json!(intervals.intervals)))
    }

    /// Run the estimation pipeline (spec 06 §6).
    async fn estimate(&self, now: DateTime<Utc>) -> Result<Report> {
        let settings = self.settings.current();
        let found = self.secret(secret::OPENROUTER).await?;
        let estimation = self.clients.estimation(
            &settings.estimation.base_url,
            &found,
            &settings.estimation.chat_model,
            &settings.estimation.embedding_model,
        )?;
        let report = autosched_estimate::run(
            &self.database,
            estimation.extractor.as_ref(),
            estimation.embedder.as_ref(),
            autosched_estimate::RunOptions::new()
                .with_max_calls(settings.estimation.max_calls_per_run),
            now,
        )
        .await
        .context("the estimation run")?;

        let calls = report.chat_calls + report.embedding_calls;
        let cached = report.chat_calls_cached + report.embeddings_cached;
        let metrics = report
            .metrics
            .metrics(report.method.unwrap_or(report.metrics.selected));
        let text = format!(
            "estimated {} issues ({} calls, {} cached), model {}",
            report.predicted,
            calls,
            cached,
            report.method.unwrap_or(report.metrics.selected).name()
        );
        let mut out = Report::new(text)
            .fact("chat_calls", serde_json::json!(report.chat_calls))
            .fact(
                "chat_calls_cached",
                serde_json::json!(report.chat_calls_cached),
            )
            .fact("embedding_calls", serde_json::json!(report.embedding_calls))
            .fact(
                "embeddings_cached",
                serde_json::json!(report.embeddings_cached),
            )
            .fact("predicted", serde_json::json!(report.predicted))
            .fact(
                "predictions_cached",
                serde_json::json!(report.predictions_cached),
            )
            .fact("trained", serde_json::json!(report.trained))
            .fact("n_samples", serde_json::json!(report.metrics.n))
            .fact("model_version", serde_json::json!(report.model_version))
            .fact("method", serde_json::json!(report.method.map(|m| m.name())));
        if let Some(metrics) = metrics {
            out = out
                .fact("mae_ln", serde_json::json!(metrics.mae_ln))
                .fact("median_ape", serde_json::json!(metrics.median_ape));
        }
        Ok(out)
    }

    /// Ship what is pending — **Back up now** (spec 12 §2, spec 07).
    async fn back_up_now(&self, backup: Option<Arc<dyn Backup>>) -> Result<Report> {
        let backup = backup.ok_or_else(|| anyhow!("the WAL shipper is not running"))?;
        let status = backup.ship_now().await?;
        Ok(Report::new(format!(
            "shipped generation {}",
            status.generation.as_deref().unwrap_or("(starting)")
        ))
        .fact("generation", serde_json::json!(status.generation)))
    }

    /// Post the days of `plan` to Everhour (spec 11 §3 step 4).
    ///
    /// Every enabled account the plan names gets a client, built from its
    /// endpoint and the API key of its keyring entry; the user each record
    /// belongs to is the one the account detected (spec 13).
    async fn export_to_everhour(&self, plan: &ExportPlan) -> Result<Report> {
        let accounts = accounts::everhour(&self.database)
            .await
            .context("the Everhour accounts of the export")?;

        let mut posters = Vec::new();
        for account in accounts.iter().filter(|account| account.enabled) {
            if !plan
                .accounts
                .iter()
                .any(|plan_account| plan_account.account_id == account.id)
            {
                continue;
            }
            let api_key = self.secret(&secret::everhour(account.id)).await?;
            posters.push(autosched_everhour::Poster {
                account_id: account.id,
                api: self.clients.everhour(&account.base_url, &api_key)?,
            });
        }

        let applied = autosched_everhour::apply(plan, &posters)
            .await
            .context("posting the export to Everhour")?;

        Ok(Report::new(format!(
            "exported {} to {}, {} entries",
            days_text(applied.days),
            accounts_text(applied.accounts),
            applied.entries
        ))
        .fact("days", serde_json::json!(applied.days))
        .fact("entries", serde_json::json!(applied.entries))
        .fact("accounts", serde_json::json!(applied.accounts))
        .fact("minutes", serde_json::json!(applied.seconds / 60)))
    }

    /// Restore one generation over the current database and ask the process to
    /// reopen it (spec 12 §2).
    async fn restore(
        &self,
        generation: Option<String>,
        backup: Option<Arc<dyn Backup>>,
    ) -> Result<Report> {
        let backup = backup.ok_or_else(|| anyhow!("the WAL shipper is not running"))?;
        let report = backup.restore(generation).await?;
        // The database in use is now the restored one: the file was replaced
        // under it, so the process has to open it again (spec 12 §2: "reopens").
        self.reopen.request();
        Ok(Report::new(format!(
            "restored generation {} into {}",
            report.generation,
            report.path.display()
        ))
        .fact("generation", serde_json::json!(report.generation))
        .fact("wal_objects", serde_json::json!(report.wal_objects)))
    }

    /// The state a job starts in, from what its runs did before.
    async fn history_state(&self, id: JobId) -> JobState {
        let key = id.key();
        let database = &self.database;
        let last = match runs::latest(database, &key).await {
            Ok(last) => last,
            Err(error) => {
                tracing::warn!(%error, %key, "cannot read the last run");
                None
            }
        };
        let last_ok = match runs::latest_ok(database, &key).await {
            Ok(last_ok) => last_ok,
            Err(error) => {
                tracing::warn!(%error, %key, "cannot read the last successful run");
                None
            }
        };

        match last {
            Some(run) if run.status == runs::ERROR => JobState::Failing {
                since: run.finished_at.unwrap_or(run.started_at),
                message: run
                    .error_chain
                    .as_deref()
                    .map(one_line)
                    .unwrap_or_else(|| "the last run failed".to_owned()),
            },
            _ => JobState::Idle {
                last_ok_at: last_ok.and_then(|run| run.finished_at),
            },
        }
    }

    /// The backup configuration, when it is complete: the settings, the two
    /// keys, and a database file to ship.
    ///
    /// The second value is the Settings section that would fix it, when it is
    /// not complete.
    async fn backup_spec(
        &self,
        settings: &Settings,
    ) -> (Option<BackupSpec>, Option<SettingsSection>) {
        if !settings.backup.enabled {
            return (None, Some(SettingsSection::Backup));
        }
        if self.database_path.is_none() {
            // An in-memory database (a test) has no WAL to ship.
            return (None, Some(SettingsSection::Backup));
        }
        let access = self.secrets.get(secret::BACKUP_ACCESS_KEY).await;
        let secret_key = self.secrets.get(secret::BACKUP_SECRET_KEY).await;
        match (access, secret_key) {
            (Ok(Some(access)), Ok(Some(secret_key))) => (
                Some(BackupSpec::new(settings.backup.clone(), access, secret_key)),
                None,
            ),
            (Ok(_), Ok(_)) => (None, Some(SettingsSection::Backup)),
            (Err(error), _) | (_, Err(error)) => {
                tracing::warn!(%error, "cannot read the backup credentials");
                (None, Some(SettingsSection::Backup))
            }
        }
    }

    /// The secret `name`, or a failure naming the missing one (spec 12 §4: a
    /// job whose settings are incomplete never runs half-way).
    async fn secret(&self, name: &str) -> Result<String> {
        self.secrets
            .get(name)
            .await
            .with_context(|| format!("reading the secret {name}"))?
            .ok_or_else(|| anyhow!("no secret is stored under {name}"))
    }
}

/// The runner task.
struct Runner {
    deps: Arc<JobDeps>,
    jobs: Vec<Job>,
    status: watch::Sender<StatusSnapshot>,
    events: broadcast::Sender<JobEvent>,
    commands: mpsc::UnboundedReceiver<Command>,
    /// The configuration generation, watched for changes.
    config: watch::Receiver<u64>,
    /// The running shipper, with the spec it was built from and its status.
    backup: Option<RunningBackup>,
}

/// The WAL shipper the backup job is attached to.
struct RunningBackup {
    spec: BackupSpec,
    port: Arc<dyn Backup>,
    status: watch::Receiver<autosched_replicate::Status>,
}

/// What woke the runner up.
enum Woken {
    /// A command from the shell (or a closed command channel).
    Command(Option<Command>),
    /// The configuration moved (or the sender is gone).
    Config(bool),
    /// The shipper's status moved (`None`: it stopped).
    Backup(Option<autosched_replicate::Status>),
    /// The timer: a job may be due.
    Timer,
}

impl Runner {
    /// Record the runs of a previous process and keep the job set in step,
    /// then run what is due until the process ends.
    async fn run(mut self) {
        let now = self.deps.clock.now();
        match runs::abandon_running(&self.deps.database, now).await {
            Ok(closed) if !closed.is_empty() => {
                tracing::warn!(runs = ?closed, "closed the runs of a previous process")
            }
            Ok(_) => {}
            Err(error) => tracing::error!(%error, "cannot close the runs of a previous process"),
        }

        self.reconcile(Trigger::Startup).await;

        loop {
            let delay = self.next_delay();
            let timer = Arc::clone(&self.deps.timer);
            let woken = {
                // The three sources are distinct fields, so the `select!` can
                // borrow them at once.
                let commands = &mut self.commands;
                let config = &mut self.config;
                let backup = &mut self.backup;
                tokio::select! {
                    biased;
                    command = commands.recv() => Woken::Command(command),
                    moved = config.changed() => Woken::Config(moved.is_ok()),
                    status = next_backup_status(backup) => Woken::Backup(status),
                    () = timer.wait(delay) => Woken::Timer,
                }
            };

            match woken {
                Woken::Command(Some(Command::RunNow { jobs, trigger })) => {
                    self.request(jobs, trigger);
                }
                Woken::Command(Some(Command::Export { plan })) => {
                    self.request_export(plan);
                }
                Woken::Command(Some(Command::Restore { generation })) => {
                    self.request_restore(generation);
                }
                Woken::Command(Some(Command::Generations { reply })) => {
                    let _ = reply.send(generations_of(self.shipper()).await);
                }
                Woken::Command(Some(Command::Reconcile)) => {
                    self.reconcile(Trigger::Settings).await;
                }
                // The channel's sender lives in the `JobRunner` handle, which
                // the process keeps: its end means the process is ending.
                Woken::Command(None) => break,
                // An account or a settings section changed the job set
                // (spec 12 §2: applied live).
                Woken::Config(true) => self.reconcile(Trigger::Settings).await,
                Woken::Config(false) => break,
                Woken::Backup(status) => self.apply_backup_status(status),
                Woken::Timer => {}
            }

            self.run_due().await;
        }
    }

    /// The running shipper, when there is one.
    fn shipper(&self) -> Option<Arc<dyn Backup>> {
        self.backup
            .as_ref()
            .map(|running| Arc::clone(&running.port))
    }

    /// How long until the next job is due.
    fn next_delay(&self) -> Option<Duration> {
        let now = self.deps.clock.now();
        self.jobs
            .iter()
            .filter(|job| job.unconfigured.is_none())
            .filter_map(|job| job.next_due)
            .map(|due| (due - now).to_std().unwrap_or(Duration::ZERO))
            .min()
    }

    /// Run every job that is due, in registry order, one after the other.
    async fn run_due(&mut self) {
        let now = self.deps.clock.now();
        let due: Vec<usize> = self
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| job.unconfigured.is_none())
            .filter(|(_, job)| job.next_due.is_some_and(|due| due <= now))
            .map(|(index, _)| index)
            .collect();

        for index in due {
            let trigger = self.jobs[index]
                .requested
                .take()
                .unwrap_or(Trigger::Schedule);
            self.run_job(index, trigger).await;
            let interval = self.jobs[index].interval;
            let now = self.deps.clock.now();
            self.jobs[index].next_due = interval.and_then(|interval| {
                TimeDelta::from_std(interval)
                    .ok()
                    .map(|interval| now + interval)
            });
        }
    }

    /// Run one job: record it, run its body, record how it went, tell the
    /// shell.
    async fn run_job(&mut self, index: usize, trigger: Trigger) {
        let id = self.jobs[index].id;
        let key = id.key();
        let kind = self.jobs[index].kind.clone();
        let database = self.deps.database.clone();
        let started = self.deps.clock.now();

        let run_id = match runs::start(&database, &key, trigger.key(), started).await {
            Ok(run_id) => run_id,
            Err(error) => {
                // A run that cannot be recorded must not run: Activity would
                // silently not know about it.
                tracing::error!(%error, job = %key, "cannot record the run; it is not started");
                self.set_state(
                    index,
                    JobState::Failing {
                        since: started,
                        message: format!("cannot record the run: {error}"),
                    },
                );
                return;
            }
        };

        self.set_state(index, JobState::Running { since: started });

        // The span carries the run id: every line the body logs while it runs
        // is filed under this run in Activity (spec 12 §3).
        let span = tracing::info_span!(
            "job",
            job_run_id = run_id,
            job = %key,
            trigger = trigger.key()
        );
        // The body runs on the shared dependencies, never on `&mut self`:
        // that keeps the future `Send`, and the body cannot see the registry
        // it is being run from.
        let deps = Arc::clone(&self.deps);
        let outcome = deps
            .execute(kind, self.shipper(), started)
            .instrument(span)
            .await;
        let finished = self.deps.clock.now();

        match outcome {
            Ok(report) => {
                tracing::info!(job = %key, summary = %report.text, "the run finished");
                if let Err(error) =
                    runs::finish_ok(&database, run_id, finished, Some(&report.json())).await
                {
                    tracing::error!(%error, run = run_id, "cannot complete the run");
                }
                self.set_state(
                    index,
                    JobState::Idle {
                        last_ok_at: Some(finished),
                    },
                );
                self.announce(id, &report);
                let _ = self.events.send(JobEvent::new(
                    run_id,
                    id,
                    Outcome::Ok {
                        summary: report.text.clone(),
                    },
                ));
            }
            Err(error) => {
                let chain = error_chain(&error);
                // One line for the notification: the operation that failed and
                // the cause, never the multi-line chain (spec 12 §1, §4).
                let message = one_line(&format!("{error:#}"));
                let hint = diagnose(&error).map(|hint| hint.message().to_owned());
                tracing::error!(job = %key, error = %chain, "the run failed");
                // The hint of spec 12 §4 is what Activity shows next to the
                // chain, so it is stored with the run.
                let hint_json = hint
                    .as_ref()
                    .map(|hint| serde_json::json!({ "hint": hint }).to_string());
                if let Err(failure) =
                    runs::finish_error(&database, run_id, finished, &chain, hint_json.as_deref())
                        .await
                {
                    tracing::error!(%failure, run = run_id, "cannot complete the run");
                }
                self.set_state(
                    index,
                    JobState::Failing {
                        since: finished,
                        message: message.clone(),
                    },
                );
                let _ =
                    self.events
                        .send(JobEvent::new(run_id, id, Outcome::Failed { message, hint }));
            }
        }

        if let Err(error) = runs::prune(&database, runs::KEEP).await {
            tracing::warn!(%error, "cannot prune the runs");
        }
    }

    /// Announce what a successful run changed, and what it makes due.
    fn announce(&mut self, id: JobId, report: &Report) {
        let changed_issues = report
            .get("issues")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
            > 0;
        match id {
            JobId::LinearSync { .. } => {
                self.deps.changes.send(DataChanged::Sync).ok();
                if changed_issues {
                    self.deps.changes.send(DataChanged::Issues).ok();
                    // Spec 06 §6: the estimation runs after a sync that
                    // changed issues.
                    if let Some(index) = self.jobs.iter().position(|job| job.id == JobId::Estimates)
                        && self.jobs[index].unconfigured.is_none()
                    {
                        self.jobs[index].next_due = Some(self.deps.clock.now());
                        self.jobs[index].requested = Some(Trigger::Schedule);
                    }
                }
            }
            JobId::WorkReports => {
                self.deps.changes.send(DataChanged::Work).ok();
            }
            JobId::Estimates => {
                self.deps.changes.send(DataChanged::Estimates).ok();
            }
            JobId::Backup | JobId::Restore => {
                self.deps.changes.send(DataChanged::Replication).ok();
            }
            // What an export changed lives in Everhour, not in this database:
            // the preview reloads on the run's own event (spec 11 §3b), and
            // Activity records the run like any other.
            JobId::EverhourExport => {}
        }
    }

    /// Ask for the jobs of `jobs` (`None`: what **Sync now** covers) to run
    /// now.
    fn request(&mut self, jobs: Option<Vec<JobId>>, trigger: Trigger) {
        let now = self.deps.clock.now();
        let ids = match jobs {
            Some(ids) => ids,
            None => self.what_sync_now_runs(),
        };
        for id in ids {
            let Some(index) = self.jobs.iter().position(|job| job.id == id) else {
                continue;
            };
            if self.jobs[index].unconfigured.is_some() {
                continue;
            }
            self.jobs[index].next_due = Some(now);
            self.jobs[index].requested = Some(trigger);
        }
    }

    /// What **Sync now** runs (spec 12 §1): every Linear account's sync, then
    /// the work reports, in registry order.
    fn what_sync_now_runs(&self) -> Vec<JobId> {
        self.jobs
            .iter()
            .map(|job| job.id)
            .filter(|id| id.covered_by_sync_now())
            .collect()
    }

    /// Ask for an export of `plan` (spec 11 §3b).
    fn request_export(&mut self, plan: ExportPlan) {
        let Some(index) = self
            .jobs
            .iter()
            .position(|job| job.id == JobId::EverhourExport)
        else {
            tracing::error!("no Everhour account is configured: the export cannot run");
            return;
        };
        if self.jobs[index].unconfigured.is_some() {
            tracing::error!("the Everhour account has no API key: the export cannot run");
            return;
        }
        self.jobs[index].kind = Kind::EverhourExport { plan };
        self.jobs[index].next_due = Some(self.deps.clock.now());
        self.jobs[index].requested = Some(Trigger::Manual);
    }

    /// Ask for a restore.
    fn request_restore(&mut self, generation: Option<String>) {
        let Some(index) = self.jobs.iter().position(|job| job.id == JobId::Restore) else {
            return;
        };
        if self.jobs[index].unconfigured.is_some() {
            return;
        }
        self.jobs[index].kind = Kind::Restore { generation };
        self.jobs[index].next_due = Some(self.deps.clock.now());
        self.jobs[index].requested = Some(Trigger::Manual);
    }

    /// The status the shipper reports, once it moves.
    fn apply_backup_status(&mut self, status: Option<autosched_replicate::Status>) {
        let Some(status) = status else {
            // The shipper stopped: nothing more to report from it.
            self.backup = None;
            return;
        };
        let Some(index) = self.jobs.iter().position(|job| job.id == JobId::Backup) else {
            return;
        };
        if self.jobs[index].unconfigured.is_some() {
            return;
        }
        let state = match (&status.last_error, status.last_shipped_at) {
            (Some(error), _) => JobState::Failing {
                since: self.deps.clock.now(),
                message: error.clone(),
            },
            (None, Some(at)) => JobState::Idle {
                last_ok_at: Some(at),
            },
            // A cycle that has not reported yet says nothing.
            (None, None) => return,
        };
        self.set_state(index, state);
    }

    /// Set a job's state and publish the snapshot.
    fn set_state(&mut self, index: usize, state: JobState) {
        self.jobs[index].state = state;
        self.publish();
    }

    /// Hand the whole snapshot to whoever draws the panel.
    fn publish(&self) {
        let rows = self
            .jobs
            .iter()
            .filter(|job| job.id.has_status_row())
            .map(|job| JobStatus::new(job.id, job.label.clone(), job.state.clone()))
            .collect();
        self.status.send_replace(StatusSnapshot::new(rows));
    }

    /// Rebuild the job set from the settings and the accounts (spec 12 §2:
    /// applied live).
    async fn reconcile(&mut self, trigger: Trigger) {
        let now = self.deps.clock.now();
        let deps = Arc::clone(&self.deps);
        let settings = deps.settings.current();
        let database = deps.database.clone();

        let accounts = match accounts::linear(&database).await {
            Ok(accounts) => accounts,
            Err(error) => {
                tracing::error!(%error, "cannot read the Linear accounts; the job set is unchanged");
                return;
            }
        };

        let mut desired: Vec<Job> = Vec::new();

        for account in accounts.iter().filter(|account| account.enabled) {
            let id = JobId::LinearSync {
                account_id: account.id,
            };
            let api_key = deps.secrets.get(&secret::linear(account.id)).await;
            let configured = match api_key {
                Ok(Some(_)) => None,
                // A keyring that cannot be read is not "not configured": the
                // job reports the failure when it runs.
                Ok(None) => Some(SettingsSection::Linear),
                Err(error) => {
                    tracing::warn!(%error, account = account.id, "cannot read the account's API key");
                    None
                }
            };
            desired.push(Job {
                id,
                label: id.label(Some(&account.name)),
                unconfigured: configured,
                interval: Some(LINEAR_SYNC_INTERVAL),
                next_due: None,
                kind: Kind::LinearSync {
                    account_id: account.id,
                },
                state: JobState::Idle { last_ok_at: None },
                requested: None,
            });
        }

        desired.push(Job {
            id: JobId::WorkReports,
            label: JobId::WorkReports.label(None),
            // Without a machine name there is no report directory to read
            // (spec 06 §Configuration: the name is this machine's).
            unconfigured: settings
                .work_reports
                .machine_name
                .trim()
                .is_empty()
                .then_some(SettingsSection::WorkReports),
            interval: Some(WORK_REPORTS_INTERVAL),
            next_due: None,
            kind: Kind::WorkReports,
            state: JobState::Idle { last_ok_at: None },
            requested: None,
        });

        let openrouter = deps.secrets.get(secret::OPENROUTER).await;
        let estimates_configured = match openrouter {
            Ok(Some(_)) => None,
            Ok(None) => Some(SettingsSection::Estimation),
            Err(error) => {
                tracing::warn!(%error, "cannot read the OpenRouter key");
                None
            }
        };
        desired.push(Job {
            id: JobId::Estimates,
            label: JobId::Estimates.label(None),
            unconfigured: estimates_configured,
            // Nothing schedules the estimation: a sync that changed issues
            // does (spec 06 §6).
            interval: None,
            next_due: None,
            kind: Kind::Estimates,
            state: JobState::Idle { last_ok_at: None },
            requested: None,
        });

        // The Everhour export is a manual job, but spec 12 §1 gives it a status
        // row while an Everhour account is configured: without one there is
        // nothing to export and no row to explain it.
        let everhour = accounts::everhour(&database).await;
        let everhour = match everhour {
            Ok(accounts) => accounts,
            Err(error) => {
                tracing::error!(%error, "cannot read the Everhour accounts; the job set is unchanged");
                return;
            }
        };
        let enabled: Vec<_> = everhour.iter().filter(|account| account.enabled).collect();
        if !enabled.is_empty() {
            let mut configured = None;
            for account in &enabled {
                match deps.secrets.get(&secret::everhour(account.id)).await {
                    Ok(Some(_)) => {}
                    // A keyring that cannot be read is not "not configured":
                    // the run reports the failure when it happens.
                    Err(error) => {
                        tracing::warn!(%error, account = account.id, "cannot read the account's API key");
                    }
                    Ok(None) => {
                        configured = Some(SettingsSection::Everhour);
                    }
                }
            }
            desired.push(Job {
                id: JobId::EverhourExport,
                label: JobId::EverhourExport.label(None),
                unconfigured: configured,
                // Nothing schedules it: the preview posts a plan when the user
                // asks for it (spec 11 §3b).
                interval: None,
                next_due: None,
                kind: Kind::EverhourExport {
                    plan: ExportPlan::default(),
                },
                state: JobState::Idle { last_ok_at: None },
                requested: None,
            });
        }

        let (backup_spec, backup_unconfigured) = deps.backup_spec(&settings).await;
        desired.push(Job {
            id: JobId::Backup,
            label: JobId::Backup.label(None),
            unconfigured: backup_unconfigured,
            interval: None,
            next_due: None,
            kind: Kind::Backup,
            state: JobState::Idle { last_ok_at: None },
            requested: None,
        });
        desired.push(Job {
            id: JobId::Restore,
            label: JobId::Restore.label(None),
            unconfigured: backup_unconfigured,
            interval: None,
            next_due: None,
            kind: Kind::Restore { generation: None },
            state: JobState::Idle { last_ok_at: None },
            requested: None,
        });

        // Keep what the old set knows: the schedule, the state, the generation
        // a restore was asked for.
        let previous = std::mem::take(&mut self.jobs);
        for mut job in desired {
            let old = previous.iter().find(|old| old.id == job.id);
            match old {
                Some(old) => {
                    job.next_due = old.next_due;
                    job.requested = old.requested;
                    job.state = match job.unconfigured {
                        Some(section) => JobState::NotConfigured { section },
                        None => match old.unconfigured {
                            // It just became configured: it runs now.
                            Some(_) => {
                                job.next_due = Some(now);
                                job.requested = Some(trigger);
                                deps.history_state(job.id).await
                            }
                            None => old.state.clone(),
                        },
                    };
                    // A restore asked for keeps the generation it was asked
                    // for until it runs.
                    if let Kind::Restore { generation } = &mut job.kind
                        && let Kind::Restore { generation: asked } = &old.kind
                    {
                        *generation = asked.clone();
                    }
                }
                None => {
                    job.state = match job.unconfigured {
                        Some(section) => JobState::NotConfigured { section },
                        None => {
                            // A job the runner has not seen before (a fresh
                            // process) starts on its own schedule now. The
                            // jobs nothing schedules periodically — the
                            // estimation (after a sync that changed issues,
                            // spec 06 §6) and the backup shipper (continuous,
                            // spec 07) — are not given a run here.
                            if job.interval.is_some() {
                                job.next_due = Some(now);
                                job.requested = Some(trigger);
                            }
                            deps.history_state(job.id).await
                        }
                    };
                }
            }
            self.jobs.push(job);
        }

        self.attach_backup(backup_spec).await;
        self.publish();
    }

    /// Start, keep or stop the shipper, so it matches the configuration.
    async fn attach_backup(&mut self, spec: Option<BackupSpec>) {
        match (&self.backup, spec) {
            // Already shipping this configuration.
            (Some(running), Some(spec)) if running.spec == spec => {}
            (_, None) => {
                if let Some(running) = self.backup.take() {
                    running.port.stop().await;
                }
            }
            (_, Some(spec)) => {
                if let Some(running) = self.backup.take() {
                    running.port.stop().await;
                }
                let Some(database_path) = self.deps.database_path.clone() else {
                    return;
                };
                let request = BackupSpecRef {
                    spec: &spec,
                    database_path: &database_path,
                    database: &self.deps.database,
                    clock: Arc::clone(&self.deps.clock),
                };
                match self.deps.clients.backup(&request) {
                    Ok(port) => match port.start().await {
                        Ok(status) => {
                            self.backup = Some(RunningBackup { spec, port, status });
                        }
                        Err(error) => {
                            tracing::error!(%error, "cannot start the WAL shipper");
                        }
                    },
                    Err(error) => {
                        tracing::error!(%error, "cannot build the WAL shipper");
                    }
                }
            }
        }
    }
}

/// The generations the bucket holds (the **Restore…** dialog).
async fn generations_of(backup: Option<Arc<dyn Backup>>) -> Result<Vec<String>> {
    match backup {
        Some(backup) => backup.generations().await,
        None => Err(anyhow!("no backup is configured")),
    }
}

/// Wait for the shipper's next status; never resolves when no shipper runs.
///
/// Cancel safe: the caller's `select!` may drop it at any time, and the watch
/// receiver keeps its last value.
async fn next_backup_status(
    backup: &mut Option<RunningBackup>,
) -> Option<autosched_replicate::Status> {
    let Some(running) = backup.as_mut() else {
        return std::future::pending().await;
    };
    match running.status.changed().await {
        Ok(()) => Some(running.status.borrow().clone()),
        // The shipper task ended (it was shut down).
        Err(_) => None,
    }
}

/// Every `source()` level of `error`, one per line: what Activity shows as the
/// error chain (spec 12 §3, §4).
pub(crate) fn error_chain(error: &anyhow::Error) -> String {
    let mut out = String::new();
    for (level, cause) in error.chain().enumerate() {
        if level > 0 {
            out.push_str("\ncaused by: ");
        }
        out.push_str(&cause.to_string());
    }
    out
}

/// `1 day`, `3 days`.
fn days_text(days: usize) -> String {
    match days {
        1 => "1 day".to_owned(),
        days => format!("{days} days"),
    }
}

/// `1 Everhour account`, `2 Everhour accounts`.
fn accounts_text(accounts: usize) -> String {
    match accounts {
        1 => "1 Everhour account".to_owned(),
        accounts => format!("{accounts} Everhour accounts"),
    }
}

/// The first line of a chain: the operation that failed, which is what a
/// notification shows (spec 12 §1).
pub(crate) fn one_line(chain: &str) -> String {
    chain.lines().next().unwrap_or(chain).to_owned()
}
