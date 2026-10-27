//! `ingest_cursor` — per-source ingestion position (opaque string).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "ingest_cursor")]
pub struct Model {
    /// e.g. `local`, `remote:laptop`, `file:<path>`.
    #[sea_orm(primary_key, auto_increment = false)]
    pub source: String,
    /// Opaque: byte offset per file JSON.
    #[sea_orm(column_type = "Text")]
    pub position: String,
    #[sea_orm(column_type = "Text")]
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
