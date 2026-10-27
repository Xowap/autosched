//! `autosched estimate run`: extract → embed → train → predict
//! (`docs/spec/06-estimation.md` §6).

use autosched_db::repo;
use autosched_db::row::{EmbeddingRow, EstimateRow};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use futures::stream;
use sea_orm::DatabaseConnection;

use crate::aspects::{Aspects, TEXT_ASPECTS};
use crate::dataset::{
    self, CachedIssue, IssueFeatures, missing_embedding_count, missing_embeddings,
};
use crate::embedder::{Embedder, MAX_EMBED_BATCH};
use crate::error::{Error, Result};
use crate::eval::{EvalReport, FOLDS, cross_validate};
use crate::extractor::AspectExtractor;
use crate::model::{self, FittedModel};
use crate::regressor::{Method, points_hours, prior_prediction};

/// Requests kept in flight (spec 06 §2).
pub const CONCURRENCY: usize = 4;

/// Options of [`run`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
    /// Cap on the number of issues (re-)extracted in this run.
    pub limit: Option<usize>,
    /// Count the requests that would be made, and write nothing.
    pub dry_run: bool,
}

impl RunOptions {
    /// Options for a full run.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cap the number of issues (re-)extracted.
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Count the requests without making them.
    pub fn dry_run(mut self) -> Self {
        self.dry_run = true;
        self
    }
}

/// An issue whose extraction failed, so it was skipped (spec 06 §1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionFailure {
    /// e.g. `KFF-129`.
    pub identifier: String,
    /// Why it was skipped.
    pub message: String,
}

/// What one `estimate run` did.
#[derive(Debug, Clone, PartialEq)]
pub struct RunReport {
    /// Whether nothing was written.
    pub dry_run: bool,
    /// Cached issues considered.
    pub issues: usize,
    /// Issues (re-)extracted in this run.
    pub extracted: usize,
    /// Issues skipped because their extraction did not produce the payload of
    /// spec 06 §1.
    pub extraction_failures: Vec<ExtractionFailure>,
    /// Aspect vectors written.
    pub embedded: usize,
    /// Labelled training examples used.
    pub training_examples: usize,
    /// The method the cross-validation picked (`None` in a dry run).
    pub method: Option<Method>,
    /// The artefact version written (`None` in a dry run).
    pub model_version: Option<String>,
    /// The cross-validation behind the choice.
    pub metrics: EvalReport,
    /// Estimates written.
    pub predicted: usize,
    /// Issues asked to extract — one chat each, plus the retry of an invalid
    /// reply; in a dry run, the ones it would ask.
    pub llm_calls: usize,
    /// Embeddings requests made; in a dry run, the ones it would make
    /// (five vectors per issue to extract, the missing ones otherwise).
    pub embedding_calls: usize,
}

/// Extract the missing aspects, embed what has none, train the best model and
/// estimate every issue the pipeline knows enough about (spec 06 §6).
///
/// Extraction failures are skipped and reported, never fatal (spec 06 §1);
/// every other failure propagates.
pub async fn run(
    db: &DatabaseConnection,
    extractor: &dyn AspectExtractor,
    embedder: &dyn Embedder,
    options: RunOptions,
    now: DateTime<Utc>,
) -> Result<RunReport> {
    let cached = dataset::all_cached_issues(db).await?;
    let (aspect_rows, embedding_rows) = dataset::grouped_rows(db).await?;
    let no_embeddings: Vec<EmbeddingRow> = Vec::new();

    // What the run has to do, decided once so the dry run counts exactly the
    // requests the real run would make.
    let mut to_extract: Vec<&CachedIssue> = Vec::new();
    let mut missing_vectors = 0usize;
    for issue in &cached {
        let hash = issue.content.content_hash();
        let stale = match aspect_rows.get(&issue.content.issue_id) {
            None => true,
            Some(rows) => rows
                .iter()
                .any(|row| row.content_hash != hash || row.model != extractor.model()),
        };
        if stale {
            to_extract.push(issue);
            continue;
        }
        missing_vectors += missing_embedding_count(
            &hash,
            embedding_rows
                .get(&issue.content.issue_id)
                .unwrap_or(&no_embeddings),
            embedder.model(),
        );
    }
    if let Some(limit) = options.limit {
        to_extract.truncate(limit);
    }

    if options.dry_run {
        let inputs = missing_vectors + to_extract.len() * TEXT_ASPECTS.len();
        return Ok(RunReport {
            dry_run: true,
            issues: cached.len(),
            extracted: 0,
            extraction_failures: Vec::new(),
            embedded: 0,
            training_examples: 0,
            method: None,
            model_version: None,
            metrics: EvalReport::empty(),
            predicted: 0,
            llm_calls: to_extract.len(),
            embedding_calls: inputs.div_ceil(MAX_EMBED_BATCH),
        });
    }

    // 1. Extract the aspects of the issues whose content or model changed.
    let mut failures = Vec::new();
    let mut extracted = 0;
    let results = stream::iter(
        to_extract
            .iter()
            .map(|issue| async move { (issue, extractor.extract(&issue.content).await) }),
    )
    .buffered(CONCURRENCY)
    .collect::<Vec<_>>()
    .await;

    for (issue, result) in results {
        match result {
            Ok(aspects) => {
                let hash = issue.content.content_hash();
                repo::estimates::upsert_aspects(
                    db,
                    &aspects.rows(&issue.content.issue_id, &hash, extractor.model(), now),
                )
                .await?;
                extracted += 1;
            }
            Err(error) => {
                tracing::warn!(
                    identifier = issue.content.identifier.as_str(),
                    error = %error,
                    "aspect extraction failed, skipping the issue"
                );
                failures.push(ExtractionFailure {
                    identifier: issue.content.identifier.clone(),
                    message: error.to_string(),
                });
            }
        }
    }

    // 2. Embed the text aspects that have no current vector.
    let jobs = embedding_jobs(db, embedder.model()).await?;
    let mut queue: Vec<(usize, usize)> = Vec::new();
    for (job, job_work) in jobs.iter().enumerate() {
        for aspect in 0..job_work.aspects.len() {
            queue.push((job, aspect));
        }
    }
    let batches: Vec<Vec<(usize, usize)>> = queue
        .chunks(MAX_EMBED_BATCH)
        .map(|chunk| chunk.to_vec())
        .collect();
    let mut embedded = 0;
    let mut embedding_calls = 0;
    let results = stream::iter(batches.into_iter().map(|batch| {
        let inputs: Vec<String> = batch
            .iter()
            .map(|(job, aspect)| jobs[*job].aspects[*aspect].1.clone())
            .collect();
        async move {
            let count = inputs.len();
            (batch, count, embedder.embed(&inputs).await)
        }
    }))
    .buffered(CONCURRENCY)
    .collect::<Vec<_>>()
    .await;

    for (batch, count, vectors) in results {
        let vectors = vectors?;
        embedding_calls += 1;
        if vectors.len() != count {
            return Err(Error::EmbeddingCount {
                expected: count,
                got: vectors.len(),
            });
        }
        let rows: Vec<EmbeddingRow> = batch
            .iter()
            .zip(&vectors)
            .map(|((job, aspect), vector)| {
                let job = &jobs[*job];
                EmbeddingRow::from_vector(
                    &job.issue_id,
                    job.aspects[*aspect].0,
                    embedder.model(),
                    vector,
                    &job.content_hash,
                )
            })
            .collect();
        embedded += repo::estimates::upsert_embeddings(db, &rows).await?;
    }

    // 3. Train: cross-validate the eligible methods, fit the best one.
    let examples = crate::eval::training_set(db, embedder.model()).await?;
    let metrics = cross_validate(&examples, FOLDS)?;
    let fitted = FittedModel::fit(&examples, metrics.selected)?;
    let version = model::save(db, &fitted, &metrics, now).await?;

    // 4. Estimate every issue with current aspects and embeddings.
    let complete: Vec<IssueFeatures> = dataset::complete_issues(db, embedder.model()).await?;
    let rows: Vec<EstimateRow> = complete
        .iter()
        .map(|issue| {
            let prediction = match (fitted.method(), issue.issue.content.linear_estimate) {
                // Spec 06 §5: with Linear points and the prior, the points
                // mapping replaces the size hint.
                (Method::Prior, Some(points)) => prior_prediction(points_hours(points)),
                _ => fitted.predict(issue)?,
            };
            Ok(EstimateRow {
                issue_id: issue.issue_id().to_owned(),
                hours: prediction.mean_hours(),
                p10: prediction.p10_hours(),
                p90: prediction.p90_hours(),
                model_version: version.clone(),
                method: fitted.method().name().to_owned(),
                created_at: now,
            })
        })
        .collect::<Result<_>>()?;
    let predicted = repo::estimates::upsert_estimates(db, &rows).await?;

    Ok(RunReport {
        dry_run: false,
        issues: cached.len(),
        extracted,
        extraction_failures: failures,
        embedded,
        training_examples: examples.len(),
        method: Some(fitted.method()),
        model_version: Some(version),
        metrics,
        predicted,
        llm_calls: to_extract.len(),
        embedding_calls,
    })
}

/// One embeddings request worth of work: the text aspects of one issue that
/// have no current vector.
struct EmbeddingJob {
    /// Linear UUID.
    issue_id: String,
    /// The content hash the texts belong to.
    content_hash: String,
    /// `(aspect, text)` pairs to embed.
    aspects: Vec<(&'static str, String)>,
}

/// Every issue whose aspects are complete and current, with the text aspects
/// that still need an embedding.
async fn embedding_jobs(
    db: &DatabaseConnection,
    embedding_model: &str,
) -> Result<Vec<EmbeddingJob>> {
    let issues = dataset::all_cached_issues(db).await?;
    let (aspect_rows, embedding_rows) = dataset::grouped_rows(db).await?;
    let no_embeddings: Vec<EmbeddingRow> = Vec::new();

    let mut jobs = Vec::new();
    for issue in &issues {
        let Some(rows) = aspect_rows.get(&issue.content.issue_id) else {
            continue;
        };
        let hash = issue.content.content_hash();
        if rows.iter().any(|row| row.content_hash != hash) {
            continue;
        }
        let aspects = Aspects::from_rows(&issue.content.identifier, rows)?;
        let missing = missing_embeddings(
            issue,
            &aspects,
            embedding_rows
                .get(&issue.content.issue_id)
                .unwrap_or(&no_embeddings),
            embedding_model,
        );
        if missing.is_empty() {
            continue;
        }
        jobs.push(EmbeddingJob {
            issue_id: issue.content.issue_id.clone(),
            content_hash: hash,
            aspects: missing
                .into_iter()
                .map(|(aspect, text, _hash)| (aspect, text))
                .collect(),
        });
    }
    Ok(jobs)
}
