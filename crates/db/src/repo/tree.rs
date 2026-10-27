//! Ordering of the bucket tree's children.
//!
//! Buckets and placements live in two tables but form *one* sibling order
//! (`docs/spec/04` §Inputs): the tree interleaves them by `position`, breaking
//! ties by kind. A renumbering therefore has to number both tables in a single
//! index space, inside one transaction — renumbering each table on its own
//! would give every bucket the same positions as every placement and lose the
//! interleaving.

use sea_orm::entity::prelude::*;
use sea_orm::{DatabaseConnection, Set, TransactionTrait};

use crate::entity;
use crate::error::{Error, Result};
use crate::position;

/// One child of a bucket row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildRef {
    /// A bucket, by id.
    Bucket(i32),
    /// A placed sequence, by the root issue id of its work sequence (spec 03).
    Placement(String),
}

/// Make `order` the children of `parent_id` (`None` = the implicit root),
/// numbered `1.0, 2.0, …` in one index space and one transaction.
///
/// Every listed row is written, so this both renumbers a sibling list and
/// moves the one row a drag & drop brought into it. Call it when
/// [`crate::position::between`] reports that two neighbours leave no room, or
/// after a multi-element drag & drop.
pub async fn reorder(
    db: &DatabaseConnection,
    parent_id: Option<i32>,
    order: &[ChildRef],
    now: DateTimeUtc,
) -> Result<()> {
    let order = order.to_vec();
    db.transaction::<_, _, Error>(|txn| {
        Box::pin(async move {
            for (child, position) in order.iter().zip(position::spaced(order.len())) {
                match child {
                    ChildRef::Bucket(id) => {
                        entity::bucket::Entity::update_many()
                            .set(entity::bucket::ActiveModel {
                                parent_id: Set(parent_id),
                                position: Set(position),
                                updated_at: Set(now),
                                ..Default::default()
                            })
                            .filter(entity::bucket::Column::Id.eq(*id))
                            .exec(txn)
                            .await?;
                    }
                    ChildRef::Placement(issue_id) => {
                        entity::placement::Entity::update_many()
                            .set(entity::placement::ActiveModel {
                                bucket_id: Set(parent_id),
                                position: Set(position),
                                placed_at: Set(now),
                                ..Default::default()
                            })
                            .filter(entity::placement::Column::IssueId.eq(issue_id.as_str()))
                            .exec(txn)
                            .await?;
                    }
                }
            }
            Ok(())
        })
    })
    .await?;
    Ok(())
}
