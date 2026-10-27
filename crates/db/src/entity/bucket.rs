//! `bucket` — user-defined grouping node.
//!
//! A `NULL` parent means "child of the implicit root". Deleting a non-empty
//! bucket is forbidden by the foreign key; the repository moves its children
//! to the parent instead.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "bucket")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub parent_id: Option<i32>,
    pub name: String,
    /// `0..=1000`; `0` kills the bucket. Defaults to 10. `CHECK`ed in the DB.
    pub weight: i32,
    /// Order among siblings.
    pub position: f64,
    #[sea_orm(column_type = "Text")]
    pub created_at: DateTimeUtc,
    #[sea_orm(column_type = "Text")]
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(belongs_to = "Entity", from = "Column::ParentId", to = "Column::Id")]
    Parent,
}

impl ActiveModelBehavior for ActiveModel {}
