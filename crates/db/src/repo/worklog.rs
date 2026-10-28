//! `work_event` / `work_interval` repository.
//!
//! Work events are idempotent: ingestion may re-read a file, so
//! [`insert_events`] keeps one row per id `<machine>:<event_id>` and only
//! rewrites it when the incoming confidence is higher than the stored one
//! (spec 05 §5 — a marker first seen as a low-confidence mention is upgraded
//! once the session title is known). Intervals are derived and fully
//! recomputable, so [`replace_intervals`] wipes and rewrites them in one
//! transaction (docs/spec/05-work-reports.md §5).
//!
//! Both repos speak the `autosched-core` types of the JSONL contract
//! ([`WorkEvent`], [`WorkInterval`]); this module only maps them to columns.

use sea_orm::entity::prelude::*;
use sea_orm::sea_query::{Alias, Expr, ExprTrait as _, OnConflict};
use sea_orm::{
    DatabaseConnection, QueryOrder, QuerySelect, QueryTrait as _, Set, TransactionTrait,
};
use serde::Serialize;

use autosched_core::worklog::{
    EventKind, MANUAL_SESSION, MarkerSource, Role, WorkEvent, WorkInterval,
};

use crate::entity;
use crate::error::{Error, Result};

/// Work events have 11 columns; keep the statement well under SQLite's
/// parameter limit.
const EVENT_BATCH: usize = 50;
/// Intervals have 7 columns.
const INTERVAL_BATCH: usize = 100;
/// Sessions deleted in one statement (`IN (…)`).
const SESSION_BATCH: usize = 500;

/// One machine's work events, as the Activity page's health card shows them
/// (`docs/spec/12-application.md` §3: "machines seen and their last event").
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MachineSummary {
    /// The machine the events came from.
    pub machine: String,
    /// How many events it produced.
    pub events: u64,
    /// Its last event.
    pub last: DateTimeUtc,
}

/// Every machine that produced work events, with its event count and its last
/// event, oldest machine name first.
pub async fn machines<C>(db: &C) -> Result<Vec<MachineSummary>>
where
    C: ConnectionTrait,
{
    let rows = entity::work_event::Entity::find()
        .select_only()
        .column(entity::work_event::Column::Machine)
        .column_as(entity::work_event::Column::Id.count(), "events")
        .column_as(entity::work_event::Column::Ts.max(), "last")
        .group_by(entity::work_event::Column::Machine)
        .order_by_asc(entity::work_event::Column::Machine)
        .into_tuple::<(String, i64, DateTimeUtc)>()
        .all(db)
        .await?;

    Ok(rows
        .into_iter()
        .map(|(machine, events, last)| MachineSummary {
            machine,
            events: u64::try_from(events).unwrap_or(0),
            last,
        })
        .collect())
}

/// Insert work events, ignoring the ones already stored.
///
/// A second event with the same id `<machine>:<event_id>` **upgrades** the
/// stored row when its confidence is higher (spec 05 §5): the same marker can
/// arrive first as a low-confidence mention and later, once the session title
/// is known, as a real one — the highest confidence wins. Everything else
/// about an event is a function of its id (spec 05 §1), so an upgrade rewrites
/// the whole row.
///
/// Returns the number of rows written: rows inserted plus rows whose
/// confidence was upgraded (a re-read of a file writes nothing).
pub async fn insert_events(db: &DatabaseConnection, events: &[WorkEvent]) -> Result<usize> {
    let mut written = 0;
    for chunk in events.chunks(EVENT_BATCH) {
        let models: Vec<entity::work_event::ActiveModel> = chunk
            .iter()
            .map(event_active_model)
            .collect::<Result<_>>()?;
        let written_rows = entity::work_event::Entity::insert_many(models)
            .on_conflict(confidence_upgrade())
            .exec_without_returning(db)
            .await?;
        written += written_rows as usize;
    }
    Ok(written)
}

/// Delete every stored event of one session and report how many rows went.
///
/// Ingestion only ever inserts (spec 05 §5, [`insert_events`]): this is for a
/// caller that recorded events of its own and must take them back — the
/// screenshot scenarios stage a marker to show what the Work log does with it
/// and put the database back afterwards.
pub async fn delete_session_events(db: &DatabaseConnection, session_id: &str) -> Result<u64> {
    delete_events_of_sessions(db, &[session_id.to_owned()]).await
}

/// Delete every stored event of the given sessions and report how many rows went
/// (spec 05 §4, re-import: see [`autosched_worklog::forget_reports`]).
///
/// Chunked: a report tree of a year of work names thousands of sessions, and
/// SQLite has a limit on the parameters of one statement.
pub async fn delete_events_of_sessions(
    db: &DatabaseConnection,
    session_ids: &[String],
) -> Result<u64> {
    let mut deleted = 0;
    for chunk in session_ids.chunks(SESSION_BATCH) {
        let rows = entity::work_event::Entity::delete_many()
            .filter(entity::work_event::Column::SessionId.is_in(chunk.iter().cloned()))
            .exec(db)
            .await?
            .rows_affected;
        deleted += rows;
    }
    Ok(deleted)
}

/// `ON CONFLICT(id) DO UPDATE SET … WHERE excluded.confidence >
/// work_event.confidence` (spec 05 §5).
///
/// The action `WHERE` keeps an already-stored, more confident event: events
/// with an equal or lower confidence change nothing at all.
fn confidence_upgrade() -> OnConflict {
    use entity::work_event::Column;
    use sea_orm::Iterable as _;

    let mut conflict = OnConflict::column(Column::Id);
    // Every other column is a copy of the incoming event (spec 05 §1), so an
    // upgrade rewrites the whole row. The list comes from the entity, not from
    // a hand-written copy of it: a new column cannot be forgotten here.
    conflict.update_columns(Column::iter().filter(|column| !matches!(column, Column::Id)));
    conflict.action_and_where(
        Expr::col((entity::work_event::Entity, Column::Confidence))
            .lt(Expr::col((Alias::new("excluded"), Column::Confidence))),
    );
    conflict
}

/// Every identifier a confident marker names, once, in identifier order
/// (`docs/spec/06-estimation.md` §7: the tickets the history backfill trains
/// on).
///
/// "Confident" is the interval rule of spec 05 §6 rule 1: markers at or above
/// the threshold the caller passes (`IntervalTuning::min_confidence`, `0.6` by
/// default). The `user_mention` markers below it are cheap remarks, not work.
pub async fn marked_tickets<C>(db: &C, min_confidence: f64) -> Result<Vec<String>>
where
    C: ConnectionTrait,
{
    let models = entity::work_event::Entity::find()
        .select_only()
        .column(entity::work_event::Column::Ticket)
        .filter(entity::work_event::Column::Kind.eq("marker"))
        .filter(entity::work_event::Column::Confidence.gte(min_confidence))
        .distinct()
        .order_by_asc(entity::work_event::Column::Ticket)
        .into_tuple::<Option<String>>()
        .all(db)
        .await?;
    Ok(models
        .into_iter()
        .flatten()
        .filter(|ticket| !ticket.trim().is_empty())
        .collect())
}

/// Every event of `machine`'s manual session, oldest first
/// (`docs/spec/08-ui.md` §Quick actions).
///
/// The application's own Start working / Stop working events are the only rows
/// this asks for, so "what is being worked on now" costs a handful of rows
/// instead of the whole history (a real report tree holds 100 k events).
pub async fn manual_events<C>(db: &C, machine: &str) -> Result<Vec<WorkEvent>>
where
    C: ConnectionTrait,
{
    let models = entity::work_event::Entity::find()
        .filter(entity::work_event::Column::Machine.eq(machine))
        .filter(entity::work_event::Column::SessionId.eq(MANUAL_SESSION))
        .order_by_asc(entity::work_event::Column::Ts)
        .order_by_asc(entity::work_event::Column::Id)
        .all(db)
        .await?;
    models.into_iter().map(event_from_model).collect()
}

/// Every stored event, oldest first.
pub async fn events<C>(db: &C) -> Result<Vec<WorkEvent>>
where
    C: ConnectionTrait,
{
    let models = entity::work_event::Entity::find()
        .order_by_asc(entity::work_event::Column::Ts)
        .order_by_asc(entity::work_event::Column::Id)
        .all(db)
        .await?;
    models.into_iter().map(event_from_model).collect()
}

/// Every event of every session that has an event in `[from, to)`, oldest
/// first (`docs/spec/14-work-log.md` §Ticket detail).
///
/// The rules of `docs/spec/05-work-reports.md` §6 are *per session* — rule 0
/// drops a session whole for its directory, rule 1 counts the tickets of a
/// message — so a caller that wants to know what the rules did with the
/// markers of a window needs the whole session, not just the events inside the
/// window. A session that has no event in the window is not loaded: what a
/// page shows is always about the window it shows.
pub async fn events_of_sessions_in<C>(
    db: &C,
    from: DateTimeUtc,
    to: DateTimeUtc,
) -> Result<Vec<WorkEvent>>
where
    C: ConnectionTrait,
{
    let sessions = entity::work_event::Entity::find()
        .select_only()
        .column(entity::work_event::Column::SessionId)
        .filter(entity::work_event::Column::Ts.gte(from))
        .filter(entity::work_event::Column::Ts.lt(to))
        .distinct()
        .into_query();

    let models = entity::work_event::Entity::find()
        .filter(entity::work_event::Column::SessionId.in_subquery(sessions))
        .order_by_asc(entity::work_event::Column::Ts)
        .order_by_asc(entity::work_event::Column::Id)
        .all(db)
        .await?;
    models.into_iter().map(event_from_model).collect()
}

/// Replace every interval with `intervals` (the whole table is recomputed
/// from [`events`]), stamped with `computed_at`. Returns
/// `(deleted, inserted)`.
pub async fn replace_intervals(
    db: &DatabaseConnection,
    intervals: &[WorkInterval],
    computed_at: DateTimeUtc,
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
                    let models: Vec<entity::work_interval::ActiveModel> = chunk
                        .iter()
                        .map(|interval| interval_active_model(interval, computed_at))
                        .collect();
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

/// Every interval, ordered by start.
pub async fn intervals<C>(db: &C) -> Result<Vec<WorkInterval>>
where
    C: ConnectionTrait,
{
    ordered_intervals(entity::work_interval::Entity::find(), db).await
}

/// Intervals of one ticket, ordered by start.
pub async fn intervals_for_ticket<C>(db: &C, ticket: &str) -> Result<Vec<WorkInterval>>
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
) -> Result<Vec<WorkInterval>>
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
) -> Result<Vec<WorkInterval>>
where
    C: ConnectionTrait,
{
    Ok(query
        .order_by_asc(entity::work_interval::Column::Start)
        .order_by_asc(entity::work_interval::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(|model| WorkInterval {
            ticket: model.ticket,
            start: model.start,
            end: model.end,
            session_id: model.session_id,
            machine: model.machine,
        })
        .collect())
}

/// Map an event to its row. `id` becomes `<machine>:<event_id>` (spec 01) and
/// `payload_json` keeps the whole JSONL line, which is what
/// [`event_from_model`] reads back; the other columns are denormalized copies
/// for indexing.
fn event_active_model(event: &WorkEvent) -> Result<entity::work_event::ActiveModel> {
    Ok(entity::work_event::ActiveModel {
        id: Set(format!("{}:{}", event.machine, event.id)),
        machine: Set(event.machine.clone()),
        kind: Set(kind_text(event.kind).to_owned()),
        ts: Set(event.ts),
        session_id: Set(event.session_id.clone()),
        parent_session_id: Set(event.parent_session_id.clone()),
        ticket: Set(event.ticket.clone()),
        role: Set(event.role.map(role_text).map(str::to_owned)),
        source: Set(event.source.map(source_text).map(str::to_owned)),
        confidence: Set(event.confidence),
        payload_json: Set(serde_json::to_string(event)?),
    })
}

/// Read an event back from its stored JSONL line.
fn event_from_model(model: entity::work_event::Model) -> Result<WorkEvent> {
    WorkEvent::from_jsonl_line(&model.payload_json).map_err(Error::from)
}

/// Build the `ActiveModel` of an interval, leaving the auto-incremented `id`
/// to the database.
fn interval_active_model(
    interval: &WorkInterval,
    computed_at: DateTimeUtc,
) -> entity::work_interval::ActiveModel {
    entity::work_interval::ActiveModel {
        id: sea_orm::NotSet,
        ticket: Set(interval.ticket.clone()),
        start: Set(interval.start),
        end: Set(interval.end),
        machine: Set(interval.machine.clone()),
        session_id: Set(interval.session_id.clone()),
        computed_at: Set(computed_at),
    }
}

/// `kind` column text (the JSONL contract of spec 05 §1).
fn kind_text(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Activity => "activity",
        EventKind::Marker => "marker",
        EventKind::End => "end",
    }
}

/// `role` column text.
fn role_text(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

/// `source` column text: the contract's own name of the source (spec 05 §1),
/// which is what the Work log shows a reader.
fn source_text(source: MarkerSource) -> &'static str {
    source.wire_name()
}
