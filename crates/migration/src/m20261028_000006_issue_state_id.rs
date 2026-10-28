//! `issue.state_id` — the Linear UUID of the workflow state an issue is in
//! (`docs/spec/02-linear-sync.md` §Mutations).
//!
//! The name and the type of the state were already cached; the id is what the
//! "Mark done" / "Mark canceled" commands send, and what an undo puts back.
//! It is nullable because rows synced before this migration do not have one —
//! the command is then simply not offered, instead of guessing a state by name.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Issue {
    Table,
    StateId,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Issue::Table)
                    .add_column(ColumnDef::new(Issue::StateId).string().null())
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Issue::Table)
                    .drop_column(Issue::StateId)
                    .to_owned(),
            )
            .await
    }
}
