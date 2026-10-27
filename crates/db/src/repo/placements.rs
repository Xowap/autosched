//! `placement` repository — which bucket a work sequence lives in.
//!
//! A placement is keyed by the root issue of the work sequence. `bucket_id`
//! `None` means the implicit root bucket.

use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, DatabaseConnection, QueryOrder, Set, TransactionTrait};

use crate::entity;
use crate::error::Result;
use crate::position;
use crate::row::PlacementRow;

/// Every placement, ordered by bucket then position.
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

/// The placement of one sequence, if it is placed at all.
pub async fn get<C>(db: &C, issue_id: &str) -> Result<Option<PlacementRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::placement::Entity::find_by_id(issue_id.to_owned())
        .one(db)
        .await?
        .map(PlacementRow::from))
}

/// Place — or move — a sequence in `bucket_id` at an explicit `position`
/// (computed by the caller with [`crate::position::between`]).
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
    Ok(PlacementRow {
        issue_id: issue_id.to_owned(),
        bucket_id,
        position,
        placed_at: now,
    })
}

/// Append a sequence at the end of `bucket_id`.
pub async fn append<C>(
    db: &C,
    issue_id: &str,
    bucket_id: Option<i32>,
    now: DateTimeUtc,
) -> Result<PlacementRow>
where
    C: ConnectionTrait,
{
    let siblings = in_bucket(db, bucket_id).await?;
    let position = append_position(&siblings, bucket_id);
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

/// Renumber the placements of `bucket_id` in the given order, using positions
/// `1.0, 2.0, ...`. Sequences that are not in that bucket are ignored.
pub async fn reorder(
    db: &DatabaseConnection,
    bucket_id: Option<i32>,
    ordered_issue_ids: &[String],
    now: DateTimeUtc,
) -> Result<u64> {
    let ordered_issue_ids = ordered_issue_ids.to_vec();
    let moved = db
        .transaction::<_, _, crate::error::Error>(|txn| {
            Box::pin(async move {
                let mut moved = 0;
                for (index, issue_id) in ordered_issue_ids.iter().enumerate() {
                    let position = (index + 1) as f64 * position::STEP;
                    let query = entity::placement::Entity::update_many()
                        .set(entity::placement::ActiveModel {
                            position: Set(position),
                            placed_at: Set(now),
                            ..Default::default()
                        })
                        .filter(entity::placement::Column::IssueId.eq(issue_id.as_str()));
                    let query = match bucket_id {
                        Some(bucket_id) => {
                            query.filter(entity::placement::Column::BucketId.eq(bucket_id))
                        }
                        None => query.filter(entity::placement::Column::BucketId.is_null()),
                    };
                    moved += query.exec(txn).await?.rows_affected;
                }
                Ok(moved)
            })
        })
        .await?;
    Ok(moved)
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

/// Position to append a placement inside `bucket_id` (last sibling + 1, or
/// 1.0 when the bucket is empty).
pub fn append_position(all: &[PlacementRow], bucket_id: Option<i32>) -> f64 {
    let last = all
        .iter()
        .filter(|placement| placement.bucket_id == bucket_id)
        .map(|placement| placement.position)
        .reduce(f64::max);
    position::append(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placement(issue_id: &str, bucket_id: Option<i32>, position: f64) -> PlacementRow {
        PlacementRow {
            issue_id: issue_id.to_owned(),
            bucket_id,
            position,
            placed_at: DateTimeUtc::from_timestamp(0, 0).expect("epoch"),
        }
    }

    #[test]
    fn append_position_is_per_bucket() {
        let all = vec![
            placement("KFF-1", None, 1.0),
            placement("KFF-2", None, 2.5),
            placement("KFF-3", Some(7), 4.0),
        ];
        assert_eq!(append_position(&all, None), 3.5);
        assert_eq!(append_position(&all, Some(7)), 5.0);
        assert_eq!(append_position(&all, Some(8)), 1.0);
    }
}
