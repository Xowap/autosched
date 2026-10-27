//! `issue_relation` — Linear issue relations.
//!
//! For `relation_type = "blocks"`, `issue_id` blocks `related_issue_id`.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "issue_relation")]
pub struct Model {
    /// Linear relation UUID.
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub issue_id: String,
    pub related_issue_id: String,
    /// `blocks` / `duplicate` / `related`.
    #[sea_orm(column_name = "type")]
    pub relation_type: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::issue::Entity",
        from = "Column::IssueId",
        to = "super::issue::Column::Id"
    )]
    Issue,
    #[sea_orm(
        belongs_to = "super::issue::Entity",
        from = "Column::RelatedIssueId",
        to = "super::issue::Column::Id"
    )]
    RelatedIssue,
}

impl ActiveModelBehavior for ActiveModel {}
