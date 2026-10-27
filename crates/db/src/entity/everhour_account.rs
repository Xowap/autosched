//! `everhour_account` — a connected Everhour account
//! (`docs/spec/13-multi-account.md`).
//!
//! The API key lives in the OS keyring under `everhour/<id>`
//! (`autosched_db::settings::secret::everhour`).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "everhour_account")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// Display name the user gave the account.
    pub name: String,
    /// Whether export runs for this account.
    pub enabled: bool,
    /// REST endpoint (production, or a test server).
    pub base_url: String,
    /// Everhour user id, from the `users/me` endpoint.
    pub user_id: Option<String>,
    /// Everhour user name, from the `users/me` endpoint.
    pub user_name: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
