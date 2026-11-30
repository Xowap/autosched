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

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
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

use crate::jobs::backup::{Backup, BackupSpec, Generation};
use crate::jobs::clients::{BackupSpecRef, JobClients};
use crate::jobs::diagnose::diagnose;
use crate::jobs::id::{JobId, Trigger};
use crate::jobs::status::{JobEvent, JobState, JobStatus, Outcome, StatusSnapshot};
use crate::jobs::timer::Timer;
use crate::machines::Machine;
use crate::services::{DataChanged, SettingsStore};
use crate::settings::SettingsSection;
use crate::text::days_text;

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
    /// The XDG config directory: OpenCode's plugin directory is under it
    /// (spec 05 §3).
    pub(crate) config_dir: PathBuf,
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

    /// **Install plugin** (spec 05 §3, spec 12 §2): enable the public plugin
    /// package in `machine`'s OpenCode config.
    pub fn install_plugin(&self, machine: Machine) {
        self.send(Command::InstallPlugin { machine });
    }

    /// **Import history** (spec 05 §4): run the OpenCode backfill on every
    /// machine and ingest what it wrote.
    pub fn import_history(&self) {
        self.send(Command::ImportHistory);
    }

    /// **Train on history** (spec 06 §7): fetch the tickets the confident
    /// markers name, then run the estimation over everything.
    pub fn train_on_history(&self) {
        self.send(Command::TrainOnHistory);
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
    pub fn generations(&self) -> oneshot::Receiver<Result<Vec<Generation>>> {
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
        reply: oneshot::Sender<Result<Vec<Generation>>>,
    },
    /// Rebuild the job set.
    Reconcile,
    /// Install the work-report plugin on one machine (spec 05 §3).
    InstallPlugin { machine: Machine },
    /// Backfill and ingest the history of every machine (spec 05 §4).
    ImportHistory,
    /// Fetch what the history names, then estimate (spec 06 §7).
    TrainOnHistory,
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
    /// Install the plugin this build carries on one machine (manual only,
    /// spec 05 §3).
    InstallPlugin { machine: Machine },
    /// Backfill the history of every machine and ingest it (manual only,
    /// spec 05 §4).
    ImportHistory,
    /// The historical backfill of spec 06 §7 (manual only).
    TrainOnHistory,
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

/// What fetching the tickets the work reports name did.
#[derive(Default)]
struct MarkedTickets {
    /// Distinct tickets named by confident markers.
    named: usize,
    /// Of those, the ones not cached before the fetch.
    missing: usize,
    /// Enabled Linear accounts asked.
    accounts: usize,
    /// Issues Linear returned.
    fetched: usize,
    /// Identifiers no account has.
    unknown: usize,
    /// Identifiers not asked again (remembered unknown).
    skipped: usize,
}

impl MarkedTickets {
    /// e.g. "12 named tickets not cached (9 fetched from Linear, 2 unknown, 1 skipped)".
    fn text(&self) -> String {
        if self.missing > 0 && self.accounts == 0 {
            return format!(
                "{} named tickets not cached (no Linear account enabled)",
                self.missing
            );
        }
        format!(
            "{} not cached ({} fetched from Linear, {} unknown, {} skipped)",
            self.missing, self.fetched, self.unknown, self.skipped
        )
    }

    /// The counts as facts of `report`.
    fn facts(&self, report: Report) -> Report {
        report
            .fact("history_tickets", serde_json::json!(self.named))
            .fact("missing", serde_json::json!(self.missing))
            .fact("fetched", serde_json::json!(self.fetched))
            .fact("unknown", serde_json::json!(self.unknown))
            .fact("skipped", serde_json::json!(self.skipped))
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
            Kind::InstallPlugin { machine } => self.install_plugin(&machine).await,
            Kind::ImportHistory => self.import_history(now).await,
            Kind::TrainOnHistory => self.train_on_history(now).await,
            Kind::Restore { generation } => self.restore(generation, backup, now).await,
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
        // The machines that report, **by name**: one machine whose live events
        // are on S3 and whose tree is also read here or over ssh is one machine,
        // not two (spec 05 §5, and spec 12 §2: a machine's name is the same
        // `<machine>` in every place).
        let mut machines: BTreeSet<String> = BTreeSet::new();
        if root.is_dir() {
            let local = autosched_worklog::ingest_local(database, &root, now)
                .await
                .with_context(|| format!("ingesting {}", root.display()))?;
            events = local.events;
            invalid = local.invalid;
            machines.insert(machine);
        }
        let mut failed = 0;
        for remote in &settings.work_reports.remote {
            let shell = autosched_worklog::SshShell::for_remote(remote);
            let summary = autosched_worklog::ingest_remote(database, &shell, remote, now)
                .await
                .with_context(|| format!("ingesting {} over ssh", remote.name))?;
            events += summary.events;
            invalid += summary.invalid;
            machines.insert(remote.name.clone());
            failed += summary.failures.len();
        }

        // The live events on S3 (spec 05 §5): when Settings › Backup is
        // configured, every machine that uploads is read there without a remote
        // entry. Without a backup the S3 part is skipped, and the summary says
        // so rather than implying it read something.
        let mut s3_machines = 0;
        let mut s3_events = 0;
        let s3_skipped = match self.s3_store().await? {
            Some(store) => {
                let summary = autosched_worklog::ingest_s3(
                    database,
                    store.as_ref(),
                    &settings.backup.prefix,
                    now,
                )
                .await
                .context("ingesting the live work reports on S3")?;
                s3_machines = summary.machines.len();
                s3_events = summary.events;
                invalid += summary.invalid;
                machines.extend(summary.machines);
                events += summary.events;
                false
            }
            None => true,
        };
        let machines = machines.len();

        let named = self
            .fetch_marked_tickets(tuning.min_confidence, now)
            .await?;
        let intervals = autosched_worklog::recompute_intervals(database, tuning, now)
            .await
            .context("recomputing the work intervals")?;

        let mut text = match (machines, events) {
            (0, 0) => "no work reports to ingest yet".to_owned(),
            _ => format!("ingested {events} events from {machines} machines"),
        };
        if s3_skipped {
            text.push_str("; S3 live events not read (Settings › Backup is not configured)");
        }
        if failed > 0 {
            text.push_str(&format!(", {failed} remote failed"));
        }
        if invalid > 0 {
            text.push_str(&format!(", {invalid} invalid lines"));
        }
        if named.missing > 0 {
            text.push_str(&format!("; {}", named.text()));
        }
        Ok(named
            .facts(Report::new(text))
            .fact("events", serde_json::json!(events))
            .fact("machines", serde_json::json!(machines))
            .fact("invalid", serde_json::json!(invalid))
            .fact("remote_failures", serde_json::json!(failed))
            .fact("s3_skipped", serde_json::json!(s3_skipped))
            .fact("s3_machines", serde_json::json!(s3_machines))
            .fact("s3_events", serde_json::json!(s3_events))
            .fact("intervals", serde_json::json!(intervals.intervals)))
    }

    /// The backup credentials in the keyring (spec 05 §3a, §5): the key the
    /// database is backed up with is the key the plugin uploads its live events
    /// with, so the live-event store and the plugin's credentials file read it
    /// from here once.
    ///
    /// `Ok(None)` is "one of the two is not set"; a keyring that cannot be read
    /// is an error the caller reports its own way.
    async fn backup_key_pair(&self) -> Result<Option<(String, String)>> {
        let access = self.secrets.get(secret::BACKUP_ACCESS_KEY).await;
        let secret_key = self.secrets.get(secret::BACKUP_SECRET_KEY).await;
        match (access, secret_key) {
            (Ok(Some(access)), Ok(Some(secret_key))) => Ok(Some((access, secret_key))),
            (Ok(_), Ok(_)) => Ok(None),
            (Err(error), _) | (_, Err(error)) => Err(error.into()),
        }
    }

    /// The backup's S3 store, when Settings › Backup is configured for the live
    /// events: an endpoint and a bucket, and both backup credentials in the
    /// keyring (spec 05 §5: "uses the backup's object_store client and
    /// credentials").
    ///
    /// `None` is "not configured": the S3 part of the run is skipped and the
    /// summary says so. A keyring that cannot be read is not silent — it is
    /// logged and reads as not configured, like the backup job's own spec.
    async fn s3_store(&self) -> Result<Option<Arc<dyn object_store::ObjectStore>>> {
        let settings = self.settings.current();
        let backup = &settings.backup;
        if backup.endpoint.trim().is_empty() || backup.bucket.trim().is_empty() {
            return Ok(None);
        }
        match self.backup_key_pair().await {
            Ok(Some((access, secret_key))) => Ok(Some(self.clients.object_store(
                backup,
                &access,
                &secret_key,
            )?)),
            Ok(None) => Ok(None),
            Err(error) => {
                tracing::warn!(%error, "cannot read the backup credentials of the live work reports");
                Ok(None)
            }
        }
    }

    /// The credentials of the plugin's credentials file (spec 05 §3a): the
    /// backup's endpoint, region, bucket and prefix, and the backup key. Every
    /// missing value is named, because the installer refuses rather than
    /// installing a plugin that can upload nothing.
    async fn upload_credentials(&self) -> Result<autosched_worklog::UploadCredentials> {
        let settings = self.settings.current();
        let backup = &settings.backup;
        if backup.endpoint.trim().is_empty() {
            bail!(
                "Settings › Backup has no endpoint: the plugin uploads its live events to that \
                 bucket, so set the backup endpoint and bucket first"
            );
        }
        if backup.bucket.trim().is_empty() {
            bail!("Settings › Backup has no bucket: name the bucket the plugin uploads to first");
        }
        let Some((access_key_id, secret_access_key)) = self
            .backup_key_pair()
            .await
            .context("reading the backup key")?
        else {
            bail!(
                "Settings › Backup has no access key or secret key: the plugin uploads with the \
                 backup key, so paste the bucket's key id and secret there first"
            );
        };
        Ok(autosched_worklog::UploadCredentials {
            endpoint: backup.endpoint.clone(),
            region: backup.region.clone(),
            bucket: backup.bucket.clone(),
            prefix: backup.prefix.clone(),
            access_key_id,
            secret_access_key,
        })
    }

    /// Enable the OpenCode plugin on one machine (spec 05 §3).
    ///
    /// The plugin is a public package: OpenCode installs and updates it from
    /// the entry this writes into the machine's config, so the application
    /// runs no package manager and waits for no network. What this build
    /// carries is the machine name, its report directory, its upload
    /// credentials (spec 05 §3a) and the backfill sources (spec 05 §4).
    async fn install_plugin(&self, machine: &Machine) -> Result<Report> {
        // The upload credentials are resolved *before* anything is written: an
        // install that cannot be followed by the credentials of §3a is refused
        // whole, naming what is missing, rather than leaving a plugin that can
        // upload nothing (spec 05 §3a).
        let credentials = self.upload_credentials().await?;

        let settings = self.settings.current();
        let machine_name = machine
            .machine_name(&settings.work_reports.machine_name)
            .to_owned();
        let source = autosched_worklog::PluginSource::bundled();
        let version = source.version()?;
        let shell = self.clients.machine(machine);
        let report = autosched_worklog::install_plugin(
            shell.as_ref(),
            &machine.config_dir(&self.config_dir),
            &machine.backfill_dir(&self.data_dir, &version),
            &source,
            &machine.plugin_options(&self.config_dir, &self.data_dir, &machine_name),
            &machine.plugin_backup_root(&self.data_dir),
            &machine.plugin_dir(&self.config_dir),
        )
        .await
        .with_context(|| format!("installing the work-report plugin on {}", machine.label()))?;

        // The credentials file the plugin uploads with (spec 05 §3a): written
        // through the shell's stdin, reported only under its redacted label.
        autosched_worklog::write_upload_credentials(
            shell.as_ref(),
            &machine.upload_credentials_path(&self.config_dir),
            &credentials,
        )
        .await
        .with_context(|| format!("writing the upload credentials on {}", machine.label()))?;

        let mut text = format!(
            "configured the work-report plugin on {} (OpenCode fetches and updates it from \
             GitHub on start)",
            machine.label()
        );
        if let Some(backup) = &report.config_backup {
            text.push_str(&format!("; kept the OpenCode config at {backup}"));
        }
        if let Some(backup) = &report.legacy_backup {
            text.push_str(&format!("; kept the previous install at {backup}"));
        }
        // An OpenCode process discovers plugins when it *starts*: whatever runs
        // there now keeps running without the plugin until it is restarted, so
        // the success line says so (spec 05 §3).
        text.push_str(&format!(
            "; restart OpenCode on {} to load it (a running `opencode serve` only \
             discovers plugins when it starts)",
            machine.label()
        ));
        Ok(Report::new(text)
            .fact("version", serde_json::json!(report.version))
            .fact("machine", serde_json::json!(machine.label()))
            .fact("files", serde_json::json!(report.files))
            .fact("config", serde_json::json!(report.config))
            .fact("config_backup", serde_json::json!(report.config_backup))
            .fact("legacy_backup", serde_json::json!(report.legacy_backup)))
    }

    /// **Import history** (spec 05 §4): rebuild the work reports from
    /// OpenCode's own database on every machine, then ingest them.
    ///
    /// A remote machine that cannot be reached is logged and reported, never
    /// fatal (spec 05 §5); this machine failing is fatal, because the user
    /// asked for exactly that.
    async fn import_history(&self, now: DateTime<Utc>) -> Result<Report> {
        let settings = self.settings.current();
        let machine_name = settings.work_reports.machine_name.trim().to_owned();
        if machine_name.is_empty() {
            bail!("name this machine in Settings › Work reports, then import again");
        }

        let mut machines = vec![Machine::Local];
        machines.extend(
            settings
                .work_reports
                .remote
                .iter()
                .cloned()
                .map(Machine::Remote),
        );

        let mut messages = 0;
        let mut markers = 0;
        let mut files = 0;
        let mut tops: Vec<(String, usize)> = Vec::new();
        let mut unreachable: Vec<String> = Vec::new();
        let mut backfilled: Vec<Machine> = Vec::new();
        let version = autosched_worklog::PluginSource::bundled().version()?;
        for machine in &machines {
            let shell = self.clients.machine(machine);
            let command = machine.backfill(&self.data_dir, &version, &machine_name);
            match autosched_worklog::run_backfill(shell.as_ref(), &command).await {
                Ok(run) => {
                    messages += run.messages;
                    markers += run.markers;
                    files += run.files;
                    tops.extend(run.top_tickets.iter().cloned());
                    backfilled.push(machine.clone());
                    tracing::info!(
                        machine = %machine.label(),
                        messages = run.messages,
                        markers = run.markers,
                        "the history backfill wrote its reports"
                    );
                }
                Err(error) if matches!(machine, Machine::Local) => {
                    return Err(error).with_context(|| {
                        format!("backfilling the history of {}", machine.label())
                    });
                }
                Err(error) => {
                    tracing::warn!(
                        machine = %machine.label(),
                        error = %error,
                        "the history backfill of a remote machine failed"
                    );
                    unreachable.push(format!("{}: {error}", machine.label()));
                }
            }
        }

        // What those reports produced before is forgotten first (spec 05 §4):
        // ingestion only inserts, so the markers an older detector wrote would
        // otherwise survive a re-import forever. Only machines that backfilled
        // are replaced — the reports of an unreachable one are the only copy of
        // its events and stay as they are.
        let local_root = autosched_worklog::work_reports_root(&self.data_dir, &machine_name);
        let replaced = self.replace_reports(&backfilled, &local_root, now).await?;

        // The backfill wrote the same JSONL files the live plugin writes, so
        // ingestion is the ordinary one (local + every remote) — and so is the
        // interval recomputation.
        let ingested = self.ingest_work_reports(now).await?;
        let mut report = Report::new(format!(
            "backfilled {} messages → {markers} markers into {files} files on {} of {} machines, replaced {replaced} events, then {}",
            messages,
            backfilled.len(),
            machines.len(),
            ingested.text
        ));
        report.facts = ingested.facts;
        report
            .facts
            .insert("replaced_events".to_owned(), serde_json::json!(replaced));
        if !unreachable.is_empty() {
            report.text.push_str(&format!(
                ", {} machine(s) could not be backfilled: {}",
                unreachable.len(),
                unreachable.join("; ")
            ));
        }
        Ok(report
            .fact("messages", serde_json::json!(messages))
            .fact("markers", serde_json::json!(markers))
            .fact("top_tickets", serde_json::json!(tops))
            .fact("unreachable", serde_json::json!(unreachable)))
    }

    /// Replace what the reports of `machines` produced, so the freshly
    /// regenerated ones are the only evidence left for their sessions
    /// (spec 05 §4, [`autosched_worklog::forget_reports`]).
    ///
    /// Only a machine whose tree can be *read* is replaced: a remote one that
    /// cannot be listed or read keeps its events (they are the only copy of what
    /// it did), while the local tree failing is an error like any other local
    /// failure. Returns the number of event rows deleted.
    async fn replace_reports(
        &self,
        machines: &[Machine],
        root: &Path,
        now: DateTime<Utc>,
    ) -> Result<u64> {
        let database = &self.database;
        let mut replaced = 0;
        for machine in machines {
            let sessions = match machine {
                // A machine that has never written a report has no tree at all
                // (the plugin creates it, spec 05 §1): there is nothing to
                // replace, exactly like the "nothing to ingest yet" the
                // ingestion reports for that machine. A tree that *exists* but
                // cannot be read is an error, like everywhere else.
                Machine::Local if !root.is_dir() => continue,
                Machine::Local => autosched_worklog::covered_sessions(root)
                    .with_context(|| format!("reading the sessions of {}", root.display()))?,
                Machine::Remote(remote) => {
                    let shell = self.clients.machine(machine);
                    match autosched_worklog::remote_covered_sessions(shell.as_ref(), &remote.path)
                        .await
                    {
                        Ok(sessions) => sessions,
                        Err(failure) => {
                            tracing::warn!(
                                remote = %remote.name,
                                failure = %failure,
                                "keeping the events of a remote machine whose reports cannot be read"
                            );
                            continue;
                        }
                    }
                }
            };
            let source = match machine {
                Machine::Local => autosched_worklog::LOCAL_SOURCE.to_owned(),
                Machine::Remote(remote) => autosched_worklog::remote_source(&remote.name),
            };
            let summary = autosched_worklog::forget_reports(database, &source, &sessions, now)
                .await
                .with_context(|| format!("replacing the reports of {}", machine.label()))?;
            tracing::info!(
                machine = %machine.label(),
                sessions = summary.sessions,
                events = summary.events,
                "forgot the previous reports of a machine before reading them again"
            );
            replaced += summary.events;
        }
        Ok(replaced)
    }

    /// Fetch from Linear the tickets the confident markers name that are not
    /// cached yet (spec 05 §5, 06 §7): a marker of an uncached ticket would
    /// otherwise be ignored, and the history names tickets of every age and
    /// owner, not only the open ones the sync keeps.
    ///
    /// The identifiers go to every enabled Linear account (each workspace
    /// answers for what it has), batched by the client at 20 aliases per query
    /// — Linear's 10 000 complexity limit (spec 02 §5). An identifier Linear
    /// does not have is remembered per account and not retried for seven days,
    /// so the periodic ingestion only pays for new names.
    async fn fetch_marked_tickets(
        &self,
        min_confidence: f64,
        now: DateTime<Utc>,
    ) -> Result<MarkedTickets> {
        let database = &self.database;
        let named = autosched_db::repo::worklog::marked_tickets(database, min_confidence)
            .await
            .context("reading the tickets the work reports name")?;
        let cached: HashSet<String> = autosched_db::repo::issues::list(database)
            .await
            .context("reading the cached issues")?
            .into_iter()
            .map(|row| row.identifier)
            .collect();
        let missing: Vec<String> = named
            .iter()
            .filter(|identifier| !cached.contains(*identifier))
            .cloned()
            .collect();
        let mut result = MarkedTickets {
            named: named.len(),
            missing: missing.len(),
            ..MarkedTickets::default()
        };
        if missing.is_empty() {
            return Ok(result);
        }
        let accounts = accounts::linear(database)
            .await
            .context("the Linear accounts")?
            .into_iter()
            .filter(|account| account.enabled)
            .collect::<Vec<_>>();
        for account in accounts {
            result.accounts += 1;
            let api_key = self.secret(&secret::linear(account.id)).await?;
            let client = self.clients.linear(&account.base_url, &api_key)?;
            let report = autosched_linear::fetch_by_identifiers(
                database, &client, account.id, &missing, now,
            )
            .await
            .with_context(|| format!("fetching the named tickets from {}", account.name))?;
            result.fetched += report.issues;
            result.unknown += report.unknown.len();
            result.skipped += report.skipped.len();
        }
        Ok(result)
    }

    /// **Train on history** (spec 06 §7): fetch the tickets the confident
    /// markers name that are not cached yet, then run the estimation over
    /// everything.
    async fn train_on_history(&self, now: DateTime<Utc>) -> Result<Report> {
        let settings = self.settings.current();
        let tuning = settings
            .interval_tuning(&self.home)
            .context("the work-report tuning")?;
        let fetched = self
            .fetch_marked_tickets(tuning.min_confidence, now)
            .await?;
        if fetched.missing > 0 && fetched.accounts == 0 {
            bail!(
                "the history names {} tickets that are not cached, and no Linear account is \
                 enabled to fetch them (Settings › Linear)",
                fetched.missing
            );
        }

        // The fetched tickets are now known: their markers count.
        autosched_worklog::recompute_intervals(&self.database, tuning, now)
            .await
            .context("recomputing the work intervals")?;

        let estimated = self.estimate(now).await?;
        let mut report = Report::new(format!(
            "trained on history: {} tickets named by markers, {}, {}",
            fetched.named,
            fetched.text(),
            estimated.text
        ));
        report.facts = estimated.facts;
        Ok(fetched.facts(report))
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

    /// Restore one generation of the backup and ask the process to reopen its
    /// database (spec 12 §2).
    ///
    /// The generation is downloaded and staged *beside* the database in use; the
    /// process that reopens finishes the restore
    /// ([`crate::jobs::finish_pending_restore`]), which is also where the run is
    /// recorded in the restored database.
    async fn restore(
        &self,
        generation: Option<String>,
        backup: Option<Arc<dyn Backup>>,
        started: DateTime<Utc>,
    ) -> Result<Report> {
        let backup = backup.ok_or_else(|| anyhow!("the WAL shipper is not running"))?;
        let report = backup.restore(generation, started).await?;
        // The database in use is about to be replaced by the restored one: the
        // process has to open it again (spec 12 §2: "reopens").
        self.reopen.request();
        Ok(Report::new(crate::jobs::restore::restored_text(
            &report.generation,
            &report.path,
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
                Woken::Command(Some(Command::InstallPlugin { machine })) => {
                    self.request_install_plugin(machine);
                }
                Woken::Command(Some(Command::ImportHistory)) => {
                    self.request_job(JobId::HistoryImport);
                }
                Woken::Command(Some(Command::TrainOnHistory)) => {
                    self.request_job(JobId::TrainOnHistory);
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
        let fetched_issues = report
            .get("fetched")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|fetched| fetched > 0);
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
            JobId::WorkReports | JobId::HistoryImport => {
                self.deps.changes.send(DataChanged::Work).ok();
                // Both fetch the tickets the reports name (spec 05 §5).
                if fetched_issues {
                    self.deps.changes.send(DataChanged::Issues).ok();
                }
            }
            JobId::Estimates => {
                self.deps.changes.send(DataChanged::Estimates).ok();
            }
            JobId::Backup | JobId::Restore => {
                self.deps.changes.send(DataChanged::Replication).ok();
            }
            // Training fetches the tickets the history names (spec 06 §7), so
            // it changes the issue graph *and* the estimates.
            JobId::TrainOnHistory => {
                self.deps.changes.send(DataChanged::Issues).ok();
                self.deps.changes.send(DataChanged::Estimates).ok();
            }
            // An install changes a machine, not this database: the Settings
            // window follows the run's own event (spec 05 §3).
            JobId::PluginInstall => {}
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
        self.request_index(index);
    }

    /// Ask for the plugin to be installed on `machine` (spec 05 §3).
    fn request_install_plugin(&mut self, machine: Machine) {
        let Some(index) = self
            .jobs
            .iter()
            .position(|job| job.id == JobId::PluginInstall)
        else {
            tracing::error!("the job runner knows no plugin install job");
            return;
        };
        self.jobs[index].kind = Kind::InstallPlugin { machine };
        self.request_index(index);
    }

    /// Ask for one of the manual jobs that has no payload (spec 05 §4, 06 §7).
    fn request_job(&mut self, id: JobId) {
        match self.jobs.iter().position(|job| job.id == id) {
            Some(index) => self.request_index(index),
            None => tracing::error!(job = %id.key(), "the job runner knows no such job"),
        }
    }

    /// Make one job of the registry due now, as a manual trigger.
    fn request_index(&mut self, index: usize) {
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
        self.request_index(index);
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

        // The three work-report actions of spec 05 §3, §4 and spec 06 §7:
        // manual only, so nothing schedules them and none of them has a status
        // row, but their runs are in Activity. What they run with is set when
        // the user asks for it (`request_index`), never here.
        for (id, kind) in [
            (
                JobId::PluginInstall,
                Kind::InstallPlugin {
                    machine: Machine::Local,
                },
            ),
            (JobId::HistoryImport, Kind::ImportHistory),
            (JobId::TrainOnHistory, Kind::TrainOnHistory),
        ] {
            desired.push(Job {
                id,
                label: id.label(None),
                unconfigured: None,
                interval: None,
                next_due: None,
                kind,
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
                    // A job that was asked for keeps what it was asked for
                    // until it runs: the generation of a restore, the machine
                    // of an install.
                    if matches!(&job.kind, Kind::Restore { .. } | Kind::InstallPlugin { .. }) {
                        job.kind = old.kind.clone();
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
async fn generations_of(backup: Option<Arc<dyn Backup>>) -> Result<Vec<Generation>> {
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
