//! One position space per bucket (`docs/spec/04-scheduling.md` §Inputs).
//!
//! Buckets and placements used to be numbered in two independent index spaces:
//! the children of a bucket could share a position — most of the demo tree did
//! — and the tree ordered such a group by a tie-break. The repositories now
//! number both tables together, so this migration renumbers what is already
//! stored: the children of every parent (the implicit root included) get
//! `1.0, 2.0, …` in the order the tree showed them — `position`, ties broken by
//! kind (a bucket before a placement), then by id / root issue id.
//!
//! Only `position` moves: a renumbering is a bookkeeping change, not an edit of
//! the row, so `created_at` / `updated_at` / `placed_at` are left alone.

use std::cmp::Ordering;
use std::collections::HashMap;

use sea_orm::{DbBackend, Statement, Value};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Distance between two consecutive positions — the `position::spaced`
/// convention of `autosched-db`, frozen here because a migration must not
/// depend on the crate it renumbers for.
const STEP: f64 = 1.0;

/// One child of a bucket, as the two tables hold it before the migration.
#[derive(Debug)]
enum Child {
    Bucket { id: i32, position: f64 },
    Placement { issue_id: String, position: f64 },
}

/// The migration's own tie-break, the one the tree order used: `position`
/// first, a bucket before a placement at the same position, then by id.
fn order(left: &Child, right: &Child) -> Ordering {
    let by_position = left.position().total_cmp(&right.position());
    by_position
        .then_with(|| left.kind().cmp(&right.kind()))
        .then_with(|| match (left, right) {
            (Child::Bucket { id: left, .. }, Child::Bucket { id: right, .. }) => left.cmp(right),
            (
                Child::Placement { issue_id: left, .. },
                Child::Placement {
                    issue_id: right, ..
                },
            ) => left.cmp(right),
            _ => Ordering::Equal,
        })
}

impl Child {
    fn position(&self) -> f64 {
        match self {
            Child::Bucket { position, .. } | Child::Placement { position, .. } => *position,
        }
    }

    /// `0` for a bucket, `1` for a placement: the kind, in tree order.
    fn kind(&self) -> u8 {
        match self {
            Child::Bucket { .. } => 0,
            Child::Placement { .. } => 1,
        }
    }
}

/// The `position` writes of the renumbering, so the migration only touches the
/// rows whose position actually changes.
async fn renumbering(conn: &impl ConnectionTrait) -> Result<Vec<(Child, f64)>, DbErr> {
    let buckets = conn
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT id, parent_id, position FROM bucket",
        ))
        .await?;
    let placements = conn
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT issue_id, bucket_id, position FROM placement",
        ))
        .await?;

    let mut children: HashMap<Option<i32>, Vec<Child>> = HashMap::new();
    for row in buckets {
        children
            .entry(row.try_get("", "parent_id")?)
            .or_default()
            .push(Child::Bucket {
                id: row.try_get("", "id")?,
                position: row.try_get("", "position")?,
            });
    }
    for row in placements {
        children
            .entry(row.try_get("", "bucket_id")?)
            .or_default()
            .push(Child::Placement {
                issue_id: row.try_get("", "issue_id")?,
                position: row.try_get("", "position")?,
            });
    }

    let mut writes = Vec::new();
    for siblings in children.values_mut() {
        siblings.sort_by(order);
        for (index, child) in siblings.drain(..).enumerate() {
            let position = (index + 1) as f64 * STEP;
            if position != child.position() {
                writes.push((child, position));
            }
        }
    }
    Ok(writes)
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (child, position) in renumbering(conn).await? {
            let (sql, values) = match &child {
                Child::Bucket { id, .. } => (
                    "UPDATE bucket SET position = ? WHERE id = ?",
                    vec![Value::from(position), Value::from(*id)],
                ),
                Child::Placement { issue_id, .. } => (
                    "UPDATE placement SET position = ? WHERE issue_id = ?",
                    vec![Value::from(position), Value::from(issue_id.clone())],
                ),
            };
            conn.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                sql,
                values,
            ))
            .await?;
        }
        Ok(())
    }

    /// Nothing to undo: the positions the app writes are the new ones, and the
    /// two index spaces they came from are exactly what made the tree order
    /// ambiguous.
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }

    /// SQLite runs a migration outside a transaction by default; the
    /// renumbering is a series of writes that must land together.
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The order the tree showed before the repository numbered one space:
    /// position first, then a bucket before a placement, then by id.
    #[test]
    fn children_are_numbered_in_the_order_the_tree_showed_them() {
        let mut siblings = [
            Child::Placement {
                issue_id: "LOG-20".to_owned(),
                position: 1.0,
            },
            Child::Bucket {
                id: 7,
                position: 2.0,
            },
            Child::Bucket {
                id: 4,
                position: 2.0,
            },
            Child::Placement {
                issue_id: "REMY-5".to_owned(),
                position: 2.0,
            },
        ];
        siblings.sort_by(order);
        assert_eq!(
            siblings
                .iter()
                .map(|child| match child {
                    Child::Bucket { id, .. } => format!("bucket {id}"),
                    Child::Placement { issue_id, .. } => issue_id.clone(),
                })
                .collect::<Vec<_>>(),
            vec!["LOG-20", "bucket 4", "bucket 7", "REMY-5"]
        );
    }

    #[test]
    fn the_migration_is_named_after_what_it_does() {
        assert_eq!(Migration.name(), "m20261027_000003_one_position_space");
    }
}
