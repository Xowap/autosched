//! sea-orm entities, one module per table of `docs/spec/01-data-model.md`.
//!
//! Column names mirror the spec exactly. Timestamps are `TEXT` (RFC3339 UTC)
//! so the `DateTime<Utc>` fields carry an explicit
//! `#[sea_orm(column_type = "Text")]`.

pub mod bucket;
pub mod discard;
pub mod embedding;
pub mod estimate;
pub mod estimate_aspect;
pub mod everhour_account;
pub mod ingest_cursor;
pub mod issue;
pub mod issue_relation;
pub mod job_run;
pub mod linear_account;
pub mod log_entry;
pub mod model_artifact;
pub mod placement;
pub mod setting;
pub mod snooze;
pub mod work_event;
pub mod work_interval;
