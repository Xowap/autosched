//! `setting` repository — namespaced JSON state.
//!
//! Used for UI state (`ui.last_tab`, `ui.expanded_buckets`,
//! `schedule.params`), sync cursors (`linear.last_sync`, `linear.viewer`)
//! and anything else that must survive a restart.

use sea_orm::Set;
use sea_orm::entity::prelude::*;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::entity;
use crate::error::Result;

/// Setting key holding the Linear user id of the workspace (`viewer` query of
/// `docs/spec/02-linear-sync.md`). `docs/spec/00-overview.md` §Configuration
/// leaves `[user] linear_user_id` empty until the sync has detected it; this
/// key is what the sync stores it in.
pub const VIEWER: &str = "linear.viewer";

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
