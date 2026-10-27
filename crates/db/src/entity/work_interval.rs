//! `work_interval` — derived work intervals; fully recomputable from
//! `work_event` (delete + insert in one transaction).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "work_interval")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub ticket: String,
    #[sea_orm(column_type = "Text")]
    pub start: DateTimeUtc,
    #[sea_orm(column_type = "Text")]
    pub end: DateTimeUtc,
    pub machine: String,
    pub session_id: String,
    #[sea_orm(column_type = "Text")]
    pub computed_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
