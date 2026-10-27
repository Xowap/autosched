//! `discard` repository — sequences removed from triage, restorable.

use sea_orm::entity::prelude::*;
use sea_orm::{QueryOrder, Set};

use crate::entity;
use crate::error::Result;
use crate::row::DiscardRow;

/// Discard a sequence. Idempotent: discarding twice refreshes the timestamp
/// and reason instead of failing.
pub async fn discard<C>(
    db: &C,
    issue_id: &str,
    reason: Option<&str>,
    now: DateTimeUtc,
) -> Result<DiscardRow>
where
    C: ConnectionTrait,
{
    let active = entity::discard::ActiveModel {
        issue_id: Set(issue_id.to_owned()),
        discarded_at: Set(now),
        reason: Set(reason.map(str::to_owned)),
    };
    entity::discard::Entity::insert(active)
        .on_conflict(
            sea_orm::sea_query::OnConflict::column(entity::discard::Column::IssueId)
                .update_columns([
                    entity::discard::Column::DiscardedAt,
                    entity::discard::Column::Reason,
                ])
                .to_owned(),
        )
        .exec_without_returning(db)
        .await?;

    Ok(DiscardRow {
        issue_id: issue_id.to_owned(),
        discarded_at: now,
        reason: reason.map(str::to_owned),
    })
}

/// Undo a discard ("Restore"). Returns whether a row was removed.
pub async fn undo<C>(db: &C, issue_id: &str) -> Result<bool>
where
    C: ConnectionTrait,
{
    let result = entity::discard::Entity::delete_by_id(issue_id.to_owned())
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Every discarded sequence, most recently discarded first.
pub async fn list<C>(db: &C) -> Result<Vec<DiscardRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::discard::Entity::find()
        .order_by_desc(entity::discard::Column::DiscardedAt)
        .order_by_asc(entity::discard::Column::IssueId)
        .all(db)
        .await?
        .into_iter()
        .map(DiscardRow::from)
        .collect())
}

/// Is this sequence discarded?
pub async fn is_discarded<C>(db: &C, issue_id: &str) -> Result<bool>
where
    C: ConnectionTrait,
{
    Ok(entity::discard::Entity::find_by_id(issue_id.to_owned())
        .one(db)
        .await?
        .is_some())
}

/// Ids of every discarded sequence — the triage set excludes them.
pub async fn discarded_issue_ids<C>(db: &C) -> Result<Vec<String>>
where
    C: ConnectionTrait,
{
    Ok(entity::discard::Entity::find()
        .order_by_asc(entity::discard::Column::IssueId)
        .all(db)
        .await?
        .into_iter()
        .map(|model| model.issue_id)
        .collect())
}
