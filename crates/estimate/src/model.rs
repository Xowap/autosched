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
/// regressors, the cross-validation or *what `model_version` hashes* change,
/// so the next run trains again instead of reusing an artefact that was built
/// by other code or under another version scheme.
pub const FEATURE_VERSION: &str = "features-v2";

/// The grid the labels are quantised to in `model_version`: `ln(hours)` is
/// rounded to a multiple of `1 / LABEL_GRID` (spec 06 §0).
///
/// A label that moved by less than half a step is the same label: re-derived
/// work intervals move by seconds, and refitting a model over minutes of CPU
/// for that would make every re-ingest a retrain. `16` is a ≈6.4 % relative
/// step, so a real edit (moving time between tickets, fixing an interval) still
/// retrains.
pub const LABEL_GRID: f64 = 16.0;

/// The `model_version` of spec 06 §0: what makes an artefact reusable.
///
/// It is the hash of the **training set** — the identifier and the quantised
/// label of every example — plus everything that decides what the features
/// *mean*: [`FEATURE_VERSION`], the embedding model, and the extraction
/// contract (chat model + [`PROMPT_VERSION`], which is what makes two runs
/// produce the same aspect texts at all).
///
/// It is deliberately *not* keyed by the aspect texts of the examples: editing
/// one ticket re-extracts it and recomputes *its own* prediction (the
/// prediction is keyed by the issue's content hash, spec 06 §0), which is a
/// cache miss for that ticket only. Refitting the whole model because one
/// ticket's wording moved costs minutes of CPU and changes nothing a user
/// asked for. A change of the contract that re-derives *every* text (another
/// chat model, another prompt version) or another embedding model is in the
/// hash, so the artefact is rebuilt then.
///
/// The examples of `training_examples` are already ordered by identifier;
/// sorting here keeps the hash stable for any caller.
pub fn model_version(
    examples: &[TrainingExample],
    embedding_model: &str,
    chat_model: &str,
) -> String {
    let mut entries: Vec<String> = examples
        .iter()
        .map(|example| {
            format!(
                "{}|{}",
                example.issue.identifier(),
                label_token(example.hours)
            )
        })
        .collect();
    entries.sort();

    let mut hasher = Sha256::new();
    for entry in entries {
        hasher.update(entry.as_bytes());
        hasher.update(b"\n");
    }
    let set = hex::encode(hasher.finalize());
    format!(
        "{}-{}",
        feature_space(embedding_model, chat_model),
        &set[..16]
    )
}

/// What decides what the features *mean*: [`FEATURE_VERSION`], the embedding
/// model (the same text embedded by another model is another vector) and the
/// extraction contract (chat model + [`PROMPT_VERSION`]). The prefix of every
/// `model_version`: two versions sharing it can predict each other's issues.
fn feature_space(embedding_model: &str, chat_model: &str) -> String {
    let mut hasher = Sha256::new();
    for part in [
        FEATURE_VERSION,
        embedding_model,
        chat_model,
        crate::aspects::PROMPT_VERSION,
    ] {
        hasher.update(part.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hex::encode(hasher.finalize());
    format!("{FEATURE_VERSION}-{}", &digest[..8])
}

/// How long a model whose feature space is still current is kept although its
/// training set moved (spec 06 §0.1): the data changes slowly, a refit costs
/// minutes of CPU, so it happens at most once a day.
pub const RETRAIN_INTERVAL: chrono::TimeDelta = chrono::TimeDelta::hours(24);

/// `true` when the artefact of `active` can stand in for a model of
/// `version`: same feature space, trained less than [`RETRAIN_INTERVAL`] ago.
pub fn reusable(active: &ActiveModel, version: &str, now: DateTime<Utc>) -> bool {
    let space = |version: &str| version.rsplit_once('-').map(|(space, _)| space.to_owned());
    active.version == version
        || (space(&active.version) == space(version) && now - active.trained_at < RETRAIN_INTERVAL)
}

/// The label of one example as `model_version` sees it: a positive hour count
/// on the coarse grid of [`LABEL_GRID`].
fn label_token(hours: f64) -> i64 {
    (hours.ln() * LABEL_GRID).round() as i64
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
    /// When it was trained.
    pub trained_at: DateTime<Utc>,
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
        trained_at: row.trained_at,
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::aspects::{Aspects, SizeHint, Uncertainty};
    use crate::dataset::CachedIssue;

    /// A training example of `identifier`, `hours` worked, with `text` as its
    /// outcome aspect.
    fn example(identifier: &str, hours: f64, text: &str) -> TrainingExample {
        let cached = CachedIssue {
            content: crate::aspects::IssueContent {
                issue_id: identifier.to_owned(),
                identifier: identifier.to_owned(),
                title: format!("Issue {identifier}"),
                description: None,
                labels: Vec::new(),
                team_key: "KFF".to_owned(),
                project_name: None,
                parent_title: None,
                children_titles: Vec::new(),
                linear_estimate: None,
            },
            priority: 3,
            due_date: None,
            completed: true,
            open: false,
        };
        TrainingExample {
            issue: IssueFeatures {
                issue: cached,
                aspects: Aspects {
                    outcome: text.to_owned(),
                    work_type: "feature".to_owned(),
                    technical_scope: "a form".to_owned(),
                    complexity: "none".to_owned(),
                    domain: "internal".to_owned(),
                    size_hint: SizeHint::M,
                    uncertainty: Uncertainty::Low,
                },
                embeddings: std::array::from_fn(|_| vec![0.0, 1.0]),
            },
            hours,
            y: hours.ln(),
        }
    }

    fn version(examples: &[TrainingExample]) -> String {
        model_version(examples, "openai/text-embedding-3-small", "some/chat-model")
    }

    #[test]
    fn a_label_that_barely_moved_is_the_same_label() {
        // A re-derived interval moves a label by seconds: the grid of
        // `LABEL_GRID` absorbs it, so an ingest that re-computes the intervals
        // does not retrain.
        let mut jittered = vec![example("KFF-1", 4.0, "a")];
        assert_eq!(version(&jittered), version(&[example("KFF-1", 4.0, "a")]));
        jittered[0] = example("KFF-1", 4.0 + 36.0 / 3600.0, "a");
        assert_eq!(
            version(&jittered),
            version(&[example("KFF-1", 4.0, "a")]),
            "36 seconds on a four-hour label is the same label"
        );
        // A change of the order of the step is a different label.
        assert_ne!(
            version(&[example("KFF-1", 4.5, "a")]),
            version(&[example("KFF-1", 4.0, "a")])
        );
    }

    #[test]
    fn the_version_holds_the_examples_and_their_labels() {
        let base = vec![example("KFF-1", 4.0, "a"), example("KFF-2", 2.0, "b")];
        // Another example, another version.
        let mut added = base.clone();
        added.push(example("KFF-3", 1.0, "c"));
        assert_ne!(version(&base), version(&added));
        // The order of the examples does not matter.
        let mut reordered = base.clone();
        reordered.reverse();
        assert_eq!(version(&base), version(&reordered));
        // Another label, another version (far beyond the grid).
        let mut relabelled = base.clone();
        relabelled[0] = example("KFF-1", 9.0, "a");
        assert_ne!(version(&base), version(&relabelled));
    }

    #[test]
    fn the_text_of_an_example_is_not_part_of_the_version() {
        // Editing one ticket re-extracts it and recomputes its own prediction;
        // it does not refit the model for every ticket (spec 06 §0).
        let base = vec![example("KFF-1", 4.0, "a form is validated")];
        let edited = vec![example("KFF-1", 4.0, "a form is validated twice")];
        assert_eq!(version(&base), version(&edited));
    }

    #[test]
    fn what_makes_the_features_meaningful_is_part_of_the_version() {
        let examples = vec![example("KFF-1", 4.0, "a")];
        let chat = model_version(
            &examples,
            "openai/text-embedding-3-small",
            "some/chat-model",
        );
        assert_ne!(
            chat,
            model_version(
                &examples,
                "openai/text-embedding-3-small",
                "other/chat-model"
            ),
            "another chat model re-extracts every text"
        );
        assert_ne!(
            chat,
            model_version(&examples, "another/embedding-model", "some/chat-model"),
            "another embedding model is another vector space"
        );
        assert!(chat.starts_with(FEATURE_VERSION), "{chat}");
    }
}
