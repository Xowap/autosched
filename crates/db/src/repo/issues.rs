//! `issue` repository: upsert the Linear cache and load it back.

use autosched_core::issue::{GraphConfig, IssueGraph};
use sea_orm::entity::prelude::*;
use sea_orm::{DatabaseConnection, QueryOrder, TransactionTrait};

use crate::entity;
use crate::error::{Error, Result};
use crate::repo::relations;
use crate::repo::util::upsert_on_primary_key;
use crate::row::IssueRow;

/// Insert or replace one cached issue (keyed by its Linear id).
pub async fn upsert<C>(db: &C, row: &IssueRow) -> Result<()>
where
    C: ConnectionTrait,
{
    upsert_inner(db, row).await
}

async fn upsert_inner<C>(db: &C, row: &IssueRow) -> Result<()>
where
    C: ConnectionTrait,
{
    let active: entity::issue::ActiveModel = row.into();
    entity::issue::Entity::insert(active)
        .on_conflict(upsert_on_primary_key::<entity::issue::Entity>())
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// Insert or replace many cached issues in one transaction. Returns the
/// number of rows written.
pub async fn upsert_many(db: &DatabaseConnection, rows: &[IssueRow]) -> Result<usize> {
    let rows = rows.to_vec();
    let written = db
        .transaction::<_, _, Error>(|txn| {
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

/// Look an issue up by its Linear UUID.
pub async fn get<C>(db: &C, id: &str) -> Result<Option<IssueRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::issue::Entity::find_by_id(id.to_owned())
        .one(db)
        .await?
        .map(IssueRow::from))
}

/// Look an issue up by its identifier (e.g. `KFF-129`).
pub async fn get_by_identifier<C>(db: &C, identifier: &str) -> Result<Option<IssueRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::issue::Entity::find()
        .filter(entity::issue::Column::Identifier.eq(identifier))
        .one(db)
        .await?
        .map(IssueRow::from))
}

/// Every cached issue, ordered by identifier.
pub async fn list<C>(db: &C) -> Result<Vec<IssueRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::issue::Entity::find()
        .order_by_asc(entity::issue::Column::Identifier)
        .all(db)
        .await?
        .into_iter()
        .map(IssueRow::from)
        .collect())
}

/// Every cached issue plus its `blocks` relations, as the pure
/// [`IssueGraph`] of `autosched-core` (docs/spec/03-work-sequences.md).
///
/// `config` carries the review state names and hard-deadline label of the
/// user configuration; the graph uses them in its derived predicates.
pub async fn load_issue_graph<C>(db: &C, config: &GraphConfig) -> Result<IssueGraph>
where
    C: ConnectionTrait,
{
    let nodes = list(db)
        .await?
        .into_iter()
        .map(|row| row.to_issue_node())
        .collect::<Result<Vec<_>>>()?;

    let mut graph = IssueGraph::new(nodes);
    for relation in relations::list(db)
        .await?
        .into_iter()
        .filter(|relation| relation.relation_type == relations::BLOCKS)
    {
        graph.add_blocker(&relation.issue_id, &relation.related_issue_id);
    }
    graph.set_config(config.clone());
    Ok(graph)
}
