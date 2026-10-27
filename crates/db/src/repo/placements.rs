//! `placement` repository — which bucket a work sequence lives in.
//!
//! A placement is keyed by the root issue of the work sequence. `bucket_id`
//! `None` means the implicit root bucket. A placement shares its parent's
//! position space with the parent's child buckets (docs/spec/04 §Inputs), so
//! the positions come from [`crate::repo::tree`] or from
//! [`crate::position::between`] of two adjacent children.

use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, QueryOrder, Set};

use crate::entity;
use crate::error::Result;
use crate::repo::tree;
use crate::row::PlacementRow;

/// Every placement, ordered by bucket (the implicit root first) then position.
pub async fn list<C>(db: &C) -> Result<Vec<PlacementRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::placement::Entity::find()
        .order_by_asc(entity::placement::Column::BucketId)
        .order_by_asc(entity::placement::Column::Position)
        .order_by_asc(entity::placement::Column::IssueId)
        .all(db)
        .await?
        .into_iter()
        .map(PlacementRow::from)
        .collect())
}

/// Placements inside `bucket_id` (`None` = implicit root), in position order.
pub async fn in_bucket<C>(db: &C, bucket_id: Option<i32>) -> Result<Vec<PlacementRow>>
where
    C: ConnectionTrait,
{
    let query = entity::placement::Entity::find();
    let query = match bucket_id {
        Some(bucket_id) => query.filter(entity::placement::Column::BucketId.eq(bucket_id)),
        None => query.filter(entity::placement::Column::BucketId.is_null()),
    };
    Ok(query
        .order_by_asc(entity::placement::Column::Position)
        .order_by_asc(entity::placement::Column::IssueId)
        .all(db)
        .await?
        .into_iter()
        .map(PlacementRow::from)
        .collect())
}

/// Place — or move — a sequence in `bucket_id` at an explicit `position`
/// (computed by the caller with [`crate::position::between`] over the parent's
/// children of both tables, so it collides with none of them, or by
/// [`crate::repo::tree::reorder`] when they leave no room).
pub async fn place<C>(
    db: &C,
    issue_id: &str,
    bucket_id: Option<i32>,
    position: f64,
    now: DateTimeUtc,
) -> Result<PlacementRow>
where
    C: ConnectionTrait,
{
    write(db, issue_id, bucket_id, position, now).await?;
    Ok(PlacementRow {
        issue_id: issue_id.to_owned(),
        bucket_id,
        position,
        placed_at: now,
    })
}

/// The `placement` write of one sequence: the row of `issue_id` takes
/// `bucket_id` and `position`, whether it is already placed somewhere or not.
///
/// One statement — an upsert on `issue_id` — so a sequence assigned from triage
/// (no row at all yet) and a sequence moved between buckets are the same write,
/// and a renumbering that holds a sequence with no row yet
/// ([`crate::repo::tree::reorder`]) creates it in the same transaction.
pub(crate) async fn write<C>(
    db: &C,
    issue_id: &str,
    bucket_id: Option<i32>,
    position: f64,
    now: DateTimeUtc,
) -> Result<()>
where
    C: ConnectionTrait,
{
    let active = entity::placement::ActiveModel {
        issue_id: Set(issue_id.to_owned()),
        bucket_id: Set(bucket_id),
        position: Set(position),
        placed_at: Set(now),
    };
    entity::placement::Entity::insert(active)
        .on_conflict(
            sea_orm::sea_query::OnConflict::column(entity::placement::Column::IssueId)
                .update_columns([
                    entity::placement::Column::BucketId,
                    entity::placement::Column::Position,
                    entity::placement::Column::PlacedAt,
                ])
                .to_owned(),
        )
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// Append a sequence at the end of `bucket_id`, after its child buckets too
/// (docs/spec/04 §Inputs).
pub async fn append<C>(
    db: &C,
    issue_id: &str,
    bucket_id: Option<i32>,
    now: DateTimeUtc,
) -> Result<PlacementRow>
where
    C: ConnectionTrait,
{
    let position = tree::append_position(db, bucket_id).await?;
    place(db, issue_id, bucket_id, position, now).await
}

/// Remove a placement (context menu "Move to triage"). Returns whether a row
/// was deleted.
pub async fn remove<C>(db: &C, issue_id: &str) -> Result<bool>
where
    C: ConnectionTrait,
{
    let result = entity::placement::Entity::delete_by_id(issue_id.to_owned())
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Ids of every placed sequence — the triage set excludes them.
pub async fn placed_issue_ids<C>(db: &C) -> Result<Vec<String>>
where
    C: ConnectionTrait,
{
    Ok(entity::placement::Entity::find()
        .order_by_asc(entity::placement::Column::IssueId)
        .all(db)
        .await?
        .into_iter()
        .map(|model| model.issue_id)
        .collect())
}
