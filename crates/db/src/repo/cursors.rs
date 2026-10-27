//! `ingest_cursor` repository — where each source left off.
//!
//! `position` is opaque to this crate: the local work-report ingestion stores
//! a JSON map of file → byte offset, the remote one whatever it needs.

use sea_orm::Set;
use sea_orm::entity::prelude::*;

use crate::entity;
use crate::error::Result;

/// Cursor position of a source, if it has one.
pub async fn get<C>(db: &C, source: &str) -> Result<Option<String>>
where
    C: ConnectionTrait,
{
    Ok(get_with_updated_at(db, source)
        .await?
        .map(|(position, _)| position))
}

/// Cursor position of a source plus the instant it was written, if it has one.
///
/// Ingestion uses the timestamp to tell an appended file from one that was
/// regenerated from scratch (docs/spec/05-work-reports.md §5).
pub async fn get_with_updated_at<C>(db: &C, source: &str) -> Result<Option<(String, DateTimeUtc)>>
where
    C: ConnectionTrait,
{
    Ok(entity::ingest_cursor::Entity::find_by_id(source.to_owned())
        .one(db)
        .await?
        .map(|model| (model.position, model.updated_at)))
}

/// Set (upsert) the cursor position of a source.
pub async fn set<C>(db: &C, source: &str, position: &str, now: DateTimeUtc) -> Result<()>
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
    Ok(())
}
