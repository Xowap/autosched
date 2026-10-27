//! `estimate_aspect` — extracted text aspects per issue (see 06).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "estimate_aspect")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub issue_id: String,
    /// `title` / `description` / `size_hint` / `uncertainty` / ...
    #[sea_orm(primary_key, auto_increment = false)]
    pub aspect: String,
    #[sea_orm(column_type = "Text")]
    pub text: String,
    /// Hash of the issue content the text was derived from.
    pub content_hash: String,
    pub model: String,
    #[sea_orm(column_type = "Text")]
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
