//! `embedding` — f32 little-endian vectors per issue/aspect/model.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "embedding")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub issue_id: String,
    #[sea_orm(primary_key, auto_increment = false)]
    pub aspect: String,
    #[sea_orm(primary_key, auto_increment = false)]
    pub model: String,
    pub dim: i32,
    /// Little-endian `f32`s.
    #[sea_orm(column_type = "Blob")]
    pub vector: Vec<u8>,
    /// Extraction key of the issue the text came from (provenance).
    pub content_hash: String,
    /// `sha256` of the text this vector was made from: the cache key of
    /// spec 06 §0, indexed with `model`.
    pub text_hash: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
