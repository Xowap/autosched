//! The fitted model and its `model_artifact` row (`docs/spec/06-estimation.md`
//! §5).

use autosched_db::repo;
use autosched_db::row::ModelArtifactRow;
use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::aspects::TEXT_ASPECTS;
use crate::dataset::{IssueFeatures, TrainingExample};
use crate::error::{Error, Result};
use crate::eval::EvalReport;
use crate::features::{AspectEmbeddings, FeatureLayout, ModelInput, Pca};
use crate::regressor::{FittedRegressor, Method, Prediction, Regressor, TrainingRow};

/// `model_artifact.kind` of the artefacts this crate writes.
pub const ARTIFACT_KIND: &str = "estimate-model-v1";

/// Version of the feature code (spec 06 §0).
///
/// It is part of `model_version`: bump it whenever the features, the PCA, the
/// regressors or the cross-validation change, so the next run trains again
/// instead of reusing an artefact that was built by other code.
pub const FEATURE_VERSION: &str = "features-v1";

/// The `model_version` of spec 06 §0: the hash of the training set — the
/// identifier, the label and the embedding hashes of every example — plus
/// [`FEATURE_VERSION`].
///
/// The artefact is only reused when this hash is unchanged, so a new work
/// interval (a new label), a re-extracted issue (new aspect texts) or another
/// embedding model (other vectors for the same texts) retrains.
pub fn model_version(examples: &[TrainingExample], embedding_model: &str) -> String {
    // The examples of `training_examples` are already ordered by identifier;
    // sorting here keeps the hash stable for any caller.
    let mut entries: Vec<String> = examples
        .iter()
        .map(|example| {
            format!(
                "{}|{:.6}|{}",
                example.issue.identifier(),
                example.hours,
                example.issue.aspect_text_hashes().join(",")
            )
        })
        .collect();
    entries.sort();

    let mut hasher = Sha256::new();
    hasher.update(FEATURE_VERSION.as_bytes());
    hasher.update(b"\n");
    // The vectors, not just the texts: the same text embedded by another
    // model is another vector (spec 06 §0).
    hasher.update(embedding_model.as_bytes());
    for entry in entries {
        hasher.update(b"\n");
        hasher.update(entry.as_bytes());
    }
    let digest = hex::encode(hasher.finalize());
    format!("{FEATURE_VERSION}-{}", &digest[..16])
}

/// The concatenation of the five normalized aspect embeddings: the space the
/// kNN measures cosine similarity in (spec 06 §5).
pub fn concat_embeddings(embeddings: &AspectEmbeddings) -> Vec<f32> {
    embeddings
        .iter()
        .flat_map(|vector| vector.iter().copied())
        .collect()
}

/// A fitted estimate model: one PCA per text aspect plus the regressor
/// (spec 06 §4, §5).
///
/// The whole struct is what `model_artifact.blob` carries, as JSON.
#[derive(Serialize, Deserialize)]
pub struct FittedModel {
    pca: [Pca; TEXT_ASPECTS.len()],
    regressor: FittedRegressor,
}

impl FittedModel {
    /// Fit a model of `method` on `examples`.
    ///
    /// `examples` may be empty: the `prior` of spec 06 §5 is the model to
    /// start with, and its PCA then contributes no dimensions at all.
    pub fn fit(examples: &[TrainingExample], method: Method) -> Result<Self> {
        let issues: Vec<&IssueFeatures> = examples.iter().map(|example| &example.issue).collect();
        let pca = fit_pca(&issues)?;
        let layout = FeatureLayout::new(pca[0].components());
        let rows = training_rows(&pca, layout, examples)?;

        let mut regressor = FittedRegressor::new(method);
        regressor.fit(&rows, layout)?;
        Ok(Self { pca, regressor })
    }

    /// The method this model was fitted with.
    pub fn method(&self) -> Method {
        self.regressor.method()
    }

    /// The feature layout the model was fitted with.
    pub fn layout(&self) -> FeatureLayout {
        FeatureLayout::new(self.pca[0].components())
    }

    /// What the model reads about one issue.
    pub fn input(&self, issue: &IssueFeatures) -> Result<ModelInput> {
        input_of(&self.pca, self.layout(), issue)
    }

    /// Predict one issue.
    pub fn predict(&self, issue: &IssueFeatures) -> Result<Prediction> {
        self.regressor.predict(&self.input(issue)?)
    }

    /// The serialized artefact.
    pub fn to_blob(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    /// Read an artefact back.
    pub fn from_blob(version: &str, blob: &[u8]) -> Result<Self> {
        serde_json::from_slice(blob).map_err(|source| Error::Artifact {
            version: version.to_owned(),
            message: source.to_string(),
        })
    }
}

/// Fit one PCA per text aspect on `issues` (spec 06 §4).
///
/// The cross-validation of spec 06 §5 calls this on the training part of every
/// fold, so the projections never see the examples they are scored on.
pub(crate) fn fit_pca(issues: &[&IssueFeatures]) -> Result<[Pca; TEXT_ASPECTS.len()]> {
    let mut pca = Vec::with_capacity(TEXT_ASPECTS.len());
    for index in 0..TEXT_ASPECTS.len() {
        let rows: Vec<Vec<f32>> = issues
            .iter()
            .map(|issue| issue.embeddings[index].clone())
            .collect();
        pca.push(Pca::fit(&rows)?);
    }
    pca.try_into().map_err(|_| {
        Error::Model(format!(
            "{} PCA expected, one per text aspect",
            TEXT_ASPECTS.len()
        ))
    })
}

/// The training rows of `examples` under `pca` (spec 06 §4, §5).
pub(crate) fn training_rows(
    pca: &[Pca; TEXT_ASPECTS.len()],
    layout: FeatureLayout,
    examples: &[TrainingExample],
) -> Result<Vec<TrainingRow>> {
    examples
        .iter()
        .map(|example| {
            Ok(TrainingRow {
                input: input_of(pca, layout, &example.issue)?,
                y: example.y,
            })
        })
        .collect()
}

/// The model input of one issue: the concatenated embeddings for the kNN, the
/// PCA projections plus the numeric block for the trees.
pub(crate) fn input_of(
    pca: &[Pca; TEXT_ASPECTS.len()],
    layout: FeatureLayout,
    issue: &IssueFeatures,
) -> Result<ModelInput> {
    Ok(ModelInput {
        embeddings: concat_embeddings(&issue.embeddings),
        features: layout.features(pca, &issue.embeddings, &issue.numeric())?,
    })
}

/// An artefact together with the version it is stored under and the
/// cross-validation that picked it.
pub struct ActiveModel {
    /// `model_artifact.version` = the [`model_version`] of its training set.
    pub version: String,
    /// The model itself.
    pub model: FittedModel,
    /// The metrics stored with the artefact (`metrics_json`).
    pub metrics: EvalReport,
}

/// Store `model` under `version` and make it the active artefact (spec 06 §5).
///
/// `version` is the [`model_version`] of its training set: a later run with
/// the same training set finds it and skips the training.
pub async fn save(
    db: &DatabaseConnection,
    model: &FittedModel,
    metrics: &EvalReport,
    version: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    let row = ModelArtifactRow {
        version: version.to_owned(),
        kind: ARTIFACT_KIND.to_owned(),
        blob: model.to_blob()?,
        metrics_json: serde_json::to_string(metrics)?,
        trained_at: now,
        n_samples: i32::try_from(metrics.n).map_err(|_| {
            Error::Model(format!("{} training examples do not fit an i32", metrics.n))
        })?,
        is_active: false,
    };
    repo::estimates::save_artifact(db, &row).await?;
    repo::estimates::set_active_artifact(db, version).await?;
    Ok(())
}

/// The active artefact, if any.
pub async fn active(db: &DatabaseConnection) -> Result<Option<ActiveModel>> {
    let Some(row) = repo::estimates::active_artifact(db).await? else {
        return Ok(None);
    };
    if row.kind != ARTIFACT_KIND {
        return Err(Error::Artifact {
            version: row.version,
            message: format!("unknown kind {:?}", row.kind),
        });
    }
    let model = FittedModel::from_blob(&row.version, &row.blob)?;
    let metrics: EvalReport =
        serde_json::from_str(&row.metrics_json).map_err(|source| Error::Artifact {
            version: row.version.clone(),
            message: format!("unreadable metrics: {source}"),
        })?;
    Ok(Some(ActiveModel {
        version: row.version,
        model,
        metrics,
    }))
}
