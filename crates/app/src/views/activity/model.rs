//! What the Activity page shows, read from the database
//! (`docs/spec/12-application.md` §3).
//!
//! Everything here is a query over what the application actually recorded:
//! the job runs and their error chains, the log lines, and the health facts of
//! the four cards. Nothing is inferred from a counter kept in memory — a
//! restarted app shows the same page.

use anyhow::{Context as _, Result};
use autosched_db::repo;
use autosched_db::repo::jobs::RunFilter;
use autosched_db::repo::logs::LogFilter;
use autosched_db::row::{JobRunRow, LogEntryRow};
use autosched_db::settings::Settings;
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use sea_orm::DatabaseConnection;

use crate::jobs::JobId;

/// How many runs the page lists at once (spec 12 §3 keeps 1000).
pub const RUN_LIMIT: u64 = 200;

/// How many log lines the page lists at once (spec 12 §3 keeps 20 000).
pub const LOG_LIMIT: u64 = 500;

/// The facts behind the "Estimates" card, from the last estimation run.
#[derive(Clone, Debug, PartialEq)]
pub struct Estimates {
    /// The model in use (`prior` / `knn` / `gbm`), when the run reported one.
    pub method: Option<String>,
    /// The training examples the model was fitted on.
    pub samples: Option<u64>,
    /// The cross-validated MAE of `ln(hours)`.
    pub mae_ln: Option<f64>,
    /// Paid calls the run made, and the ones the cache answered.
    pub calls: Option<u64>,
    /// The cache hits of the same run.
    pub cached: Option<u64>,
}

/// The health facts of the four cards (spec 12 §3).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Health {
    /// Cached issues.
    pub issues: usize,
    /// End of the last successful Linear sync.
    pub last_sync: Option<DateTime<Utc>>,
    /// Whether the last Linear run was rate limited (spec 12 §4).
    pub rate_limited: bool,
    /// Whether a Linear account is connected at all.
    pub has_account: bool,
    /// The machines that produced work reports.
    pub machines: Vec<repo::worklog::MachineSummary>,
    /// Invalid report lines the last ingestion counted (spec 05 §5).
    pub invalid_lines: Option<u64>,
    /// Size of the write-ahead log, when the database is a file.
    pub wal_bytes: Option<u64>,
    /// The generation the last backup run reported.
    pub generation: Option<String>,
    /// What the last estimation run did.
    pub estimates: Option<Estimates>,
}

/// Everything the page shows at once.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityData {
    /// The runs the filter keeps, newest first.
    pub runs: Vec<JobRunRow>,
    /// The log lines the filter keeps, newest first.
    pub logs: Vec<LogEntryRow>,
    /// The health facts.
    pub health: Health,
    /// `(key, label)` of every job Activity can filter on.
    pub jobs: Vec<(String, String)>,
    /// The log lines of the selected run, oldest first.
    pub run_logs: Vec<LogEntryRow>,
}

impl ActivityData {
    /// Load the page: the filtered runs and lines, the health facts and the
    /// jobs of the filter.
    pub async fn load(
        db: &DatabaseConnection,
        settings: &Settings,
        runs_filter: &RunFilter,
        logs_filter: &LogFilter,
        selected_run: Option<i32>,
        database_path: Option<&std::path::Path>,
    ) -> Result<Self> {
        let runs = repo::jobs::list(db, runs_filter)
            .await
            .context("reading the job runs")?;
        let logs = repo::logs::list(db, logs_filter)
            .await
            .context("reading the log")?;
        let run_logs = match selected_run {
            Some(run) => repo::logs::list(db, &LogFilter::new().job_run_id(run))
                .await
                .context("reading the log of the selected run")?
                .into_iter()
                .rev()
                .collect(),
            None => Vec::new(),
        };

        Ok(Self {
            runs,
            logs,
            health: health(db, database_path).await?,
            jobs: jobs(db, settings).await?,
            run_logs,
        })
    }

    /// The run the page shows the details of.
    pub fn run(&self, id: i32) -> Option<&JobRunRow> {
        self.runs.iter().find(|run| run.id == id)
    }
}

/// Every job Activity can filter on: the background jobs the runner runs,
/// plus the manual ones that have runs, labelled like the status panel does.
async fn jobs(db: &DatabaseConnection, settings: &Settings) -> Result<Vec<(String, String)>> {
    let _ = settings;
    let accounts = repo::accounts::linear(db)
        .await
        .context("reading the Linear accounts")?;
    let mut jobs = Vec::new();
    for account in &accounts {
        let id = JobId::LinearSync {
            account_id: account.id,
        };
        jobs.push((id.key(), id.label(Some(&account.name))));
    }
    for job in [JobId::WorkReports, JobId::Estimates, JobId::Backup] {
        jobs.push((job.key(), job.label(None)));
    }
    // Only offer a manual-only job when it has runs: a filter that can never
    // match anything is a dead control.
    let restore = JobId::Restore.key();
    let has_restore = !repo::jobs::list(db, &RunFilter::new().job(restore.clone()).limit(1))
        .await
        .context("reading the restores")?
        .is_empty();
    if has_restore {
        jobs.push((restore, JobId::Restore.label(None)));
    }
    Ok(jobs)
}

/// The health facts of the four cards.
pub async fn health(
    db: &DatabaseConnection,
    database_path: Option<&std::path::Path>,
) -> Result<Health> {
    let accounts = repo::accounts::linear(db)
        .await
        .context("reading the Linear accounts")?;
    let issues = repo::issues::list(db)
        .await
        .context("reading the issues")?
        .len();

    let mut health = Health {
        issues,
        has_account: !accounts.is_empty(),
        ..Health::default()
    };

    // Linear: the last success, and whether the last attempt was rate limited.
    for account in &accounts {
        let key = JobId::LinearSync {
            account_id: account.id,
        }
        .key();
        let ok = repo::jobs::latest_ok(db, &key).await.ok().flatten();
        let last = repo::jobs::latest(db, &key).await.ok().flatten();
        let at = ok.and_then(|run| run.finished_at);
        health.last_sync = match (health.last_sync, at) {
            (Some(current), Some(at)) => Some(current.max(at)),
            (None, Some(at)) => Some(at),
            (current, None) => current,
        };
        if let Some(run) = last
            && run.status == repo::jobs::ERROR
            && run
                .error_chain
                .as_deref()
                .is_some_and(|chain| chain.contains("429"))
        {
            health.rate_limited = true;
        }
    }

    // Work reports: the machines, and what the last ingestion counted.
    health.machines = repo::worklog::machines(db)
        .await
        .context("reading the machines of the work reports")?;
    if let Some(run) = repo::jobs::latest(db, &JobId::WorkReports.key())
        .await
        .ok()
        .flatten()
    {
        health.invalid_lines = run
            .summary_json
            .as_deref()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
            .and_then(|json| json.get("invalid").and_then(serde_json::Value::as_u64));
    }

    // Backup: the WAL size, and the generation the last run named.
    health.wal_bytes = database_path.and_then(|path| {
        let wal = path.with_extension("db-wal");
        std::fs::metadata(wal).ok().map(|meta| meta.len())
    });
    for key in [JobId::Backup.key(), JobId::Restore.key()] {
        if let Some(run) = repo::jobs::latest_ok(db, &key).await.ok().flatten()
            && let Some(json) = run
                .summary_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
            && let Some(generation) = json
                .get("generation")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        {
            health.generation = Some(generation);
        }
    }

    // Estimates: what the last estimation run reported.
    if let Some(json) = repo::jobs::latest_ok(db, &JobId::Estimates.key())
        .await
        .ok()
        .flatten()
        .and_then(|run| run.summary_json)
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
    {
        let number = |key: &str| json.get(key).and_then(serde_json::Value::as_u64);
        health.estimates = Some(Estimates {
            method: json
                .get("method")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            samples: number("n_samples"),
            mae_ln: json.get("mae_ln").and_then(serde_json::Value::as_f64),
            calls: match (number("chat_calls"), number("embedding_calls")) {
                (Some(chat), Some(embedding)) => Some(chat + embedding),
                (chat, embedding) => chat.or(embedding),
            },
            cached: match (number("chat_calls_cached"), number("embeddings_cached")) {
                (Some(chat), Some(embedding)) => Some(chat + embedding),
                (chat, embedding) => chat.or(embedding),
            },
        });
    }

    Ok(health)
}

/// The time zone the settings name, or UTC when the name is not one (a
/// hand-edited setting must not blank the page).
pub fn timezone(settings: &Settings) -> Tz {
    settings
        .general
        .timezone
        .parse::<Tz>()
        .unwrap_or(chrono_tz::UTC)
}
