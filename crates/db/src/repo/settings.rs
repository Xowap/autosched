//! `setting` repository — namespaced JSON state.
//!
//! Used for UI state (`ui.last_tab`, `ui.expanded_buckets`,
//! `schedule.params`), sync cursors (`linear.last_sync`, `linear.viewer`)
//! and anything else that must survive a restart.

use sea_orm::entity::prelude::*;
use sea_orm::{QueryOrder, Set};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::entity;
use crate::error::Result;
use crate::row::SettingRow;

/// Raw JSON of a setting, if it exists.
pub async fn get_raw(db: &impl ConnectionTrait, key: &str) -> Result<Option<String>> {
    Ok(entity::setting::Entity::find_by_id(key.to_owned())
        .one(db)
        .await?
        .map(|model| model.value_json))
}

/// Typed value of a setting. `None` when the key is absent;
/// [`crate::Error::Json`] when the stored JSON does not match `T`.
pub async fn get<T>(db: &impl ConnectionTrait, key: &str) -> Result<Option<T>>
where
    T: DeserializeOwned,
{
    match get_raw(db, key).await? {
        Some(json) => Ok(Some(serde_json::from_str(&json)?)),
        None => Ok(None),
    }
}

/// Set a setting, serializing `value` to JSON (upsert).
pub async fn set<T>(db: &impl ConnectionTrait, key: &str, value: &T) -> Result<()>
where
    T: Serialize,
{
    set_raw(db, key, &serde_json::to_string(value)?).await
}

/// Set a setting from an already-serialized JSON string. Fails with
/// [`crate::Error::Json`] when the string is not valid JSON.
pub async fn set_raw(db: &impl ConnectionTrait, key: &str, value_json: &str) -> Result<()> {
    serde_json::from_str::<serde_json::Value>(value_json)?;
    let active = entity::setting::ActiveModel {
        key: Set(key.to_owned()),
        value_json: Set(value_json.to_owned()),
    };
    entity::setting::Entity::insert(active)
        .on_conflict(
            sea_orm::sea_query::OnConflict::column(entity::setting::Column::Key)
                .update_columns([entity::setting::Column::ValueJson])
                .to_owned(),
        )
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// Remove a setting. Returns whether a row was deleted.
pub async fn remove(db: &impl ConnectionTrait, key: &str) -> Result<bool> {
    let result = entity::setting::Entity::delete_by_id(key.to_owned())
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Every setting, ordered by key.
pub async fn all(db: &impl ConnectionTrait) -> Result<Vec<SettingRow>> {
    Ok(entity::setting::Entity::find()
        .order_by_asc(entity::setting::Column::Key)
        .all(db)
        .await?
        .into_iter()
        .map(SettingRow::from)
        .collect())
}
