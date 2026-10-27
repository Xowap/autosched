//! Linear and Everhour accounts (`docs/spec/13-multi-account.md`).
//!
//! Three changes:
//!
//! * `linear_account` — one row per Linear workspace (the API key is in the
//!   keyring under `linear/<id>`, never here).
//! * `everhour_account` — one row per Everhour account (`everhour/<id>`).
//! * `issue.account_id` and the uniqueness of an issue: `(account_id,
//!   identifier)` instead of `identifier` alone. Linear UUIDs stay globally
//!   unique, but two workspaces may both use `ABC-1`, and each is then a
//!   different issue.
//!
//! SQLite cannot drop the unique constraint the initial migration put on
//! `issue.identifier` (it is an implicit `sqlite_autoindex`), so the last part
//! rebuilds the table the way SQLite documents: create the new table, copy the
//! rows, drop the old one, rename. Nothing references `issue` by foreign key,
//! so no other table is touched by the rebuild.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// `linear_account` — a connected Linear workspace.
#[derive(DeriveIden)]
enum LinearAccount {
    Table,
    Id,
    Name,
    Enabled,
    BaseUrl,
    WorkspaceId,
    WorkspaceUrlKey,
    ViewerId,
    ViewerName,
    CreatedAt,
}

/// `everhour_account` — a connected Everhour account.
#[derive(DeriveIden)]
enum EverhourAccount {
    Table,
    Id,
    Name,
    Enabled,
    BaseUrl,
    UserId,
    UserName,
    CreatedAt,
}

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
    AccountId,
}

/// The name of the rebuilt table while it is being filled.
const ISSUE_NEW: &str = "issue_new";

/// The columns of `issue`, in table order (the copy of the rebuild).
const ISSUE_COLUMNS: &[&str] = &[
    "id",
    "identifier",
    "title",
    "description",
    "url",
    "team_key",
    "project_name",
    "state_name",
    "state_type",
    "priority",
    "linear_estimate",
    "due_date",
    "labels_json",
    "parent_id",
    "sort_order",
    "sub_issue_sort_order",
    "creator_id",
    "assignee_id",
    "created_at",
    "updated_at",
    "started_at",
    "completed_at",
    "canceled_at",
    "archived_at",
    "is_mine",
    "raw_json",
    "synced_at",
];

/// The `issue` table as it is after this migration: the initial columns plus
/// `account_id`, with the identifier unique *per account*.
fn issue_table(name: &str) -> TableCreateStatement {
    Table::create()
        .table(Alias::new(name))
        .col(ColumnDef::new(Issue::Id).text().not_null().primary_key())
        .col(ColumnDef::new(Issue::Identifier).text().not_null())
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
        // Nullable: issues cached before accounts existed have no account yet;
        // the next sync of an account stamps them (spec 13).
        .col(ColumnDef::new(Issue::AccountId).integer())
        .foreign_key(
            ForeignKey::create()
                .name("fk_issue_account_id")
                .from(Alias::new(name), Issue::AccountId)
                .to(LinearAccount::Table, LinearAccount::Id)
                .on_delete(ForeignKeyAction::Cascade)
                .on_update(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(LinearAccount::Table)
                    .col(
                        ColumnDef::new(LinearAccount::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(LinearAccount::Name).text().not_null())
                    .col(ColumnDef::new(LinearAccount::Enabled).boolean().not_null())
                    .col(ColumnDef::new(LinearAccount::BaseUrl).text().not_null())
                    .col(ColumnDef::new(LinearAccount::WorkspaceId).text())
                    .col(ColumnDef::new(LinearAccount::WorkspaceUrlKey).text())
                    .col(ColumnDef::new(LinearAccount::ViewerId).text())
                    .col(ColumnDef::new(LinearAccount::ViewerName).text())
                    .col(ColumnDef::new(LinearAccount::CreatedAt).text().not_null())
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(EverhourAccount::Table)
                    .col(
                        ColumnDef::new(EverhourAccount::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(EverhourAccount::Name).text().not_null())
                    .col(
                        ColumnDef::new(EverhourAccount::Enabled)
                            .boolean()
                            .not_null(),
                    )
                    .col(ColumnDef::new(EverhourAccount::BaseUrl).text().not_null())
                    .col(ColumnDef::new(EverhourAccount::UserId).text())
                    .col(ColumnDef::new(EverhourAccount::UserName).text())
                    .col(ColumnDef::new(EverhourAccount::CreatedAt).text().not_null())
                    .to_owned(),
            )
            .await?;

        // The rebuild of `issue`: new table, copy, drop, rename (SQLite cannot
        // drop the unique constraint of `identifier` in place).
        manager.create_table(issue_table(ISSUE_NEW)).await?;
        let columns = ISSUE_COLUMNS.join(", ");
        let conn = manager.get_connection();
        conn.execute_unprepared(&format!(
            "INSERT INTO {ISSUE_NEW} ({columns}) SELECT {columns} FROM issue"
        ))
        .await?;
        conn.execute_unprepared("DROP TABLE issue").await?;
        conn.execute_unprepared(&format!("ALTER TABLE {ISSUE_NEW} RENAME TO issue"))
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

        // An identifier is unique *per account* (spec 13). The index is on the
        // expression rather than on the column: SQLite treats two `NULL`s as
        // distinct, so issues cached before this migration (no account yet)
        // would otherwise lose the old uniqueness entirely. `COALESCE` makes
        // "no account" one account as far as the rule goes.
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX idx_issue_account_identifier \
             ON issue (COALESCE(account_id, -1), identifier)",
        )
        .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_issue_account_id")
                    .table(Issue::Table)
                    .col(Issue::AccountId)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        manager
            .drop_index(
                Index::drop()
                    .name("idx_issue_account_identifier")
                    .table(Issue::Table)
                    .to_owned(),
            )
            .await?;
        manager
            .drop_index(
                Index::drop()
                    .name("idx_issue_account_id")
                    .table(Issue::Table)
                    .to_owned(),
            )
            .await?;
        conn.execute_unprepared("ALTER TABLE issue DROP COLUMN account_id")
            .await?;
        // The unique constraint of the initial migration was an implicit index
        // of the table; an explicit one describes the same rule.
        manager
            .create_index(
                Index::create()
                    .name("idx_issue_identifier")
                    .table(Issue::Table)
                    .col(Issue::Identifier)
                    .unique()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(EverhourAccount::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(LinearAccount::Table).to_owned())
            .await?;
        Ok(())
    }

    /// The rebuild (create, copy, drop, rename) must land as one step: a
    /// half-applied rebuild would leave no `issue` table at all.
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_migration_is_named_after_what_it_does() {
        assert_eq!(Migration.name(), "m20261027_000004_multi_account");
    }

    #[test]
    fn the_rebuilt_table_carries_every_column_of_the_initial_one() {
        // `account_id` is the only addition; the copy lists the initial
        // columns, so a column the initial migration wrote and this one forgot
        // would lose its data.
        assert_eq!(ISSUE_COLUMNS.len(), 27);
        assert!(!ISSUE_COLUMNS.contains(&"account_id"));
    }
}
