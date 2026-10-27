//! `job_run` — one execution of one background or manual job
//! (`docs/spec/12-application.md` §3, §5).
//!
//! A row is written when the run starts (`status = 'running'`) and completed
//! when it ends, so a run the app never finished (a crash) is visible as
//! `running` instead of disappearing. `summary_json` is the one-line summary
//! of the run (`{"text": "synced 12 issues"}`) and `error_chain` the formatted
//! `source()` chain of a failed one (spec 12 §4).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "job_run")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// Stable job name (`JobId::key`: `linear-sync:2`, `work-reports`, …).
    pub job: String,
    /// `schedule` / `manual` / `startup` / `settings`.
    pub trigger: String,
    /// `running` / `ok` / `error`.
    pub status: String,
    #[sea_orm(column_type = "Text")]
    pub started_at: DateTimeUtc,
    #[sea_orm(column_type = "Text")]
    pub finished_at: Option<DateTimeUtc>,
    #[sea_orm(column_type = "Text")]
    pub summary_json: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub error_chain: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
