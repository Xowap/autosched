//! `work_event` / `work_interval` repository.
//!
//! Work events are append-only and idempotent: ingestion may re-read a file,
//! so [`insert_events`] ignores rows whose `id` (`<machine>:<event_id>`)
//! already exists. Intervals are derived and fully recomputable, so
//! [`replace_intervals`] wipes and rewrites them in one transaction
//! (docs/spec/05-work-reports.md §5).

use sea_orm::entity::prelude::*;
use sea_orm::{DatabaseConnection, QueryOrder, Set, TransactionTrait, TryInsertResult};

use crate::entity;
use crate::error::{Error, Result};
use crate::row::{WorkEventRow, WorkIntervalRow};

/// Work events have 11 columns; keep the statement well under SQLite's
/// parameter limit.
const EVENT_BATCH: usize = 50;
/// Intervals have 7 columns.
const INTERVAL_BATCH: usize = 100;

/// Insert work events, ignoring the ones already stored. Returns the number
/// of rows actually inserted.
pub async fn insert_events(db: &DatabaseConnection, events: &[WorkEventRow]) -> Result<usize> {
    let mut inserted = 0;
    for chunk in events.chunks(EVENT_BATCH) {
        let models: Vec<entity::work_event::ActiveModel> = chunk.iter().map(Into::into).collect();
        let result = entity::work_event::Entity::insert_many(models)
            .on_conflict_do_nothing_on([entity::work_event::Column::Id])
            .exec_without_returning(db)
            .await?;
        if let TryInsertResult::Inserted(rows) = result {
            inserted += rows as usize;
        }
    }
    Ok(inserted)
}

/// Every stored event, oldest first.
pub async fn events<C>(db: &C) -> Result<Vec<WorkEventRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::work_event::Entity::find()
        .order_by_asc(entity::work_event::Column::Ts)
        .order_by_asc(entity::work_event::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(WorkEventRow::from)
        .collect())
}

/// Events at or after `from`, oldest first.
pub async fn events_since<C>(db: &C, from: DateTimeUtc) -> Result<Vec<WorkEventRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::work_event::Entity::find()
        .filter(entity::work_event::Column::Ts.gte(from))
        .order_by_asc(entity::work_event::Column::Ts)
        .order_by_asc(entity::work_event::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(WorkEventRow::from)
        .collect())
}

/// Number of stored events.
pub async fn event_count<C>(db: &C) -> Result<u64>
where
    C: ConnectionTrait,
{
    Ok(entity::work_event::Entity::find().count(db).await?)
}

/// Replace every interval with `intervals` (the whole table is recomputed
/// from [`events`]). Returns `(deleted, inserted)`.
pub async fn replace_intervals(
    db: &DatabaseConnection,
    intervals: &[WorkIntervalRow],
) -> Result<(u64, u64)> {
    let intervals = intervals.to_vec();
    let result = db
        .transaction::<_, _, Error>(|txn| {
            Box::pin(async move {
                let deleted = entity::work_interval::Entity::delete_many()
                    .exec(txn)
                    .await?
                    .rows_affected;

                let mut inserted = 0;
                for chunk in intervals.chunks(INTERVAL_BATCH) {
                    let models: Vec<entity::work_interval::ActiveModel> =
                        chunk.iter().map(interval_active_model).collect();
                    inserted += entity::work_interval::Entity::insert_many(models)
                        .exec_without_returning(txn)
                        .await?;
                }

                Ok((deleted, inserted))
            })
        })
        .await?;
    Ok(result)
}

/// Build the `ActiveModel` of an interval, leaving the auto-incremented `id`
/// to the database.
fn interval_active_model(row: &WorkIntervalRow) -> entity::work_interval::ActiveModel {
    entity::work_interval::ActiveModel {
        id: sea_orm::NotSet,
        ticket: Set(row.ticket.clone()),
        start: Set(row.start),
        end: Set(row.end),
        machine: Set(row.machine.clone()),
        session_id: Set(row.session_id.clone()),
        computed_at: Set(row.computed_at),
    }
}

/// Every interval, ordered by start.
pub async fn intervals<C>(db: &C) -> Result<Vec<WorkIntervalRow>>
where
    C: ConnectionTrait,
{
    ordered_intervals(entity::work_interval::Entity::find(), db).await
}

/// Intervals of one ticket, ordered by start.
pub async fn intervals_for_ticket<C>(db: &C, ticket: &str) -> Result<Vec<WorkIntervalRow>>
where
    C: ConnectionTrait,
{
    let query = entity::work_interval::Entity::find()
        .filter(entity::work_interval::Column::Ticket.eq(ticket));
    ordered_intervals(query, db).await
}

/// Intervals overlapping `[from, to)`, ordered by start.
pub async fn intervals_between<C>(
    db: &C,
    from: DateTimeUtc,
    to: DateTimeUtc,
) -> Result<Vec<WorkIntervalRow>>
where
    C: ConnectionTrait,
{
    let query = entity::work_interval::Entity::find()
        .filter(entity::work_interval::Column::Start.lt(to))
        .filter(entity::work_interval::Column::End.gt(from));
    ordered_intervals(query, db).await
}

async fn ordered_intervals<C>(
    query: Select<entity::work_interval::Entity>,
    db: &C,
) -> Result<Vec<WorkIntervalRow>>
where
    C: ConnectionTrait,
{
    query
        .order_by_asc(entity::work_interval::Column::Start)
        .order_by_asc(entity::work_interval::Column::Id)
        .all(db)
        .await
        .map(|rows| rows.into_iter().map(WorkIntervalRow::from).collect())
        .map_err(crate::error::Error::from)
}
