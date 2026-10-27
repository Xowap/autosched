//! `setting` repository — namespaced JSON state.
//!
//! Used for UI state (`ui.last_tab`, `ui.expanded_buckets`,
//! `schedule.params`), the per-account sync cursors
//! (`linear.<account id>.last_sync`, `linear.<account id>.viewer`, spec 13)
//! and anything else that must survive a restart.
//!
//! The application settings are the `config.<section>` keys:
//! [`load_settings`] reads them all (the spec defaults fill the gaps) and
//! [`save_section`] writes one of them after validating it.

use sea_orm::Set;
use sea_orm::entity::prelude::*;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::entity;
use crate::error::Result;
use crate::settings::{Section, Settings};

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

/// The application settings (`docs/spec/12-application.md` §2).
///
/// Every section key that is absent keeps its default, and a stored value is
/// parsed with the section's own model: a section that cannot be read is an
/// error (never a silent default), because the user's configuration would
/// otherwise disappear without a word.
pub async fn load_settings(db: &impl ConnectionTrait) -> Result<Settings> {
    let mut settings = Settings::default();
    for section in Section::ALL {
        if let Some(json) = get_raw(db, section.key()).await? {
            let value: serde_json::Value = serde_json::from_str(&json)?;
            settings.set_section(section, &value)?;
        }
    }
    Ok(settings)
}

/// Write one section of `settings`, after validating it: the invalid value of
/// a field must not reach the database (`docs/spec/12` §2, "validated on
/// save").
pub async fn save_section(
    db: &impl ConnectionTrait,
    section: Section,
    settings: &Settings,
) -> Result<()> {
    settings.require_valid(section)?;
    set_raw(db, section.key(), &settings.section(section).to_string()).await
}
