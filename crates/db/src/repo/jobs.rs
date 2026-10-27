//! `job_run` repository — what the application did, and how it went
//! (`docs/spec/12-application.md` §3, §5).
//!
//! A run is *started* (one `running` row) before the job body runs and
//! *finished* with one of the two outcomes. Recording the start first is what
//! makes a run that never finished visible: the app crashed, or it was killed,
//! and the row still says `running` until the next start reconciles it
//! ([`abandon_running`]).
//!
//! The table is a ring buffer: [`prune`] keeps the last [`KEEP`] runs.

use chrono::{DateTime, Utc};
use sea_orm::entity::prelude::*;
use sea_orm::{DatabaseConnection, QueryOrder, QuerySelect, Set};

use crate::entity;
use crate::error::Result;
use crate::row::JobRunRow;

/// Status of a run that is still executing.
pub const RUNNING: &str = "running";
/// Status of a run that succeeded.
pub const OK: &str = "ok";
/// Status of a run that failed.
pub const ERROR: &str = "error";

/// How many runs the application keeps (spec 12 §3).
pub const KEEP: u64 = 1000;

/// Record the start of a run and return its id.
pub async fn start(
    db: &impl ConnectionTrait,
    job: &str,
    trigger: &str,
    now: DateTime<Utc>,
) -> Result<i32> {
    let inserted = entity::job_run::Entity::insert(entity::job_run::ActiveModel {
        job: Set(job.to_owned()),
        trigger: Set(trigger.to_owned()),
        status: Set(RUNNING.to_owned()),
        started_at: Set(now),
        finished_at: Set(None),
        summary_json: Set(None),
        error_chain: Set(None),
        ..Default::default()
    })
    .exec(db)
    .await?;
    Ok(inserted.last_insert_id)
}

/// Complete a run that succeeded. `summary_json` is the JSON object the
/// Activity page reads its summary line from.
pub async fn finish_ok(
    db: &impl ConnectionTrait,
    id: i32,
    now: DateTime<Utc>,
    summary_json: Option<&str>,
) -> Result<()> {
    entity::job_run::Entity::update(entity::job_run::ActiveModel {
        id: Set(id),
        status: Set(OK.to_owned()),
        finished_at: Set(Some(now)),
        summary_json: Set(summary_json.map(str::to_owned)),
        ..Default::default()
    })
    .exec(db)
    .await?;
    Ok(())
}

/// Complete a run that failed, with the formatted error chain of spec 12 §4.
///
/// `summary_json` carries what the Activity page shows next to the chain — the
/// hint of spec 12 §4, when the failure is one we know how to fix:
/// `{"hint": "check the key in Settings › Linear"}`.
pub async fn finish_error(
    db: &impl ConnectionTrait,
    id: i32,
    now: DateTime<Utc>,
    error_chain: &str,
    summary_json: Option<&str>,
) -> Result<()> {
    entity::job_run::Entity::update(entity::job_run::ActiveModel {
        id: Set(id),
        status: Set(ERROR.to_owned()),
        finished_at: Set(Some(now)),
        error_chain: Set(Some(error_chain.to_owned())),
        summary_json: Set(summary_json.map(str::to_owned)),
        ..Default::default()
    })
    .exec(db)
    .await?;
    Ok(())
}

/// Which runs [`list`] returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunFilter {
    job: Option<String>,
    status: Option<String>,
    limit: Option<u64>,
}

impl RunFilter {
    /// Every run, newest first.
    pub fn new() -> Self {
        Self::default()
    }

    /// Only the runs of `job` ([`crate::repo::jobs`] takes the key as a
    /// string).
    pub fn job(mut self, job: impl Into<String>) -> Self {
        self.job = Some(job.into());
        self
    }

    /// Only the runs in `status` ([`RUNNING`], [`OK`] or [`ERROR`]).
    pub fn status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }

    /// Return at most `limit` rows.
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// The runs matching `filter`, newest first.
pub async fn list(db: &impl ConnectionTrait, filter: &RunFilter) -> Result<Vec<JobRunRow>> {
    let mut query = entity::job_run::Entity::find().order_by_desc(entity::job_run::Column::Id);
    if let Some(job) = &filter.job {
        query = query.filter(entity::job_run::Column::Job.eq(job.clone()));
    }
    if let Some(status) = &filter.status {
        query = query.filter(entity::job_run::Column::Status.eq(status.clone()));
    }
    if let Some(limit) = filter.limit {
        query = query.limit(limit);
    }
    Ok(query
        .all(db)
        .await?
        .into_iter()
        .map(JobRunRow::from)
        .collect())
}

/// One run by id.
pub async fn get(db: &impl ConnectionTrait, id: i32) -> Result<Option<JobRunRow>> {
    Ok(entity::job_run::Entity::find_by_id(id)
        .one(db)
        .await?
        .map(JobRunRow::from))
}

/// The last run of `job`, whatever its outcome: what the status panel shows
/// when a job is failing.
pub async fn latest(db: &impl ConnectionTrait, job: &str) -> Result<Option<JobRunRow>> {
    Ok(entity::job_run::Entity::find()
        .filter(entity::job_run::Column::Job.eq(job))
        .order_by_desc(entity::job_run::Column::Id)
        .one(db)
        .await?
        .map(JobRunRow::from))
}

/// The last run of `job` that succeeded: the "2 min ago" of the status panel
/// (spec 12 §1).
pub async fn latest_ok(db: &impl ConnectionTrait, job: &str) -> Result<Option<JobRunRow>> {
    Ok(entity::job_run::Entity::find()
        .filter(entity::job_run::Column::Job.eq(job))
        .filter(entity::job_run::Column::Status.eq(OK))
        .order_by_desc(entity::job_run::Column::Id)
        .one(db)
        .await?
        .map(JobRunRow::from))
}

/// Every run still marked `running`.
pub async fn running(db: &impl ConnectionTrait) -> Result<Vec<JobRunRow>> {
    Ok(entity::job_run::Entity::find()
        .filter(entity::job_run::Column::Status.eq(RUNNING))
        .order_by_asc(entity::job_run::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(JobRunRow::from)
        .collect())
}

/// Close every run left `running` by a previous process
/// (`docs/spec/12-application.md` §3: a run that never finished must not claim
/// to be running forever).
///
/// Returns the ids that were closed. Called once, by the runner, at startup.
pub async fn abandon_running(db: &DatabaseConnection, now: DateTime<Utc>) -> Result<Vec<i32>> {
    let stale = running(db).await?;
    for run in &stale {
        finish_error(
            db,
            run.id,
            now,
            "the application stopped while this run was running",
            None,
        )
        .await?;
    }
    Ok(stale.into_iter().map(|run| run.id).collect())
}

/// Keep the last `keep` runs and delete the older ones (spec 12 §3).
///
/// Returns how many rows were deleted.
pub async fn prune(db: &impl ConnectionTrait, keep: u64) -> Result<u64> {
    if keep == 0 {
        return Ok(0);
    }
    // The id of the `keep`-th newest row: everything at or below it is older.
    let boundary = entity::job_run::Entity::find()
        .order_by_desc(entity::job_run::Column::Id)
        .offset(keep - 1)
        .one(db)
        .await?;
    let Some(boundary) = boundary else {
        return Ok(0);
    };
    let deleted = entity::job_run::Entity::delete_many()
        .filter(entity::job_run::Column::Id.lt(boundary.id))
        .exec(db)
        .await?;
    Ok(deleted.rows_affected)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::testing::memory_db;
    use chrono::TimeZone as _;

    fn instant(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 27, 9, minute, 0)
            .single()
            .unwrap()
    }

    #[tokio::test]
    async fn a_run_is_recorded_when_it_starts_and_completed_when_it_ends() {
        let db = memory_db().await;
        let id = start(&db, "work-reports", "schedule", instant(0))
            .await
            .unwrap();

        let open = get(&db, id).await.unwrap().unwrap();
        assert_eq!(open.status, RUNNING);
        assert!(open.is_running());
        assert_eq!(open.finished_at, None);

        finish_ok(
            &db,
            id,
            instant(1),
            Some(r#"{"text":"ingested 240 events"}"#),
        )
        .await
        .unwrap();
        let done = get(&db, id).await.unwrap().unwrap();
        assert_eq!(done.status, OK);
        assert_eq!(done.summary().as_deref(), Some("ingested 240 events"));
        assert_eq!(done.duration(), Some(chrono::TimeDelta::minutes(1)));
    }

    #[tokio::test]
    async fn a_failed_run_keeps_its_error_chain() {
        let db = memory_db().await;
        let id = start(&db, "linear-sync:1", "manual", instant(0))
            .await
            .unwrap();
        finish_error(
            &db,
            id,
            instant(1),
            "Linear sync: fetch page 2\ncaused by: 401",
            None,
        )
        .await
        .unwrap();

        let run = get(&db, id).await.unwrap().unwrap();
        assert_eq!(run.status, ERROR);
        assert_eq!(
            run.error_chain.as_deref(),
            Some("Linear sync: fetch page 2\ncaused by: 401")
        );
        assert_eq!(run.summary(), None);
    }

    #[tokio::test]
    async fn the_last_success_is_the_latest_ok_run() {
        let db = memory_db().await;
        let first = start(&db, "backup", "schedule", instant(0)).await.unwrap();
        finish_ok(&db, first, instant(1), None).await.unwrap();
        let failed = start(&db, "backup", "schedule", instant(2)).await.unwrap();
        finish_error(
            &db,
            failed,
            instant(3),
            "S3: 403",
            Some(r#"{"hint":"check the bucket credentials"}"#),
        )
        .await
        .unwrap();

        let ok = latest_ok(&db, "backup").await.unwrap().unwrap();
        assert_eq!(ok.id, first);
        let last = latest(&db, "backup").await.unwrap().unwrap();
        assert_eq!(last.id, failed, "the panel needs the failing run too");
        assert!(latest_ok(&db, "estimates").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn filtering_by_job_and_status_narrows_the_list() {
        let db = memory_db().await;
        let a = start(&db, "work-reports", "schedule", instant(0))
            .await
            .unwrap();
        finish_ok(&db, a, instant(1), None).await.unwrap();
        let b = start(&db, "backup", "schedule", instant(2)).await.unwrap();
        finish_error(&db, b, instant(3), "boom", None)
            .await
            .unwrap();

        let all = list(&db, &RunFilter::new()).await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, b, "newest first");

        let backups = list(&db, &RunFilter::new().job("backup")).await.unwrap();
        assert_eq!(backups.len(), 1);
        let failed = list(&db, &RunFilter::new().status(ERROR)).await.unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].job, "backup");
        let limited = list(&db, &RunFilter::new().limit(1)).await.unwrap();
        assert_eq!(limited.len(), 1);
    }

    #[tokio::test]
    async fn a_run_left_running_by_a_crash_is_closed_at_the_next_start() {
        let db = memory_db().await;
        let id = start(&db, "work-reports", "schedule", instant(0))
            .await
            .unwrap();

        let closed = abandon_running(&db, instant(5)).await.unwrap();
        assert_eq!(closed, vec![id]);

        let run = get(&db, id).await.unwrap().unwrap();
        assert_eq!(run.status, ERROR);
        assert!(run.error_chain.is_some());
        assert_eq!(run.finished_at, Some(instant(5)));
    }

    #[tokio::test]
    async fn pruning_keeps_the_newest_runs() {
        let db = memory_db().await;
        for minute in 0..5 {
            let id = start(&db, "work-reports", "schedule", instant(minute))
                .await
                .unwrap();
            finish_ok(&db, id, instant(minute), None).await.unwrap();
        }

        let deleted = prune(&db, 2).await.unwrap();
        assert_eq!(deleted, 3);
        let left = list(&db, &RunFilter::new()).await.unwrap();
        assert_eq!(left.len(), 2);
        assert_eq!(left[0].id, 5);
        assert_eq!(left[1].id, 4);

        // Pruning below what is stored deletes nothing.
        assert_eq!(prune(&db, 10).await.unwrap(), 0);
    }
}
