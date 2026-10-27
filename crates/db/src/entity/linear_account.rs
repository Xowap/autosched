//! `linear_account` — a connected Linear workspace
//! (`docs/spec/13-multi-account.md`).
//!
//! The API key is *not* here: it lives in the OS keyring under
//! `linear/<id>` (`autosched_db::settings::secret::linear`).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "linear_account")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// Display name the user gave the account.
    pub name: String,
    /// Whether sync runs for this account.
    pub enabled: bool,
    /// GraphQL endpoint (production, or a test server).
    pub base_url: String,
    /// Linear workspace UUID, once the viewer reported it.
    pub workspace_id: Option<String>,
    /// Linear `organization.urlKey` of the workspace, once known.
    pub workspace_url_key: Option<String>,
    /// Linear UUID of the account's viewer, from the `viewer` query.
    pub viewer_id: Option<String>,
    /// Display name of the account's viewer.
    pub viewer_name: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
