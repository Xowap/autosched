//! `bucket` repository.
//!
//! Rules that bind every write path (docs/spec/01-data-model.md,
//! docs/spec/08-ui.md §Work buckets):
//!
//! * `weight` is `0..=1000` — enforced by a `CHECK` in the schema, validated
//!   here as well so callers get [`Error::InvalidWeight`] instead of a SQL
//!   error.
//! * A bucket can never be moved into itself or into one of its descendants —
//!   [`Error::BucketCycle`].
//! * Deleting a bucket never cascades: its children buckets and its
//!   placements are re-parented to its parent in one transaction.
//!
//! A bucket and a placement of the same parent share one position space
//! (docs/spec/04 §Inputs): the positions of every write path come from
//! [`crate::repo::tree`] or from [`crate::position::between`] of two adjacent
//! children.

use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, DatabaseConnection, QueryOrder, Set, TransactionTrait};

use crate::entity;
use crate::error::{Error, Result};
use crate::repo::tree;
use crate::row::BucketRow;

/// Highest weight accepted by the `CHECK` constraint.
pub const MAX_WEIGHT: i32 = 1000;
/// Lowest weight accepted by the `CHECK` constraint (`0` kills the bucket).
pub const MIN_WEIGHT: i32 = 0;
/// Weight of a newly created bucket.
pub const DEFAULT_WEIGHT: i32 = 10;

/// Every bucket, ordered by position then id.
pub async fn list<C>(db: &C) -> Result<Vec<BucketRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::bucket::Entity::find()
        .order_by_asc(entity::bucket::Column::Position)
        .order_by_asc(entity::bucket::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(BucketRow::from)
        .collect())
}

/// Children of `parent_id` (`None` = implicit root), ordered by position then
/// id.
pub async fn children<C>(db: &C, parent_id: Option<i32>) -> Result<Vec<BucketRow>>
where
    C: ConnectionTrait,
{
    let query = entity::bucket::Entity::find();
    let query = match parent_id {
        Some(parent_id) => query.filter(entity::bucket::Column::ParentId.eq(parent_id)),
        None => query.filter(entity::bucket::Column::ParentId.is_null()),
    };
    Ok(query
        .order_by_asc(entity::bucket::Column::Position)
        .order_by_asc(entity::bucket::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(BucketRow::from)
        .collect())
}

/// Look a bucket up by id.
pub async fn get<C>(db: &C, id: i32) -> Result<Option<BucketRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::bucket::Entity::find_by_id(id)
        .one(db)
        .await?
        .map(BucketRow::from))
}

/// Look a bucket up by id, failing with [`Error::BucketNotFound`].
pub async fn require<C>(db: &C, id: i32) -> Result<BucketRow>
where
    C: ConnectionTrait,
{
    get(db, id).await?.ok_or(Error::BucketNotFound(id))
}

/// Create a bucket inside `parent_id`, appended last among its siblings —
/// buckets and placements together (docs/spec/04 §Inputs).
pub async fn create(
    db: &DatabaseConnection,
    parent_id: Option<i32>,
    name: &str,
    now: DateTimeUtc,
) -> Result<BucketRow> {
    let active = entity::bucket::ActiveModel {
        parent_id: Set(parent_id),
        name: Set(name.to_owned()),
        weight: Set(DEFAULT_WEIGHT),
        position: Set(tree::append_position(db, parent_id).await?),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    let inserted = entity::bucket::Entity::insert(active).exec(db).await?;
    require(db, inserted.last_insert_id).await
}

/// Rename a bucket.
pub async fn rename(
    db: &DatabaseConnection,
    id: i32,
    name: &str,
    now: DateTimeUtc,
) -> Result<BucketRow> {
    let mut active: entity::bucket::ActiveModel = (&require(db, id).await?).into();
    active.name = Set(name.to_owned());
    active.updated_at = Set(now);
    Ok(active.update(db).await?.into())
}

/// Set a bucket's weight; fails with [`Error::InvalidWeight`] outside
/// `0..=1000`.
pub async fn set_weight(
    db: &DatabaseConnection,
    id: i32,
    weight: i32,
    now: DateTimeUtc,
) -> Result<BucketRow> {
    check_weight(weight)?;
    let mut active: entity::bucket::ActiveModel = (&require(db, id).await?).into();
    active.weight = Set(weight);
    active.updated_at = Set(now);
    Ok(active.update(db).await?.into())
}

/// Reject a weight outside `MIN_WEIGHT..=MAX_WEIGHT`, so callers that must
/// validate an argument before they write anything share one rule with
/// [`set_weight`].
pub fn check_weight(weight: i32) -> Result<()> {
    if (MIN_WEIGHT..=MAX_WEIGHT).contains(&weight) {
        Ok(())
    } else {
        Err(Error::InvalidWeight(weight))
    }
}

/// Move a bucket inside `new_parent`, appended last among its new siblings —
/// buckets and placements together (docs/spec/04 §Inputs).
///
/// Fails with [`Error::BucketCycle`] when `new_parent` is the bucket itself or
/// one of its descendants.
pub async fn move_bucket(
    db: &DatabaseConnection,
    id: i32,
    new_parent: Option<i32>,
    now: DateTimeUtc,
) -> Result<BucketRow> {
    let position = tree::append_position(db, new_parent).await?;
    move_bucket_to(db, id, new_parent, position, now).await
}

/// Move a bucket inside `new_parent` at an explicit `position` (computed by
/// the caller with [`crate::position::between`] over the parent's children of
/// both tables, so it collides with none of them, or by
/// [`crate::repo::tree::reorder`] when they leave no room).
///
/// Fails with [`Error::BucketCycle`] when `new_parent` is the bucket itself or
/// one of its descendants.
pub async fn move_bucket_to(
    db: &DatabaseConnection,
    id: i32,
    new_parent: Option<i32>,
    position: f64,
    now: DateTimeUtc,
) -> Result<BucketRow> {
    let all = list(db).await?;
    check_cycle(&all, id, new_parent)?;

    let mut active: entity::bucket::ActiveModel = (&require(db, id).await?).into();
    active.parent_id = Set(new_parent);
    active.position = Set(position);
    active.updated_at = Set(now);
    Ok(active.update(db).await?.into())
}

/// Delete a bucket. Its children buckets and its placements move to its
/// parent — after the children the parent already has, in their own order, with
/// positions of their own (docs/spec/04 §Inputs: one position space per bucket)
/// — then the bucket row is removed, all in one transaction.
pub async fn delete(db: &DatabaseConnection, id: i32, now: DateTimeUtc) -> Result<()> {
    db.transaction::<_, _, Error>(|txn| {
        Box::pin(async move {
            let parent_id = require(txn, id).await?.parent_id;
            let children = tree::children(txn, Some(id)).await?;
            tree::append_children(txn, parent_id, &children, now).await?;
            entity::bucket::Entity::delete_by_id(id).exec(txn).await?;
            Ok(())
        })
    })
    .await?;
    Ok(())
}

/// Ids of every descendant of `id` (children, grandchildren, ...), excluding
/// `id` itself.
pub fn subtree_ids(all: &[BucketRow], id: i32) -> Vec<i32> {
    let mut result = Vec::new();
    let mut queue = vec![id];
    let mut seen = std::collections::HashSet::from([id]);
    while let Some(node) = queue.pop() {
        for child in all.iter().filter(|bucket| bucket.parent_id == Some(node)) {
            if seen.insert(child.id) {
                result.push(child.id);
                queue.push(child.id);
            }
        }
    }
    result
}

/// [`Error::BucketCycle`] when `new_parent` is `id` or a descendant of `id`.
fn check_cycle(all: &[BucketRow], id: i32, new_parent: Option<i32>) -> Result<()> {
    let Some(target) = new_parent else {
        return Ok(());
    };
    if target == id || subtree_ids(all, id).contains(&target) {
        return Err(Error::BucketCycle { bucket: id, target });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(id: i32, parent_id: Option<i32>, position: f64) -> BucketRow {
        BucketRow {
            id,
            parent_id,
            name: format!("bucket {id}"),
            weight: DEFAULT_WEIGHT,
            position,
            created_at: DateTimeUtc::from_timestamp(0, 0).expect("epoch"),
            updated_at: DateTimeUtc::from_timestamp(0, 0).expect("epoch"),
        }
    }

    // root
    //  ├── 1
    //  │    ├── 3
    //  │    └── 4
    //  └── 2
    fn tree() -> Vec<BucketRow> {
        vec![
            bucket(1, None, 1.0),
            bucket(2, None, 2.0),
            bucket(3, Some(1), 1.0),
            bucket(4, Some(1), 2.0),
        ]
    }

    #[test]
    fn subtree_lists_descendants_only() {
        assert_eq!(subtree_ids(&tree(), 1), vec![3, 4]);
        assert_eq!(subtree_ids(&tree(), 2), Vec::<i32>::new());
    }

    #[test]
    fn cycle_check_refuses_self_and_descendants() {
        let all = tree();
        assert!(matches!(
            check_cycle(&all, 1, Some(1)),
            Err(Error::BucketCycle {
                bucket: 1,
                target: 1
            })
        ));
        assert!(matches!(
            check_cycle(&all, 1, Some(3)),
            Err(Error::BucketCycle {
                bucket: 1,
                target: 3
            })
        ));
    }

    #[test]
    fn cycle_check_allows_unrelated_and_root_moves() {
        let all = tree();
        assert!(check_cycle(&all, 1, Some(2)).is_ok());
        assert!(check_cycle(&all, 1, None).is_ok());
        assert!(check_cycle(&all, 3, Some(1)).is_ok());
    }
}
