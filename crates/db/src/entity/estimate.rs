//! `estimate` — predicted effort per issue.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "estimate")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub issue_id: String,
    pub hours: f64,
    pub p10: f64,
    pub p90: f64,
    pub model_version: String,
    /// `gbm` / `knn` / `prior`.
    pub method: String,
    #[sea_orm(column_type = "Text")]
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
