//! `estimate` / `estimate_aspect` / `embedding` / `model_artifact`
//! repositories — the storage side of the estimation pipeline
//! (docs/spec/06-estimation.md).

use sea_orm::entity::prelude::*;
use sea_orm::{DatabaseConnection, QueryOrder, Set, TransactionTrait};

use crate::entity;
use crate::error::{Error, Result};
use crate::row::{EmbeddingRow, EstimateAspectRow, EstimateRow, ModelArtifactRow};

// ---------------------------------------------------------------- estimates

/// Insert or replace the estimate of one issue.
pub async fn upsert_estimate(db: &impl ConnectionTrait, row: &EstimateRow) -> Result<()> {
    let active: entity::estimate::ActiveModel = row.into();
    entity::estimate::Entity::insert(active)
        .on_conflict(crate::repo::util::upsert_on_primary_key::<
            entity::estimate::Entity,
        >())
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// Insert or replace many estimates in one transaction.
pub async fn upsert_estimates(db: &DatabaseConnection, rows: &[EstimateRow]) -> Result<usize> {
    let rows = rows.to_vec();
    let written = db
        .transaction::<_, _, Error>(|txn| {
            Box::pin(async move {
                let mut written = 0;
                for row in &rows {
                    upsert_estimate(txn, row).await?;
                    written += 1;
                }
                Ok(written)
            })
        })
        .await?;
    Ok(written)
}

/// The estimate of one issue.
pub async fn get_estimate(
    db: &impl ConnectionTrait,
    issue_id: &str,
) -> Result<Option<EstimateRow>> {
    Ok(entity::estimate::Entity::find_by_id(issue_id.to_owned())
        .one(db)
        .await?
        .map(EstimateRow::from))
}

/// Every estimate, ordered by issue id.
pub async fn estimates(db: &impl ConnectionTrait) -> Result<Vec<EstimateRow>> {
    Ok(entity::estimate::Entity::find()
        .order_by_asc(entity::estimate::Column::IssueId)
        .all(db)
        .await?
        .into_iter()
        .map(EstimateRow::from)
        .collect())
}

/// Delete the estimate of one issue. Returns whether a row was deleted.
pub async fn delete_estimate(db: &impl ConnectionTrait, issue_id: &str) -> Result<bool> {
    let result = entity::estimate::Entity::delete_by_id(issue_id.to_owned())
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

// ------------------------------------------------------------------ aspects

/// Insert or replace one aspect of one issue.
pub async fn upsert_aspect(db: &impl ConnectionTrait, row: &EstimateAspectRow) -> Result<()> {
    let active: entity::estimate_aspect::ActiveModel = row.into();
    entity::estimate_aspect::Entity::insert(active)
        .on_conflict(crate::repo::util::upsert_on_primary_key::<
            entity::estimate_aspect::Entity,
        >())
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// Insert or replace many aspects in one transaction.
pub async fn upsert_aspects(db: &DatabaseConnection, rows: &[EstimateAspectRow]) -> Result<usize> {
    let rows = rows.to_vec();
    let written = db
        .transaction::<_, _, Error>(|txn| {
            Box::pin(async move {
                let mut written = 0;
                for row in &rows {
                    upsert_aspect(txn, row).await?;
                    written += 1;
                }
                Ok(written)
            })
        })
        .await?;
    Ok(written)
}

/// Every aspect, ordered by issue id then aspect.
pub async fn aspects(db: &impl ConnectionTrait) -> Result<Vec<EstimateAspectRow>> {
    Ok(entity::estimate_aspect::Entity::find()
        .order_by_asc(entity::estimate_aspect::Column::IssueId)
        .order_by_asc(entity::estimate_aspect::Column::Aspect)
        .all(db)
        .await?
        .into_iter()
        .map(EstimateAspectRow::from)
        .collect())
}

/// The aspects of one issue.
pub async fn aspects_for_issue(
    db: &impl ConnectionTrait,
    issue_id: &str,
) -> Result<Vec<EstimateAspectRow>> {
    Ok(entity::estimate_aspect::Entity::find()
        .filter(entity::estimate_aspect::Column::IssueId.eq(issue_id))
        .order_by_asc(entity::estimate_aspect::Column::Aspect)
        .all(db)
        .await?
        .into_iter()
        .map(EstimateAspectRow::from)
        .collect())
}

/// Drop every aspect of one issue (they are recomputed from the content hash).
pub async fn delete_aspects_for_issue(db: &impl ConnectionTrait, issue_id: &str) -> Result<u64> {
    let result = entity::estimate_aspect::Entity::delete_many()
        .filter(entity::estimate_aspect::Column::IssueId.eq(issue_id))
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}

// --------------------------------------------------------------- embeddings

/// Insert or replace one embedding.
pub async fn upsert_embedding(db: &impl ConnectionTrait, row: &EmbeddingRow) -> Result<()> {
    let active: entity::embedding::ActiveModel = row.into();
    entity::embedding::Entity::insert(active)
        .on_conflict(crate::repo::util::upsert_on_primary_key::<
            entity::embedding::Entity,
        >())
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// Insert or replace many embeddings in one transaction.
pub async fn upsert_embeddings(db: &DatabaseConnection, rows: &[EmbeddingRow]) -> Result<usize> {
    let rows = rows.to_vec();
    let written = db
        .transaction::<_, _, Error>(|txn| {
            Box::pin(async move {
                let mut written = 0;
                for row in &rows {
                    upsert_embedding(txn, row).await?;
                    written += 1;
                }
                Ok(written)
            })
        })
        .await?;
    Ok(written)
}

/// Every embedding, ordered by issue id, aspect then model.
pub async fn embeddings(db: &impl ConnectionTrait) -> Result<Vec<EmbeddingRow>> {
    Ok(entity::embedding::Entity::find()
        .order_by_asc(entity::embedding::Column::IssueId)
        .order_by_asc(entity::embedding::Column::Aspect)
        .order_by_asc(entity::embedding::Column::Model)
        .all(db)
        .await?
        .into_iter()
        .map(EmbeddingRow::from)
        .collect())
}

/// Every embedding of one issue.
pub async fn embeddings_for_issue(
    db: &impl ConnectionTrait,
    issue_id: &str,
) -> Result<Vec<EmbeddingRow>> {
    Ok(entity::embedding::Entity::find()
        .filter(entity::embedding::Column::IssueId.eq(issue_id))
        .order_by_asc(entity::embedding::Column::Aspect)
        .all(db)
        .await?
        .into_iter()
        .map(EmbeddingRow::from)
        .collect())
}

/// The first embedding made from the text `text_hash` with `embedding_model`,
/// whatever issue it belongs to (spec 06 §0: a vector is looked up by the text
/// it embeds, so identical texts are embedded once).
///
/// Ordered by issue id so the choice is deterministic when the same text has
/// been embedded for several issues.
pub async fn embedding_by_text(
    db: &impl ConnectionTrait,
    text_hash: &str,
    embedding_model: &str,
) -> Result<Option<EmbeddingRow>> {
    Ok(entity::embedding::Entity::find()
        .filter(entity::embedding::Column::TextHash.eq(text_hash))
        .filter(entity::embedding::Column::Model.eq(embedding_model))
        .order_by_asc(entity::embedding::Column::IssueId)
        .order_by_asc(entity::embedding::Column::Aspect)
        .one(db)
        .await?
        .map(EmbeddingRow::from))
}

/// One embedding, identified by its whole primary key.
pub async fn embedding(
    db: &impl ConnectionTrait,
    issue_id: &str,
    aspect: &str,
    model: &str,
) -> Result<Option<EmbeddingRow>> {
    Ok(entity::embedding::Entity::find_by_id((
        issue_id.to_owned(),
        aspect.to_owned(),
        model.to_owned(),
    ))
    .one(db)
    .await?
    .map(EmbeddingRow::from))
}

// ----------------------------------------------------------- model artifacts

/// Insert or replace one trained model artifact.
pub async fn save_artifact(db: &impl ConnectionTrait, row: &ModelArtifactRow) -> Result<()> {
    let active: entity::model_artifact::ActiveModel = row.into();
    entity::model_artifact::Entity::insert(active)
        .on_conflict(crate::repo::util::upsert_on_primary_key::<
            entity::model_artifact::Entity,
        >())
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// One artifact by version.
pub async fn artifact(
    db: &impl ConnectionTrait,
    version: &str,
) -> Result<Option<ModelArtifactRow>> {
    Ok(
        entity::model_artifact::Entity::find_by_id(version.to_owned())
            .one(db)
            .await?
            .map(ModelArtifactRow::from),
    )
}

/// Every artifact, most recently trained first.
pub async fn artifacts(db: &impl ConnectionTrait) -> Result<Vec<ModelArtifactRow>> {
    Ok(entity::model_artifact::Entity::find()
        .order_by_desc(entity::model_artifact::Column::TrainedAt)
        .order_by_asc(entity::model_artifact::Column::Version)
        .all(db)
        .await?
        .into_iter()
        .map(ModelArtifactRow::from)
        .collect())
}

/// The artifact marked active, if any.
pub async fn active_artifact(db: &impl ConnectionTrait) -> Result<Option<ModelArtifactRow>> {
    Ok(entity::model_artifact::Entity::find()
        .filter(entity::model_artifact::Column::IsActive.eq(true))
        .one(db)
        .await?
        .map(ModelArtifactRow::from))
}

/// Mark `version` as the active artifact and clear the flag on every other
/// one, in a single transaction.
pub async fn set_active_artifact(db: &DatabaseConnection, version: &str) -> Result<()> {
    let version = version.to_owned();
    db.transaction::<_, _, Error>(|txn| {
        Box::pin(async move {
            entity::model_artifact::Entity::update_many()
                .set(entity::model_artifact::ActiveModel {
                    is_active: Set(false),
                    ..Default::default()
                })
                .exec(txn)
                .await?;

            let updated = entity::model_artifact::Entity::update_many()
                .set(entity::model_artifact::ActiveModel {
                    is_active: Set(true),
                    ..Default::default()
                })
                .filter(entity::model_artifact::Column::Version.eq(version.as_str()))
                .exec(txn)
                .await?
                .rows_affected;

            if updated == 0 {
                return Err(Error::Db(sea_orm::DbErr::RecordNotFound(format!(
                    "model artifact {version}"
                ))));
            }
            Ok(())
        })
    })
    .await?;
    Ok(())
}

/// Delete every embedding of one issue (used when its content changed).
pub async fn delete_embeddings_for_issue(db: &impl ConnectionTrait, issue_id: &str) -> Result<u64> {
    let result = entity::embedding::Entity::delete_many()
        .filter(entity::embedding::Column::IssueId.eq(issue_id))
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}
