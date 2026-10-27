//! What the application did, and why (`docs/spec/12-application.md` §3, §5).
//!
//! Two tables back the Activity page and the status panel:
//!
//! * `job_run` — one row per execution of a background or manual job, written
//!   when the run starts (`status = 'running'`) and updated when it finishes
//!   (`ok` / `error`, plus the one-line summary and the error chain). The
//!   runner keeps the last 1000 runs.
//! * `log_entry` — the `tracing` events of `INFO` and above emitted by the
//!   app's own crates, with the `job_run_id` of the run whose span emitted
//!   them (null outside a run). The writer keeps the last 20 000 rows.
//!
//! `job_run_id` is a plain column, not a foreign key: the ring buffer drops
//! old runs while their log lines may still be listed, and a log line must
//! never block (or cascade) the run bookkeeping.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// `job_run` — one execution of one job.
#[derive(DeriveIden)]
enum JobRun {
    Table,
    Id,
    Job,
    Trigger,
    StartedAt,
    FinishedAt,
    Status,
    SummaryJson,
    ErrorChain,
}

/// `log_entry` — one `tracing` event of the app.
#[derive(DeriveIden)]
enum LogEntry {
    Table,
    Id,
    Ts,
    Level,
    Target,
    Message,
    JobRunId,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(JobRun::Table)
                    .col(
                        ColumnDef::new(JobRun::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    // The stable job name of `JobId::key` (`linear-sync:2`, …).
                    .col(ColumnDef::new(JobRun::Job).text().not_null())
                    .col(ColumnDef::new(JobRun::Trigger).text().not_null())
                    .col(ColumnDef::new(JobRun::StartedAt).text().not_null())
                    .col(ColumnDef::new(JobRun::FinishedAt).text())
                    .col(ColumnDef::new(JobRun::Status).text().not_null())
                    .col(ColumnDef::new(JobRun::SummaryJson).text())
                    .col(ColumnDef::new(JobRun::ErrorChain).text())
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_job_run_started_at")
                    .table(JobRun::Table)
                    .col(JobRun::StartedAt)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_job_run_job")
                    .table(JobRun::Table)
                    .col(JobRun::Job)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(LogEntry::Table)
                    .col(
                        ColumnDef::new(LogEntry::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(LogEntry::Ts).text().not_null())
                    .col(ColumnDef::new(LogEntry::Level).text().not_null())
                    .col(ColumnDef::new(LogEntry::Target).text().not_null())
                    .col(ColumnDef::new(LogEntry::Message).text().not_null())
                    .col(ColumnDef::new(LogEntry::JobRunId).integer())
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_log_entry_ts")
                    .table(LogEntry::Table)
                    .col(LogEntry::Ts)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_log_entry_job_run_id")
                    .table(LogEntry::Table)
                    .col(LogEntry::JobRunId)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(LogEntry::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(JobRun::Table).to_owned())
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_migration_is_named_after_the_spec() {
        assert_eq!(Migration.name(), "m20261027_000005_job_runs_and_logs");
    }
}
