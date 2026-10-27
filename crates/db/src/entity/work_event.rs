//! `work_event` — append-only raw work reports (idempotent on `id`).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "work_event")]
pub struct Model {
    /// `<machine>:<event_id>`.
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub machine: String,
    /// `marker` / `activity` / `end`.
    pub kind: String,
    #[sea_orm(column_type = "Text")]
    pub ts: DateTimeUtc,
    pub session_id: String,
    pub parent_session_id: Option<String>,
    /// Issue identifier, for `marker` events.
    pub ticket: Option<String>,
    /// `user` / `assistant`, for `activity` events.
    pub role: Option<String>,
    /// Marker source.
    pub source: Option<String>,
    pub confidence: Option<f64>,
    /// The whole JSON line.
    #[sea_orm(column_type = "Text")]
    pub payload_json: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
