//! `issue` — Linear cache.

use chrono::NaiveDate;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "issue")]
pub struct Model {
    /// Linear UUID.
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    /// e.g. `KFF-129`.
    #[sea_orm(unique)]
    pub identifier: String,
    pub title: String,
    #[sea_orm(column_type = "Text")]
    pub description: Option<String>,
    pub url: String,
    pub team_key: String,
    pub project_name: Option<String>,
    pub state_name: String,
    /// Linear UUID of the workflow state (spec 02 §Mutations): what the "Mark
    /// done" / "Mark canceled" commands send. `None` for a row synced before
    /// the column existed.
    pub state_id: Option<String>,
    /// `triage` / `backlog` / `unstarted` / `started` / `completed` / `canceled`.
    pub state_type: String,
    /// Linear priority: 0 none, 1 urgent, 2 high, 3 medium, 4 low.
    pub priority: i32,
    /// Points declared in Linear.
    pub linear_estimate: Option<f64>,
    /// `YYYY-MM-DD`.
    #[sea_orm(column_type = "Text")]
    pub due_date: Option<NaiveDate>,
    /// JSON array of label names.
    #[sea_orm(column_type = "Text")]
    pub labels_json: String,
    /// Linear UUID; not a foreign key (the parent may not be cached).
    pub parent_id: Option<String>,
    pub sort_order: f64,
    /// Order among siblings.
    pub sub_issue_sort_order: Option<f64>,
    pub creator_id: Option<String>,
    pub assignee_id: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub created_at: DateTimeUtc,
    #[sea_orm(column_type = "Text")]
    pub updated_at: DateTimeUtc,
    #[sea_orm(column_type = "Text")]
    pub started_at: Option<DateTimeUtc>,
    #[sea_orm(column_type = "Text")]
    pub completed_at: Option<DateTimeUtc>,
    #[sea_orm(column_type = "Text")]
    pub canceled_at: Option<DateTimeUtc>,
    #[sea_orm(column_type = "Text")]
    pub archived_at: Option<DateTimeUtc>,
    /// Creator or assignee == the account's viewer (computed at sync).
    pub is_mine: bool,
    /// The Linear account this issue was synced from (`docs/spec/13`);
    /// `None` for issues cached before accounts existed.
    pub account_id: Option<i32>,
    /// Full GraphQL node, for future use.
    #[sea_orm(column_type = "Text")]
    pub raw_json: String,
    #[sea_orm(column_type = "Text")]
    pub synced_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(belongs_to = "Entity", from = "Column::ParentId", to = "Column::Id")]
    Parent,
}

impl ActiveModelBehavior for ActiveModel {}
