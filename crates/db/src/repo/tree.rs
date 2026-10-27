//! Ordering of the bucket tree's children.
//!
//! Buckets and placements live in two tables but form *one* sibling order with
//! *one* position space (`docs/spec/04` §Inputs): a child of a bucket is
//! ordered by its `position`, and no two children of the same parent — bucket
//! or placement — share one. Every write that puts a child into a parent takes
//! its position from here:
//!
//! * [`append_position`] — the end of the queue, for a new or moved child.
//! * [`append_children`] — the end of the queue for several children at once
//!   ([`crate::repo::buckets::delete`] re-parents with it).
//! * [`reorder`] — a whole sibling list, renumbered in one index space.
//!
//! The two remaining writes take a position from the caller
//! ([`crate::repo::placements::place`], [`crate::repo::buckets::move_bucket_to`]):
//! a drag & drop knows exactly which two neighbours it landed between and takes
//! [`crate::position::between`] of them, a value strictly inside that gap and so
//! free by construction; when the gap is too small for an `f64` to land in,
//! `between` says so and the caller renumbers the siblings with [`reorder`]
//! instead — one path, [`crate::position::between`] then [`reorder`], for every
//! write that aims between two rows.

use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, DatabaseConnection, Set, TransactionTrait};

use crate::entity;
use crate::error::{Error, Result};
use crate::position;
use crate::repo::{buckets, placements};

/// One child of a bucket row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildRef {
    /// A bucket, by id.
    Bucket(i32),
    /// A placed sequence, by the root issue id of its work sequence (spec 03).
    Placement(String),
}

/// The children of `parent_id` (`None` = the implicit root), in queue order.
///
/// Both tables are read, so the list is the sibling order the tree shows. Two
/// rows cannot share a position (the invariant above), which makes the order
/// total; the two halves arrive sorted by position then id
/// ([`buckets::children`], [`placements::in_bucket`]) and the sort is stable,
/// so even a row an older version left behind reads deterministically.
pub async fn children<C>(db: &C, parent_id: Option<i32>) -> Result<Vec<ChildRef>>
where
    C: ConnectionTrait,
{
    let mut children: Vec<(f64, ChildRef)> = buckets::children(db, parent_id)
        .await?
        .into_iter()
        .map(|bucket| (bucket.position, ChildRef::Bucket(bucket.id)))
        .chain(
            placements::in_bucket(db, parent_id)
                .await?
                .into_iter()
                .map(|placement| (placement.position, ChildRef::Placement(placement.issue_id))),
        )
        .collect();
    children.sort_by(|(left, _), (right, _)| left.total_cmp(right));
    Ok(children.into_iter().map(|(_, child)| child).collect())
}

/// The position a child appended to `parent_id` takes: one step past the last
/// child of either table, or the first position when the bucket is empty.
///
/// [`position::between`] of the last child and nothing after it, so a queue
/// whose positions reached the top of the `f64` range fails like any other gap
/// no step fits in.
pub async fn append_position<C>(db: &C, parent_id: Option<i32>) -> Result<f64>
where
    C: ConnectionTrait,
{
    position::between(last_position(db, parent_id).await?, None)
}

/// The largest position among the children of `parent_id`, in either table.
async fn last_position<C>(db: &C, parent_id: Option<i32>) -> Result<Option<f64>>
where
    C: ConnectionTrait,
{
    let buckets = buckets::children(db, parent_id).await?;
    let placements = placements::in_bucket(db, parent_id).await?;
    Ok(buckets
        .iter()
        .map(|bucket| bucket.position)
        .chain(placements.iter().map(|placement| placement.position))
        .reduce(f64::max))
}

/// Move `children` into `parent_id`, in the order given, appended after the
/// children it already has — the write [`buckets::delete`] re-parents with.
///
/// Every listed row is written, so the re-parented children end up with
/// positions of their own at the end of the parent's queue.
pub async fn append_children<C>(
    db: &C,
    parent_id: Option<i32>,
    children: &[ChildRef],
    now: DateTimeUtc,
) -> Result<()>
where
    C: ConnectionTrait,
{
    let mut last = last_position(db, parent_id).await?;
    for child in children {
        let position = position::between(last, None)?;
        last = Some(position);
        write_child(db, child, parent_id, position, now).await?;
    }
    Ok(())
}

/// Make `order` the children of `parent_id` (`None` = the implicit root),
/// numbered `1.0, 2.0, …` in one index space and one transaction.
///
/// Every listed row is written, so this both renumbers a sibling list and moves
/// the one row a drag & drop brought into it. A placement the list holds that
/// has no row yet is created ([`placements::write`]), which is how a sequence
/// assigned from Triage lands in a queue too tight for a free position. Call it
/// when [`crate::position::between`] reports that two neighbours leave no room,
/// or after a multi-element drag & drop.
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
                write_child(txn, child, parent_id, position, now).await?;
            }
            Ok(())
        })
    })
    .await?;
    Ok(())
}

/// Put one child into `parent_id` with `position`, in whichever table holds it.
///
/// A bucket row always exists: it moves. A placement goes through
/// [`placements::place`]'s write, which creates the row of a sequence that has
/// none yet — a renumbering can hold the sequence an assignment is bringing in.
async fn write_child<C>(
    db: &C,
    child: &ChildRef,
    parent_id: Option<i32>,
    position: f64,
    now: DateTimeUtc,
) -> Result<()>
where
    C: ConnectionTrait,
{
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
                .exec(db)
                .await?;
        }
        ChildRef::Placement(issue_id) => {
            placements::write(db, issue_id, parent_id, position, now).await?;
        }
    }
    Ok(())
}
