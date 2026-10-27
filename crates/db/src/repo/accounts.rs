//! `linear_account` and `everhour_account` repositories
//! (`docs/spec/13-multi-account.md`).
//!
//! "Mine" is per account, so the *viewers* of the Linear accounts are what the
//! issue graph needs ([`viewers`]); the accounts themselves are what the
//! Settings window edits ([`create_linear`], [`update_linear`],
//! [`set_linear_viewer`], [`delete_linear`] and their Everhour twins).
//!
//! Deleting a Linear account deletes its cached issues: `issue.account_id`
//! declares `ON DELETE CASCADE`, and the Settings window confirms the removal
//! first (spec 13). The API keys in the keyring are *not* touched here — the
//! caller removes them through the injected `Secrets` store, so the database
//! layer never talks to the keyring.

use chrono::{DateTime, Utc};
use sea_orm::entity::prelude::*;
use sea_orm::{DatabaseConnection, QueryOrder, Set, TransactionTrait};

use crate::entity;
use crate::error::{Error, Result};
use crate::row::{EverhourAccountRow, LinearAccountRow};

/// Every Linear account, oldest first.
pub async fn linear(db: &impl ConnectionTrait) -> Result<Vec<LinearAccountRow>> {
    Ok(entity::linear_account::Entity::find()
        .order_by_asc(entity::linear_account::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(LinearAccountRow::from)
        .collect())
}

/// Every Everhour account, oldest first.
pub async fn everhour(db: &impl ConnectionTrait) -> Result<Vec<EverhourAccountRow>> {
    Ok(entity::everhour_account::Entity::find()
        .order_by_asc(entity::everhour_account::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(EverhourAccountRow::from)
        .collect())
}

/// The viewers of every Linear account, in id order: what the issue graph
/// treats as "me" (spec 13).
///
/// Accounts whose viewer has not been detected yet contribute nothing; an empty
/// answer means "no Linear account is connected", which is the first-start
/// state and not an error.
pub async fn viewers(db: &impl ConnectionTrait) -> Result<Vec<String>> {
    Ok(entity::linear_account::Entity::find()
        .order_by_asc(entity::linear_account::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .filter_map(|account| account.viewer_id)
        .collect())
}

/// One Linear account, by id.
pub async fn linear_by_id(db: &impl ConnectionTrait, id: i32) -> Result<LinearAccountRow> {
    entity::linear_account::Entity::find_by_id(id)
        .one(db)
        .await?
        .map(LinearAccountRow::from)
        .ok_or(Error::AccountNotFound { kind: "linear", id })
}

/// Add a Linear account and return it.
pub async fn create_linear(
    db: &DatabaseConnection,
    name: &str,
    base_url: &str,
    now: DateTime<Utc>,
) -> Result<LinearAccountRow> {
    let active = entity::linear_account::ActiveModel {
        name: Set(name.to_owned()),
        enabled: Set(true),
        base_url: Set(base_url.to_owned()),
        created_at: Set(now),
        ..Default::default()
    };
    let model = entity::linear_account::Entity::insert(active)
        .exec_with_returning(db)
        .await?;
    Ok(LinearAccountRow::from(model))
}

/// Rename, re-point or enable/disable a Linear account.
pub async fn update_linear(
    db: &impl ConnectionTrait,
    id: i32,
    name: &str,
    base_url: &str,
    enabled: bool,
) -> Result<()> {
    let active = entity::linear_account::ActiveModel {
        id: Set(id),
        name: Set(name.to_owned()),
        base_url: Set(base_url.to_owned()),
        enabled: Set(enabled),
        ..Default::default()
    };
    save_linear(db, id, active).await
}

/// Store what the `viewer` query reported for a Linear account.
pub async fn set_linear_viewer(
    db: &impl ConnectionTrait,
    id: i32,
    viewer_id: &str,
    viewer_name: &str,
) -> Result<()> {
    let active = entity::linear_account::ActiveModel {
        id: Set(id),
        viewer_id: Set(Some(viewer_id.to_owned())),
        viewer_name: Set(Some(viewer_name.to_owned())),
        ..Default::default()
    };
    save_linear(db, id, active).await
}

/// Store the workspace a Linear account belongs to.
pub async fn set_linear_workspace(
    db: &impl ConnectionTrait,
    id: i32,
    workspace_id: &str,
    workspace_url_key: &str,
) -> Result<()> {
    let active = entity::linear_account::ActiveModel {
        id: Set(id),
        workspace_id: Set(Some(workspace_id.to_owned())),
        workspace_url_key: Set(Some(workspace_url_key.to_owned())),
        ..Default::default()
    };
    save_linear(db, id, active).await
}

/// Remove a Linear account and every issue cached from it.
///
/// The account's tickets leave the application entirely, so their placements
/// and discards go with them (`issue.account_id` cascades the issues). The API
/// key is the caller's to remove from the keyring.
pub async fn delete_linear(db: &DatabaseConnection, id: i32) -> Result<()> {
    db.transaction::<_, _, Error>(|txn| {
        Box::pin(async move {
            let issue_ids: Vec<String> = entity::issue::Entity::find()
                .filter(entity::issue::Column::AccountId.eq(id))
                .all(txn)
                .await?
                .into_iter()
                .map(|issue| issue.id)
                .collect();

            if !issue_ids.is_empty() {
                entity::placement::Entity::delete_many()
                    .filter(entity::placement::Column::IssueId.is_in(issue_ids.clone()))
                    .exec(txn)
                    .await?;
                entity::discard::Entity::delete_many()
                    .filter(entity::discard::Column::IssueId.is_in(issue_ids))
                    .exec(txn)
                    .await?;
            }

            let deleted = entity::linear_account::Entity::delete_by_id(id)
                .exec(txn)
                .await?
                .rows_affected;
            if deleted == 0 {
                return Err(Error::AccountNotFound { kind: "linear", id });
            }
            Ok(())
        })
    })
    .await?;
    Ok(())
}

/// One Everhour account, by id.
pub async fn everhour_by_id(db: &impl ConnectionTrait, id: i32) -> Result<EverhourAccountRow> {
    entity::everhour_account::Entity::find_by_id(id)
        .one(db)
        .await?
        .map(EverhourAccountRow::from)
        .ok_or(Error::AccountNotFound {
            kind: "everhour",
            id,
        })
}

/// Add an Everhour account and return it.
pub async fn create_everhour(
    db: &DatabaseConnection,
    name: &str,
    base_url: &str,
    now: DateTime<Utc>,
) -> Result<EverhourAccountRow> {
    let active = entity::everhour_account::ActiveModel {
        name: Set(name.to_owned()),
        enabled: Set(true),
        base_url: Set(base_url.to_owned()),
        created_at: Set(now),
        ..Default::default()
    };
    let model = entity::everhour_account::Entity::insert(active)
        .exec_with_returning(db)
        .await?;
    Ok(EverhourAccountRow::from(model))
}

/// Rename, re-point or enable/disable an Everhour account.
pub async fn update_everhour(
    db: &impl ConnectionTrait,
    id: i32,
    name: &str,
    base_url: &str,
    enabled: bool,
) -> Result<()> {
    let active = entity::everhour_account::ActiveModel {
        id: Set(id),
        name: Set(name.to_owned()),
        base_url: Set(base_url.to_owned()),
        enabled: Set(enabled),
        ..Default::default()
    };
    save_everhour(db, id, active).await
}

/// Store the user `GET /users/me` reported for an Everhour account.
pub async fn set_everhour_user(
    db: &impl ConnectionTrait,
    id: i32,
    user_id: &str,
    user_name: &str,
) -> Result<()> {
    let active = entity::everhour_account::ActiveModel {
        id: Set(id),
        user_id: Set(Some(user_id.to_owned())),
        user_name: Set(Some(user_name.to_owned())),
        ..Default::default()
    };
    save_everhour(db, id, active).await
}

/// Remove an Everhour account.
pub async fn delete_everhour(db: &DatabaseConnection, id: i32) -> Result<()> {
    let deleted = entity::everhour_account::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected;
    if deleted == 0 {
        return Err(Error::AccountNotFound {
            kind: "everhour",
            id,
        });
    }
    Ok(())
}

/// Run an `UPDATE` on a Linear account, failing when the row is gone: a save
/// that silently wrote nothing is a bug, not a state.
async fn save_linear(
    db: &impl ConnectionTrait,
    id: i32,
    active: entity::linear_account::ActiveModel,
) -> Result<()> {
    match active.update_without_returning(db).await {
        Ok(_) => Ok(()),
        Err(DbErr::RecordNotUpdated) => Err(Error::AccountNotFound { kind: "linear", id }),
        Err(error) => Err(error.into()),
    }
}

/// Run an `UPDATE` on an Everhour account, failing when the row is gone.
async fn save_everhour(
    db: &impl ConnectionTrait,
    id: i32,
    active: entity::everhour_account::ActiveModel,
) -> Result<()> {
    match active.update_without_returning(db).await {
        Ok(_) => Ok(()),
        Err(DbErr::RecordNotUpdated) => Err(Error::AccountNotFound {
            kind: "everhour",
            id,
        }),
        Err(error) => Err(error.into()),
    }
}
