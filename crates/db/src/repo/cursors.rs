//! `ingest_cursor` repository — where each source left off.
//!
//! `position` is opaque to this crate: the local work-report ingestion stores
//! a JSON map of file → byte offset, the remote one whatever it needs.

use sea_orm::entity::prelude::*;
use sea_orm::{QueryOrder, Set};

use crate::entity;
use crate::error::Result;
use crate::row::IngestCursorRow;

/// Cursor position of a source, if it has one.
pub async fn get<C>(db: &C, source: &str) -> Result<Option<String>>
where
    C: ConnectionTrait,
{
    Ok(entity::ingest_cursor::Entity::find_by_id(source.to_owned())
        .one(db)
        .await?
        .map(|model| model.position))
}

/// Set (upsert) the cursor position of a source.
pub async fn set<C>(
    db: &C,
    source: &str,
    position: &str,
    now: DateTimeUtc,
) -> Result<IngestCursorRow>
where
    C: ConnectionTrait,
{
    let active = entity::ingest_cursor::ActiveModel {
        source: Set(source.to_owned()),
        position: Set(position.to_owned()),
        updated_at: Set(now),
    };
    entity::ingest_cursor::Entity::insert(active)
        .on_conflict(
            sea_orm::sea_query::OnConflict::column(entity::ingest_cursor::Column::Source)
                .update_columns([
                    entity::ingest_cursor::Column::Position,
                    entity::ingest_cursor::Column::UpdatedAt,
                ])
                .to_owned(),
        )
        .exec_without_returning(db)
        .await?;

    Ok(IngestCursorRow {
        source: source.to_owned(),
        position: position.to_owned(),
        updated_at: now,
    })
}

/// Every cursor, ordered by source.
pub async fn all<C>(db: &C) -> Result<Vec<IngestCursorRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::ingest_cursor::Entity::find()
        .order_by_asc(entity::ingest_cursor::Column::Source)
        .all(db)
        .await?
        .into_iter()
        .map(IngestCursorRow::from)
        .collect())
}

/// Remove a cursor (e.g. when a source is dropped from the config). Returns
/// whether a row was deleted.
pub async fn remove<C>(db: &C, source: &str) -> Result<bool>
where
    C: ConnectionTrait,
{
    let result = entity::ingest_cursor::Entity::delete_by_id(source.to_owned())
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}
