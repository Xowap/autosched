//! `log_entry` — one `tracing` event of the application
//! (`docs/spec/12-application.md` §3).
//!
//! Written by the app's `tracing` layer, `INFO` and above, for the app's own
//! crates only. `job_run_id` links a line to the run whose span emitted it,
//! and is null for everything outside a run (startup, the UI).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "log_entry")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    #[sea_orm(column_type = "Text")]
    pub ts: DateTimeUtc,
    /// `ERROR` / `WARN` / `INFO`.
    pub level: String,
    /// The `tracing` target (the module path).
    pub target: String,
    pub message: String,
    /// The run this line belongs to, when it was emitted inside one.
    pub job_run_id: Option<i32>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
