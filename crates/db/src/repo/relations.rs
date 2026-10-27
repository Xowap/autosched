//! `issue_relation` repository.

use sea_orm::entity::prelude::*;
use sea_orm::{Condition, DatabaseConnection, QueryOrder, TransactionTrait};

use crate::entity;
use crate::error::Result;
use crate::repo::util::upsert_on_primary_key;
use crate::row::IssueRelationRow;

/// Relation type of a Linear "blocks" relation.
pub const BLOCKS: &str = "blocks";

/// Insert or replace one relation (keyed by its Linear relation id).
pub async fn upsert<C>(db: &C, row: &IssueRelationRow) -> Result<()>
where
    C: ConnectionTrait,
{
    upsert_inner(db, row).await
}

async fn upsert_inner<C>(db: &C, row: &IssueRelationRow) -> Result<()>
where
    C: ConnectionTrait,
{
    let active: entity::issue_relation::ActiveModel = row.into();
    entity::issue_relation::Entity::insert(active)
        .on_conflict(upsert_on_primary_key::<entity::issue_relation::Entity>())
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// Insert or replace many relations in one transaction.
pub async fn upsert_many(db: &DatabaseConnection, rows: &[IssueRelationRow]) -> Result<usize> {
    let rows = rows.to_vec();
    let written = db
        .transaction::<_, _, crate::error::Error>(|txn| {
            Box::pin(async move {
                let mut written = 0;
                for row in &rows {
                    upsert_inner(txn, row).await?;
                    written += 1;
                }
                Ok(written)
            })
        })
        .await?;
    Ok(written)
}

/// Every cached relation, ordered by id.
pub async fn list<C>(db: &C) -> Result<Vec<IssueRelationRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::issue_relation::Entity::find()
        .order_by_asc(entity::issue_relation::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(IssueRelationRow::from)
        .collect())
}

/// Relations originating at `issue_id`.
pub async fn outgoing<C>(db: &C, issue_id: &str) -> Result<Vec<IssueRelationRow>>
where
    C: ConnectionTrait,
{
    by_issue_column(db, entity::issue_relation::Column::IssueId, issue_id).await
}

/// Relations pointing at `issue_id`.
pub async fn incoming<C>(db: &C, issue_id: &str) -> Result<Vec<IssueRelationRow>>
where
    C: ConnectionTrait,
{
    by_issue_column(db, entity::issue_relation::Column::RelatedIssueId, issue_id).await
}

/// Issues blocking `issue_id` (`blocks` relations pointing at it). Whether a
/// blocker is *active* is decided by `autosched-core`.
pub async fn blockers_of<C>(db: &C, issue_id: &str) -> Result<Vec<IssueRelationRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::issue_relation::Entity::find()
        .filter(entity::issue_relation::Column::RelatedIssueId.eq(issue_id))
        .filter(entity::issue_relation::Column::RelationType.eq(BLOCKS))
        .all(db)
        .await?
        .into_iter()
        .map(IssueRelationRow::from)
        .collect())
}

async fn by_issue_column<C>(
    db: &C,
    column: entity::issue_relation::Column,
    issue_id: &str,
) -> Result<Vec<IssueRelationRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::issue_relation::Entity::find()
        .filter(column.eq(issue_id))
        .all(db)
        .await?
        .into_iter()
        .map(IssueRelationRow::from)
        .collect())
}

/// Delete one relation. Returns whether a row was removed.
pub async fn delete<C>(db: &C, id: &str) -> Result<bool>
where
    C: ConnectionTrait,
{
    let result = entity::issue_relation::Entity::delete_by_id(id.to_owned())
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Delete every relation referencing `issue_id` in either direction.
pub async fn delete_for_issue<C>(db: &C, issue_id: &str) -> Result<u64>
where
    C: ConnectionTrait,
{
    let result = entity::issue_relation::Entity::delete_many()
        .filter(
            Condition::any()
                .add(entity::issue_relation::Column::IssueId.eq(issue_id))
                .add(entity::issue_relation::Column::RelatedIssueId.eq(issue_id)),
        )
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}
