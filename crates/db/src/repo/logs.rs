//! `log_entry` repository — the app's `tracing` events, in SQLite
//! (`docs/spec/12-application.md` §3).
//!
//! The table is a ring buffer of the last [`KEEP`] lines of `INFO` and above
//! emitted by the app's own crates. The writer is the tracing layer
//! (`autosched_app::jobs::logs`), which batches what it captures so logging
//! never blocks a job.

use chrono::{DateTime, Utc};
use sea_orm::entity::prelude::*;
use sea_orm::{Condition, DatabaseConnection, QueryOrder, QuerySelect, Set};
use serde::{Deserialize, Serialize};

use crate::entity;
use crate::error::Result;
use crate::row::LogEntryRow;

/// How many log lines the application keeps (spec 12 §3).
pub const KEEP: u64 = 20_000;

/// Severity of a stored line, in `tracing`'s vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Level {
    /// `INFO`.
    Info,
    /// `WARN`.
    Warn,
    /// `ERROR`.
    Error,
}

impl Level {
    /// Every level, least severe first.
    pub const ALL: [Level; 3] = [Level::Info, Level::Warn, Level::Error];

    /// The name the column stores (and the level filter shows).
    pub fn key(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }

    /// The level a stored name is, or `None` for anything else.
    pub fn from_key(key: &str) -> Option<Level> {
        Self::ALL.into_iter().find(|level| level.key() == key)
    }

    /// The levels at or above this one — what a "minimum level" filter keeps.
    pub fn at_least(self) -> Vec<&'static str> {
        Self::ALL
            .into_iter()
            .filter(|level| *level >= self)
            .map(Level::key)
            .collect()
    }
}

/// One line about to be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEntry {
    /// When the event happened.
    pub ts: DateTime<Utc>,
    /// Its severity.
    pub level: Level,
    /// The `tracing` target (a module path).
    pub target: String,
    /// The formatted message (fields of the event included).
    pub message: String,
    /// The run whose span emitted it, when there was one.
    pub job_run_id: Option<i32>,
}

impl NewEntry {
    /// A line at `ts` for `target`.
    pub fn new(
        ts: DateTime<Utc>,
        level: Level,
        target: impl Into<String>,
        message: impl Into<String>,
        job_run_id: Option<i32>,
    ) -> Self {
        Self {
            ts,
            level,
            target: target.into(),
            message: message.into(),
            job_run_id,
        }
    }
}

/// Write a batch of lines. Returns how many rows were inserted.
pub async fn insert(db: &impl ConnectionTrait, entries: &[NewEntry]) -> Result<u64> {
    if entries.is_empty() {
        return Ok(0);
    }
    let models = entries.iter().map(|entry| entity::log_entry::ActiveModel {
        ts: Set(entry.ts),
        level: Set(entry.level.key().to_owned()),
        target: Set(entry.target.clone()),
        message: Set(entry.message.clone()),
        job_run_id: Set(entry.job_run_id),
        ..Default::default()
    });
    entity::log_entry::Entity::insert_many(models)
        .exec(db)
        .await?;
    Ok(entries.len() as u64)
}

/// Which lines [`list`] returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogFilter {
    min_level: Option<Level>,
    job_run_id: Option<i32>,
    search: Option<String>,
    limit: Option<u64>,
}

impl LogFilter {
    /// Every line, newest first.
    pub fn new() -> Self {
        Self::default()
    }

    /// Only lines at or above `level`.
    pub fn min_level(mut self, level: Level) -> Self {
        self.min_level = Some(level);
        self
    }

    /// Only the lines of one run.
    pub fn job_run_id(mut self, id: i32) -> Self {
        self.job_run_id = Some(id);
        self
    }

    /// Only lines whose message or target contains `search` (case
    /// insensitive).
    pub fn search(mut self, search: impl Into<String>) -> Self {
        let search = search.into();
        self.search = (!search.trim().is_empty()).then_some(search);
        self
    }

    /// Return at most `limit` rows.
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// The lines matching `filter`, newest first.
pub async fn list(db: &impl ConnectionTrait, filter: &LogFilter) -> Result<Vec<LogEntryRow>> {
    let mut query = entity::log_entry::Entity::find().order_by_desc(entity::log_entry::Column::Id);
    if let Some(level) = filter.min_level {
        query = query.filter(entity::log_entry::Column::Level.is_in(level.at_least()));
    }
    if let Some(run) = filter.job_run_id {
        query = query.filter(entity::log_entry::Column::JobRunId.eq(run));
    }
    if let Some(search) = &filter.search {
        query = query.filter(
            Condition::any()
                .add(entity::log_entry::Column::Message.contains(search))
                .add(entity::log_entry::Column::Target.contains(search)),
        );
    }
    if let Some(limit) = filter.limit {
        query = query.limit(limit);
    }
    Ok(query
        .all(db)
        .await?
        .into_iter()
        .map(LogEntryRow::from)
        .collect())
}

/// Keep the last `keep` lines and delete the older ones (spec 12 §3).
///
/// Returns how many rows were deleted.
pub async fn prune(db: &impl ConnectionTrait, keep: u64) -> Result<u64> {
    if keep == 0 {
        return Ok(0);
    }
    let boundary = entity::log_entry::Entity::find()
        .order_by_desc(entity::log_entry::Column::Id)
        .offset(keep - 1)
        .one(db)
        .await?;
    let Some(boundary) = boundary else {
        return Ok(0);
    };
    let deleted = entity::log_entry::Entity::delete_many()
        .filter(entity::log_entry::Column::Id.lt(boundary.id))
        .exec(db)
        .await?;
    Ok(deleted.rows_affected)
}

/// Delete every line (the Activity page's "Clear the log" — nothing else does
/// this).
pub async fn clear(db: &DatabaseConnection) -> Result<u64> {
    Ok(entity::log_entry::Entity::delete_many()
        .exec(db)
        .await?
        .rows_affected)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::testing::memory_db;
    use chrono::TimeZone as _;

    fn instant(second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, second)
            .single()
            .unwrap()
    }

    async fn seed(db: &DatabaseConnection) {
        insert(
            db,
            &[
                NewEntry::new(
                    instant(0),
                    Level::Info,
                    "autosched_app::jobs",
                    "run started",
                    Some(7),
                ),
                NewEntry::new(
                    instant(1),
                    Level::Warn,
                    "autosched_worklog",
                    "invalid line 4",
                    Some(7),
                ),
                NewEntry::new(
                    instant(2),
                    Level::Error,
                    "autosched_linear",
                    "429 rate limited",
                    None,
                ),
            ],
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_level_filter_keeps_the_levels_at_or_above_it() {
        let db = memory_db().await;
        seed(&db).await;

        let all = list(&db, &LogFilter::new()).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].level, "ERROR", "newest first");

        let warnings = list(&db, &LogFilter::new().min_level(Level::Warn))
            .await
            .unwrap();
        assert_eq!(warnings.len(), 2);
        assert!(warnings.iter().all(|row| row.level != "INFO"));

        let errors = list(&db, &LogFilter::new().min_level(Level::Error))
            .await
            .unwrap();
        assert_eq!(errors.len(), 1);
    }

    #[tokio::test]
    async fn lines_can_be_filtered_by_run_and_searched() {
        let db = memory_db().await;
        seed(&db).await;

        let run = list(&db, &LogFilter::new().job_run_id(7)).await.unwrap();
        assert_eq!(
            run.len(),
            2,
            "the startup line of the run is not one of them"
        );

        let searched = list(&db, &LogFilter::new().search("invalid"))
            .await
            .unwrap();
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].target, "autosched_worklog");

        let by_target = list(&db, &LogFilter::new().search("autosched_linear"))
            .await
            .unwrap();
        assert_eq!(by_target.len(), 1);

        // An empty search is no search at all, not "match nothing".
        let blank = list(&db, &LogFilter::new().search("  ")).await.unwrap();
        assert_eq!(blank.len(), 3);
    }

    #[tokio::test]
    async fn pruning_keeps_the_newest_lines() {
        let db = memory_db().await;
        seed(&db).await;

        assert_eq!(prune(&db, 2).await.unwrap(), 1);
        let left = list(&db, &LogFilter::new()).await.unwrap();
        assert_eq!(left.len(), 2);

        // Clearing empties the table.
        assert_eq!(clear(&db).await.unwrap(), 2);
        assert!(list(&db, &LogFilter::new()).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_empty_batch_writes_nothing() {
        let db = memory_db().await;
        assert_eq!(insert(&db, &[]).await.unwrap(), 0);
    }
}
