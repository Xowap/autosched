//! `placement` — a work sequence (root issue) placed in a bucket.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "placement")]
pub struct Model {
    /// Root issue of the work sequence.
    #[sea_orm(primary_key, auto_increment = false)]
    pub issue_id: String,
    /// `NULL` = implicit root bucket.
    pub bucket_id: Option<i32>,
    /// Order among the siblings of a bucket.
    pub position: f64,
    #[sea_orm(column_type = "Text")]
    pub placed_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::bucket::Entity",
        from = "Column::BucketId",
        to = "super::bucket::Column::Id"
    )]
    Bucket,
}

impl ActiveModelBehavior for ActiveModel {}
