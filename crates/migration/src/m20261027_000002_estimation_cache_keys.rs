//! Cache keys of the estimation pipeline (`docs/spec/06-estimation.md` §0).
//!
//! Two columns:
//!
//! * `embedding.text_hash` — `sha256(aspect text)`, so a vector can be looked
//!   up by the text it was made from instead of by the issue that happened to
//!   carry it first (identical aspect texts are embedded once). Indexed with
//!   the model, the other half of the key.
//! * `estimate.content_hash` — the extraction key
//!   (`sha256(content) + chat_model + prompt_version`) the prediction was
//!   computed from; with `model_version` it is the prediction cache key.
//!
//! Both default to the empty string, which no real hash equals: rows written
//! before this migration are stale by construction and are recomputed.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// `embedding` — f32 little-endian vectors per issue/aspect/model.
#[derive(DeriveIden)]
enum Embedding {
    Table,
    Model,
    TextHash,
}

/// `estimate` — predicted effort per issue.
#[derive(DeriveIden)]
enum Estimate {
    Table,
    ContentHash,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Embedding::Table)
                    .add_column(
                        ColumnDef::new(Embedding::TextHash)
                            .text()
                            .not_null()
                            .default(""),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_embedding_text_hash_model")
                    .table(Embedding::Table)
                    .col(Embedding::TextHash)
                    .col(Embedding::Model)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(Estimate::Table)
                    .add_column(
                        ColumnDef::new(Estimate::ContentHash)
                            .text()
                            .not_null()
                            .default(""),
                    )
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_index(
                Index::drop()
                    .name("idx_embedding_text_hash_model")
                    .table(Embedding::Table)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(Embedding::Table)
                    .drop_column(Embedding::TextHash)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(Estimate::Table)
                    .drop_column(Estimate::ContentHash)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_migration_is_named_after_the_spec() {
        assert_eq!(Migration.name(), "m20261027_000002_estimation_cache_keys");
    }
}
