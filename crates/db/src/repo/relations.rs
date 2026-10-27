//! `issue_relation` repository.

use sea_orm::entity::prelude::*;
use sea_orm::{DatabaseConnection, QueryOrder, TransactionTrait};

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
