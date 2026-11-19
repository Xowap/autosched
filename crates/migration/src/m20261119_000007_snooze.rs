//! `snooze` — tickets deferred to the next working morning
//! (`docs/spec/03-work-sequences.md` §Snoozed tickets).
//!
//! A snooze is user state, not a Linear fact: it lives next to `discard` and
//! `placement` and never touches the issue cache. One row per ticket, its
//! `until` the end of the snooze; expired rows are simply not active anymore.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Snooze {
    Table,
    IssueId,
    Until,
    SnoozedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(Snooze::Table)
                    .col(
                        ColumnDef::new(Snooze::IssueId)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(Snooze::Until).text().not_null())
                    .col(ColumnDef::new(Snooze::SnoozedAt).text().not_null())
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(Snooze::Table).to_owned())
            .await
    }
}
