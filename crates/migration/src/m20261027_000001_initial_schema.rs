//! Initial schema: every table of `docs/spec/01-data-model.md` with its
//! indexes, unique keys, foreign keys and CHECK constraints.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// `issue` — Linear cache.
#[derive(DeriveIden)]
enum Issue {
    Table,
    Id,
    Identifier,
    Title,
    Description,
    Url,
    TeamKey,
    ProjectName,
    StateName,
    StateType,
    Priority,
    LinearEstimate,
    DueDate,
    LabelsJson,
    ParentId,
    SortOrder,
    SubIssueSortOrder,
    CreatorId,
    AssigneeId,
    CreatedAt,
    UpdatedAt,
    StartedAt,
    CompletedAt,
    CanceledAt,
    ArchivedAt,
    IsMine,
    RawJson,
    SyncedAt,
}

/// `issue_relation` — `issue_id` blocks/duplicates/is related to
/// `related_issue_id`.
#[derive(DeriveIden)]
enum IssueRelation {
    Table,
    Id,
    IssueId,
    RelatedIssueId,
    #[sea_orm(iden = "type")]
    RelationType,
}

/// `bucket` — user-defined grouping node.
#[derive(DeriveIden)]
enum Bucket {
    Table,
    Id,
    ParentId,
    Name,
    Weight,
    Position,
    CreatedAt,
    UpdatedAt,
}

/// `placement` — a work sequence (root issue) placed in a bucket.
#[derive(DeriveIden)]
enum Placement {
    Table,
    IssueId,
    BucketId,
    Position,
    PlacedAt,
}

/// `discard` — sequences the user removed from triage.
#[derive(DeriveIden)]
enum Discard {
    Table,
    IssueId,
    DiscardedAt,
    Reason,
}

/// `work_event` — append-only raw work reports.
#[derive(DeriveIden)]
enum WorkEvent {
    Table,
    Id,
    Machine,
    Kind,
    Ts,
    SessionId,
    ParentSessionId,
    Ticket,
    Role,
    Source,
    Confidence,
    PayloadJson,
}

/// `work_interval` — derived, fully recomputable.
#[derive(DeriveIden)]
enum WorkInterval {
    Table,
    Id,
    Ticket,
    Start,
    End,
    Machine,
    SessionId,
    ComputedAt,
}

/// `ingest_cursor` — per-source ingestion position.
#[derive(DeriveIden)]
enum IngestCursor {
    Table,
    Source,
    Position,
    UpdatedAt,
}

/// `estimate_aspect` — extracted text aspects per issue.
#[derive(DeriveIden)]
enum EstimateAspect {
    Table,
    IssueId,
    Aspect,
    Text,
    ContentHash,
    Model,
    CreatedAt,
}

/// `embedding` — f32 little-endian vectors per issue/aspect/model.
#[derive(DeriveIden)]
enum Embedding {
    Table,
    IssueId,
    Aspect,
    Model,
    Dim,
    Vector,
    ContentHash,
}

/// `estimate` — predicted effort per issue.
#[derive(DeriveIden)]
enum Estimate {
    Table,
    IssueId,
    Hours,
    P10,
    P90,
    ModelVersion,
    Method,
    CreatedAt,
}

/// `model_artifact` — trained model blobs and metrics.
#[derive(DeriveIden)]
enum ModelArtifact {
    Table,
    Version,
    Kind,
    Blob,
    MetricsJson,
    TrainedAt,
    #[sea_orm(iden = "n_samples")]
    NumSamples,
    IsActive,
}

/// `setting` — key/value JSON state.
#[derive(DeriveIden)]
enum Setting {
    Table,
    Key,
    ValueJson,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(Issue::Table)
                    .col(ColumnDef::new(Issue::Id).text().not_null().primary_key())
                    .col(
                        ColumnDef::new(Issue::Identifier)
                            .text()
                            .not_null()
                            .unique_key(),
                    )
                    .col(ColumnDef::new(Issue::Title).text().not_null())
                    .col(ColumnDef::new(Issue::Description).text())
                    .col(ColumnDef::new(Issue::Url).text().not_null())
                    .col(ColumnDef::new(Issue::TeamKey).text().not_null())
                    .col(ColumnDef::new(Issue::ProjectName).text())
                    .col(ColumnDef::new(Issue::StateName).text().not_null())
                    .col(ColumnDef::new(Issue::StateType).text().not_null())
                    .col(ColumnDef::new(Issue::Priority).integer().not_null())
                    .col(ColumnDef::new(Issue::LinearEstimate).double())
                    .col(ColumnDef::new(Issue::DueDate).text())
                    .col(ColumnDef::new(Issue::LabelsJson).text().not_null())
                    .col(ColumnDef::new(Issue::ParentId).text())
                    .col(ColumnDef::new(Issue::SortOrder).double().not_null())
                    .col(ColumnDef::new(Issue::SubIssueSortOrder).double())
                    .col(ColumnDef::new(Issue::CreatorId).text())
                    .col(ColumnDef::new(Issue::AssigneeId).text())
                    .col(ColumnDef::new(Issue::CreatedAt).text().not_null())
                    .col(ColumnDef::new(Issue::UpdatedAt).text().not_null())
                    .col(ColumnDef::new(Issue::StartedAt).text())
                    .col(ColumnDef::new(Issue::CompletedAt).text())
                    .col(ColumnDef::new(Issue::CanceledAt).text())
                    .col(ColumnDef::new(Issue::ArchivedAt).text())
                    .col(ColumnDef::new(Issue::IsMine).boolean().not_null())
                    .col(ColumnDef::new(Issue::RawJson).text().not_null())
                    .col(ColumnDef::new(Issue::SyncedAt).text().not_null())
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_issue_parent_id")
                    .table(Issue::Table)
                    .col(Issue::ParentId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(IssueRelation::Table)
                    .col(
                        ColumnDef::new(IssueRelation::Id)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(IssueRelation::IssueId).text().not_null())
                    .col(
                        ColumnDef::new(IssueRelation::RelatedIssueId)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(IssueRelation::RelationType)
                            .text()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_issue_relation_related_issue_id")
                    .table(IssueRelation::Table)
                    .col(IssueRelation::RelatedIssueId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(Bucket::Table)
                    .col(
                        ColumnDef::new(Bucket::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(Bucket::ParentId).integer())
                    .col(ColumnDef::new(Bucket::Name).text().not_null())
                    .col(
                        ColumnDef::new(Bucket::Weight)
                            .integer()
                            .not_null()
                            .default(10)
                            .check((
                                "chk_bucket_weight",
                                Expr::col(Bucket::Weight).between(0, 1000),
                            )),
                    )
                    .col(ColumnDef::new(Bucket::Position).double().not_null())
                    .col(ColumnDef::new(Bucket::CreatedAt).text().not_null())
                    .col(ColumnDef::new(Bucket::UpdatedAt).text().not_null())
                    // Deleting a bucket must never cascade: the repository
                    // re-parents children and placements to the parent first.
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_bucket_parent_id")
                            .from(Bucket::Table, Bucket::ParentId)
                            .to(Bucket::Table, Bucket::Id)
                            .on_delete(ForeignKeyAction::Restrict)
                            .on_update(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_bucket_parent_id")
                    .table(Bucket::Table)
                    .col(Bucket::ParentId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(Placement::Table)
                    .col(
                        ColumnDef::new(Placement::IssueId)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(Placement::BucketId).integer())
                    .col(ColumnDef::new(Placement::Position).double().not_null())
                    .col(ColumnDef::new(Placement::PlacedAt).text().not_null())
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_placement_bucket_id")
                            .from(Placement::Table, Placement::BucketId)
                            .to(Bucket::Table, Bucket::Id)
                            .on_delete(ForeignKeyAction::Restrict)
                            .on_update(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_placement_bucket_id")
                    .table(Placement::Table)
                    .col(Placement::BucketId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(Discard::Table)
                    .col(
                        ColumnDef::new(Discard::IssueId)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(Discard::DiscardedAt).text().not_null())
                    .col(ColumnDef::new(Discard::Reason).text())
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(WorkEvent::Table)
                    .col(
                        ColumnDef::new(WorkEvent::Id)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(WorkEvent::Machine).text().not_null())
                    .col(ColumnDef::new(WorkEvent::Kind).text().not_null())
                    .col(ColumnDef::new(WorkEvent::Ts).text().not_null())
                    .col(ColumnDef::new(WorkEvent::SessionId).text().not_null())
                    .col(ColumnDef::new(WorkEvent::ParentSessionId).text())
                    .col(ColumnDef::new(WorkEvent::Ticket).text())
                    .col(ColumnDef::new(WorkEvent::Role).text())
                    .col(ColumnDef::new(WorkEvent::Source).text())
                    .col(ColumnDef::new(WorkEvent::Confidence).double())
                    .col(ColumnDef::new(WorkEvent::PayloadJson).text().not_null())
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_work_event_session_id_ts")
                    .table(WorkEvent::Table)
                    .col(WorkEvent::SessionId)
                    .col(WorkEvent::Ts)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_work_event_ticket")
                    .table(WorkEvent::Table)
                    .col(WorkEvent::Ticket)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(WorkInterval::Table)
                    .col(
                        ColumnDef::new(WorkInterval::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(WorkInterval::Ticket).text().not_null())
                    .col(ColumnDef::new(WorkInterval::Start).text().not_null())
                    .col(ColumnDef::new(WorkInterval::End).text().not_null())
                    .col(ColumnDef::new(WorkInterval::Machine).text().not_null())
                    .col(ColumnDef::new(WorkInterval::SessionId).text().not_null())
                    .col(ColumnDef::new(WorkInterval::ComputedAt).text().not_null())
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_work_interval_ticket_start")
                    .table(WorkInterval::Table)
                    .col(WorkInterval::Ticket)
                    .col(WorkInterval::Start)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(IngestCursor::Table)
                    .col(
                        ColumnDef::new(IngestCursor::Source)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(IngestCursor::Position).text().not_null())
                    .col(ColumnDef::new(IngestCursor::UpdatedAt).text().not_null())
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(EstimateAspect::Table)
                    .col(ColumnDef::new(EstimateAspect::IssueId).text().not_null())
                    .col(ColumnDef::new(EstimateAspect::Aspect).text().not_null())
                    .col(ColumnDef::new(EstimateAspect::Text).text().not_null())
                    .col(
                        ColumnDef::new(EstimateAspect::ContentHash)
                            .text()
                            .not_null(),
                    )
                    .col(ColumnDef::new(EstimateAspect::Model).text().not_null())
                    .col(ColumnDef::new(EstimateAspect::CreatedAt).text().not_null())
                    .primary_key(
                        Index::create()
                            .col(EstimateAspect::IssueId)
                            .col(EstimateAspect::Aspect),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(Embedding::Table)
                    .col(ColumnDef::new(Embedding::IssueId).text().not_null())
                    .col(ColumnDef::new(Embedding::Aspect).text().not_null())
                    .col(ColumnDef::new(Embedding::Model).text().not_null())
                    .col(ColumnDef::new(Embedding::Dim).integer().not_null())
                    .col(ColumnDef::new(Embedding::Vector).blob().not_null())
                    .col(ColumnDef::new(Embedding::ContentHash).text().not_null())
                    .primary_key(
                        Index::create()
                            .col(Embedding::IssueId)
                            .col(Embedding::Aspect)
                            .col(Embedding::Model),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(Estimate::Table)
                    .col(
                        ColumnDef::new(Estimate::IssueId)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(Estimate::Hours).double().not_null())
                    .col(ColumnDef::new(Estimate::P10).double().not_null())
                    .col(ColumnDef::new(Estimate::P90).double().not_null())
                    .col(ColumnDef::new(Estimate::ModelVersion).text().not_null())
                    .col(ColumnDef::new(Estimate::Method).text().not_null())
                    .col(ColumnDef::new(Estimate::CreatedAt).text().not_null())
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(ModelArtifact::Table)
                    .col(
                        ColumnDef::new(ModelArtifact::Version)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(ModelArtifact::Kind).text().not_null())
                    .col(ColumnDef::new(ModelArtifact::Blob).blob().not_null())
                    .col(ColumnDef::new(ModelArtifact::MetricsJson).text().not_null())
                    .col(ColumnDef::new(ModelArtifact::TrainedAt).text().not_null())
                    .col(
                        ColumnDef::new(ModelArtifact::NumSamples)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ModelArtifact::IsActive)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(Setting::Table)
                    .col(ColumnDef::new(Setting::Key).text().not_null().primary_key())
                    .col(ColumnDef::new(Setting::ValueJson).text().not_null())
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Children before parents: SQLite turns DROP TABLE into an implicit
        // `DELETE FROM`, which would violate the foreign keys in the other
        // order.
        macro_rules! drop_table {
            ($table:path) => {
                manager
                    .drop_table(Table::drop().table($table).to_owned())
                    .await?
            };
        }

        drop_table!(Setting::Table);
        drop_table!(ModelArtifact::Table);
        drop_table!(Estimate::Table);
        drop_table!(Embedding::Table);
        drop_table!(EstimateAspect::Table);
        drop_table!(IngestCursor::Table);
        drop_table!(WorkInterval::Table);
        drop_table!(WorkEvent::Table);
        drop_table!(Discard::Table);
        drop_table!(Placement::Table);
        drop_table!(Bucket::Table);
        drop_table!(IssueRelation::Table);
        drop_table!(Issue::Table);

        Ok(())
    }
}
