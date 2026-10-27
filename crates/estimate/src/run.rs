//! The estimation run — extract → embed → train → predict — with the caches
//! and the budget of `docs/spec/06-estimation.md` §0.
//!
//! The job driver is the app's `JobRunner` (spec 12 §5); this module only
//! knows the pipeline and the [`RunReport`] it produces.

use std::collections::HashMap;

use autosched_db::repo;
use autosched_db::row::{EmbeddingRow, EstimateAspectRow, EstimateRow};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use futures::stream;
use sea_orm::DatabaseConnection;

use crate::aspects::{ASPECT_KEYS, Aspects, IssueContent, TEXT_ASPECTS};
use crate::dataset::{self, CachedIssue, IssueFeatures, MissingEmbedding};
use crate::embedder::{Embedder, MAX_EMBED_BATCH, text_hash};
use crate::error::{Error, Result};
use crate::eval::{EvalReport, FOLDS, cross_validate};
use crate::extractor::AspectExtractor;
use crate::model::{self, FittedModel};
use crate::regressor::{Method, points_hours, prior_prediction};

/// Requests kept in flight (spec 06 §2).
pub const CONCURRENCY: usize = 4;

/// Paid calls one run may make when the caller does not set a cap: the
/// `[openrouter] max_calls_per_run` default of spec 00.
pub const DEFAULT_MAX_CALLS: usize = 500;

/// Tokens one aspect text is estimated at when it does not exist yet, for the
/// dry run (Settings › Estimation) of issues that still need extraction: the
/// answers of spec 06 §1 are a line or two long.
const ESTIMATED_ASPECT_TOKENS: usize = 32;

/// Options of [`run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    /// Cap on the number of issues (re-)extracted in this run.
    pub limit: Option<usize>,
    /// Count the requests that would be made, and write nothing.
    pub dry_run: bool,
    /// Hard cap on the paid calls (chat + embeddings) one run may make
    /// (`[openrouter] max_calls_per_run`, spec 06 §0).
    pub max_calls: usize,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            limit: None,
            dry_run: false,
            max_calls: DEFAULT_MAX_CALLS,
        }
    }
}

impl RunOptions {
    /// Options for a full run under the default budget.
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

    /// Cap the paid calls of the run.
    pub fn with_max_calls(mut self, max_calls: usize) -> Self {
        self.max_calls = max_calls;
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
///
/// Everything is "would do" in a dry run: no request is made and nothing is
/// written. The chat figures are exact there; the embedding figures count the
/// texts a run would send — the texts currently stored for the issues that
/// still need extraction, and [`ESTIMATED_ASPECT_TOKENS`] per text for the
/// ones that have none (spec 06 §0).
#[derive(Debug, Clone, PartialEq)]
pub struct RunReport {
    /// Whether nothing was written.
    pub dry_run: bool,
    /// Cached issues considered.
    pub issues: usize,
    /// Chat calls made (or that would be made): one per issue to extract.
    pub chat_calls: usize,
    /// Issues whose aspects were already cached.
    pub chat_calls_cached: usize,
    /// Input tokens of those prompts, estimated as chars/4 (spec 06 §0).
    pub chat_input_tokens: usize,
    /// Issues skipped because their extraction did not produce the payload of
    /// spec 06 §1.
    pub extraction_failures: Vec<ExtractionFailure>,
    /// Embeddings requests made (or that would be made).
    pub embedding_calls: usize,
    /// Texts those requests carry (or would carry), deduplicated by text hash.
    pub embedding_inputs: usize,
    /// Input tokens of those texts, estimated as chars/4.
    pub embedding_input_tokens: usize,
    /// Aspect vectors the cache already held for their issue: nothing to
    /// write, nothing to request.
    pub embeddings_cached: usize,
    /// Vectors written from the vector of an identical text instead of a
    /// request (spec 06 §0).
    pub embeddings_reused: usize,
    /// Vectors written.
    pub embedded: usize,
    /// Labelled training examples used.
    pub training_examples: usize,
    /// Whether the model was (or would be) retrained; `false` when the active
    /// artefact already carries this `model_version` (spec 06 §0).
    pub trained: bool,
    /// The method of the model in use (`None` before the first training).
    pub method: Option<Method>,
    /// The `model_version` of the run: the training-set hash of spec 06 §0.
    pub model_version: String,
    /// The cross-validation behind the model in use (empty before the first
    /// training).
    pub metrics: EvalReport,
    /// Estimates written.
    pub predicted: usize,
    /// Estimates left alone because `(content_hash, model_version)` was
    /// unchanged (spec 06 §0).
    pub predictions_cached: usize,
    /// Whether the plan needs more paid calls than `RunOptions::max_calls`
    /// allows. Only a dry run reports it: a real run refuses to start
    /// ([`Error::Budget`]).
    pub budget_exceeded: bool,
}

/// Extract the missing aspects, embed what has none, train the best model and
/// estimate every issue the pipeline knows enough about (spec 06 §6).
///
/// Nothing paid is done twice (spec 06 §0): the aspects are keyed by
/// content + chat model + prompt version, the vectors by aspect text + model,
/// the model by the training set, and the predictions by
/// (content hash, model version). A plan that needs more paid calls than
/// `options.max_calls` stops the run before the first call.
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

    // 1. Plan what has to be paid for; stop before the first call when the
    // budget of spec 06 §0 cannot cover it.
    let plan = plan(
        db,
        &cached,
        &aspect_rows,
        &embedding_rows,
        extractor.model(),
        embedder.model(),
        options.limit,
    )
    .await?;
    let budget_exceeded = plan.planned_calls() > options.max_calls;
    if budget_exceeded && !options.dry_run {
        return Err(Error::Budget {
            planned: plan.planned_calls(),
            max: options.max_calls,
        });
    }

    if options.dry_run {
        let state = model_state(db, embedder.model(), extractor.model()).await?;
        return Ok(RunReport {
            dry_run: true,
            issues: cached.len(),
            chat_calls: plan.extract.len(),
            chat_calls_cached: plan.cached_extractions,
            chat_input_tokens: plan.chat_tokens,
            extraction_failures: Vec::new(),
            embedding_calls: plan.embedding_calls(),
            embedding_inputs: plan.embedding_inputs(),
            embedding_input_tokens: plan.embedding_tokens(),
            embeddings_cached: plan.embeddings_current,
            embeddings_reused: plan.embeddings_reused,
            embedded: 0,
            training_examples: state.examples,
            trained: state.trained,
            method: state.method,
            model_version: state.version,
            metrics: state.metrics,
            predicted: state.predictions_to_write,
            predictions_cached: state.predictions_cached,
            budget_exceeded,
        });
    }

    // 2. Extract the aspects the cache does not hold.
    let chat_input_tokens: usize = plan
        .extract
        .iter()
        .map(|index| prompt_tokens(&cached[*index]))
        .sum();
    let mut failures = Vec::new();
    let results = stream::iter(plan.extract.iter().map(|index| {
        let issue = &cached[*index];
        async move { (index, extractor.extract(&issue.content).await) }
    }))
    .buffered(CONCURRENCY)
    .collect::<Vec<_>>()
    .await;

    for (index, result) in results {
        let issue = &cached[*index];
        match result {
            Ok(aspects) => {
                let key = issue.content.extraction_key(extractor.model());
                repo::estimates::upsert_aspects(
                    db,
                    &aspects.rows(&issue.content.issue_id, &key, extractor.model(), now),
                )
                .await?;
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

    // 3. Embed the aspect texts the cache does not hold: the vectors of
    // identical texts are copied, the rest is requested once per text.
    let work = embedding_work(db, embedder.model()).await?;
    let mut by_hash: HashMap<String, Vec<f32>> = HashMap::new();
    let mut embedding_calls = 0;
    let batches: Vec<Vec<usize>> = (0..work.requests.len())
        .collect::<Vec<usize>>()
        .chunks(MAX_EMBED_BATCH)
        .map(|chunk| chunk.to_vec())
        .collect();
    let results = stream::iter(batches.into_iter().map(|batch| {
        let inputs: Vec<String> = batch
            .iter()
            .map(|index| work.requests[*index].1.clone())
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
        for (index, vector) in batch.iter().zip(vectors) {
            by_hash.insert(work.requests[*index].0.clone(), vector);
        }
    }

    let mut embedded = 0;
    if !work.misses.is_empty() {
        let rows: Vec<EmbeddingRow> = work
            .misses
            .iter()
            .map(|miss| {
                let vector = match &miss.donor {
                    Some(vector) => vector.clone(),
                    None => by_hash.get(&miss.text_hash).cloned().ok_or_else(|| {
                        Error::Model(format!(
                            "no vector was produced for the text of {:?}",
                            miss.aspect
                        ))
                    })?,
                };
                let issue = &cached[miss.issue];
                Ok(EmbeddingRow::from_vector(
                    &issue.content.issue_id,
                    miss.aspect,
                    embedder.model(),
                    &vector,
                    issue.content.extraction_key(extractor.model()),
                    &miss.text_hash,
                ))
            })
            .collect::<Result<_>>()?;
        embedded += repo::estimates::upsert_embeddings(db, &rows).await?;
    }

    // 4. Train — unless the active artefact already is this model.
    let examples = crate::eval::training_set(db, embedder.model()).await?;
    let version = model::model_version(&examples, embedder.model());
    let stored: HashMap<String, EstimateRow> = repo::estimates::estimates(db)
        .await?
        .into_iter()
        .map(|row| (row.issue_id.clone(), row))
        .collect();

    let (fitted, metrics, trained) = match model::active(db).await? {
        Some(active) if active.version == version => (active.model, active.metrics, false),
        _ => {
            let metrics = cross_validate(&examples, FOLDS)?;
            let fitted = FittedModel::fit(&examples, metrics.selected)?;
            model::save(db, &fitted, &metrics, &version, now).await?;
            (fitted, metrics, true)
        }
    };

    // 5. Estimate, reusing the predictions of an unchanged
    // (content_hash, model_version).
    let complete: Vec<IssueFeatures> = dataset::complete_issues(db, embedder.model()).await?;
    let mut predictions_cached = 0;
    let mut rows = Vec::with_capacity(complete.len());
    for issue in &complete {
        let key = issue.issue.content.extraction_key(extractor.model());
        if stored
            .get(issue.issue_id())
            .is_some_and(|row| row.model_version == version && row.content_hash == key)
        {
            predictions_cached += 1;
            continue;
        }
        let prediction = match (fitted.method(), issue.issue.content.linear_estimate) {
            // Spec 06 §5: with Linear points and the prior, the points
            // mapping replaces the size hint.
            (Method::Prior, Some(points)) => prior_prediction(points_hours(points)),
            _ => fitted.predict(issue)?,
        };
        rows.push(EstimateRow {
            issue_id: issue.issue_id().to_owned(),
            hours: prediction.mean_hours(),
            p10: prediction.p10_hours(),
            p90: prediction.p90_hours(),
            model_version: version.clone(),
            method: fitted.method().name().to_owned(),
            content_hash: key,
            created_at: now,
        });
    }
    let predicted = repo::estimates::upsert_estimates(db, &rows).await?;

    Ok(RunReport {
        dry_run: false,
        issues: cached.len(),
        chat_calls: plan.extract.len(),
        chat_calls_cached: plan.cached_extractions,
        chat_input_tokens,
        extraction_failures: failures,
        embedding_calls,
        embedding_inputs: work.requests.len(),
        embedding_input_tokens: work.tokens,
        embeddings_cached: work.current,
        embeddings_reused: work
            .misses
            .iter()
            .filter(|miss| miss.donor.is_some())
            .count(),
        embedded,
        training_examples: examples.len(),
        trained,
        method: Some(fitted.method()),
        model_version: version,
        metrics,
        predicted,
        predictions_cached,
        budget_exceeded: false,
    })
}

/// What the cache says about the model right now: what a run would do next.
struct ModelState {
    examples: usize,
    version: String,
    trained: bool,
    method: Option<Method>,
    metrics: EvalReport,
    predictions_to_write: usize,
    predictions_cached: usize,
}

/// The model and prediction part of a dry run.
async fn model_state(
    db: &DatabaseConnection,
    embedding_model: &str,
    chat_model: &str,
) -> Result<ModelState> {
    let examples = crate::eval::training_set(db, embedding_model).await?;
    let version = model::model_version(&examples, embedding_model);
    let active = model::active(db).await?;
    let current_model = active
        .as_ref()
        .filter(|active| active.version == version)
        .map(|active| (active.model.method(), active.metrics.clone()));
    let (trained, method, metrics) = match current_model {
        Some((method, metrics)) => (false, Some(method), metrics),
        None => (true, None, EvalReport::empty()),
    };

    let complete = dataset::complete_issues(db, embedding_model).await?;
    let stored: HashMap<String, EstimateRow> = repo::estimates::estimates(db)
        .await?
        .into_iter()
        .map(|row| (row.issue_id.clone(), row))
        .collect();
    let mut predictions_cached = 0;
    let mut predictions_to_write = 0;
    for issue in &complete {
        let key = issue.issue.content.extraction_key(chat_model);
        if stored
            .get(issue.issue_id())
            .is_some_and(|row| row.model_version == version && row.content_hash == key)
        {
            predictions_cached += 1;
        } else {
            predictions_to_write += 1;
        }
    }

    Ok(ModelState {
        examples: examples.len(),
        version,
        trained,
        method,
        metrics,
        predictions_to_write,
        predictions_cached,
    })
}

/// The plan of one run (spec 06 §0): what would be paid for, and what the
/// cache already holds.
struct Plan {
    /// Indices of the issues whose aspects must be (re-)extracted.
    extract: Vec<usize>,
    /// Issues whose aspects are already in the cache.
    cached_extractions: usize,
    /// Input tokens of the extraction prompts, estimated as chars/4.
    chat_tokens: usize,
    /// Aspect vectors the cache already holds for their issue.
    embeddings_current: usize,
    /// Vectors a run would copy from an identical text instead of requesting
    /// them.
    embeddings_reused: usize,
    /// Texts that would be requested, deduplicated by text hash.
    requests: EmbeddingRequests,
}

impl Plan {
    /// Embeddings requests the run would make.
    fn embedding_calls(&self) -> usize {
        self.requests.requests.len().div_ceil(MAX_EMBED_BATCH)
            + self.requests.unknown_inputs.div_ceil(MAX_EMBED_BATCH)
    }

    /// Texts those requests would carry.
    fn embedding_inputs(&self) -> usize {
        self.requests.requests.len() + self.requests.unknown_inputs
    }

    /// Input tokens of those texts, estimated as chars/4.
    fn embedding_tokens(&self) -> usize {
        self.requests.tokens + self.requests.unknown_inputs * ESTIMATED_ASPECT_TOKENS
    }

    /// Paid calls the run would make (an upper bound while aspects still need
    /// extracting: their texts are not known yet).
    fn planned_calls(&self) -> usize {
        self.extract.len() + self.embedding_calls()
    }
}

/// Work out what a run would have to pay for.
async fn plan(
    db: &DatabaseConnection,
    cached: &[CachedIssue],
    aspect_rows: &HashMap<String, Vec<EstimateAspectRow>>,
    embedding_rows: &HashMap<String, Vec<EmbeddingRow>>,
    chat_model: &str,
    embedding_model: &str,
    limit: Option<usize>,
) -> Result<Plan> {
    let mut extract = Vec::new();
    let mut cached_extractions = 0;
    for (index, issue) in cached.iter().enumerate() {
        let key = issue.content.extraction_key(chat_model);
        let current = aspect_rows
            .get(&issue.content.issue_id)
            .is_some_and(|rows| aspect_rows_are_current(rows, &key));
        if current {
            cached_extractions += 1;
        } else {
            extract.push(index);
        }
    }
    if let Some(limit) = limit {
        extract.truncate(limit);
    }

    let chat_tokens = extract
        .iter()
        .map(|index| prompt_tokens(&cached[*index]))
        .sum();

    // The texts a run would embed: the ones it is missing for the issues
    // whose aspects are cached, plus — for the issues it still has to extract
    // — the texts currently stored for them (they rarely change), and a token
    // estimate for the ones that have none.
    let mut embeddings_current = 0;
    let mut texts: Vec<(String, String)> = Vec::new();
    let mut unknown_inputs = 0;
    for (index, issue) in cached.iter().enumerate() {
        let stored_rows = embedding_rows
            .get(&issue.content.issue_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let Some(rows) = aspect_rows.get(&issue.content.issue_id) else {
            unknown_inputs += extract.contains(&index) as usize * TEXT_ASPECTS.len();
            continue;
        };
        let Ok(aspects) = Aspects::from_rows(&issue.content.identifier, rows) else {
            unknown_inputs += extract.contains(&index) as usize * TEXT_ASPECTS.len();
            continue;
        };
        if extract.contains(&index) {
            // Every text will be produced again: they are candidates.
            texts.extend(
                TEXT_ASPECTS
                    .iter()
                    .zip(aspects.texts())
                    .map(|(_, text)| (text_hash(&text), text)),
            );
            continue;
        }
        let missing = dataset::missing_embeddings(&aspects, stored_rows, embedding_model);
        embeddings_current += TEXT_ASPECTS.len() - missing.len();
        texts.extend(missing.into_iter().map(|miss| (miss.text_hash, miss.text)));
    }

    let requests = plan_requests(db, embedding_model, &texts, unknown_inputs).await?;
    let embeddings_reused = texts
        .iter()
        .filter(|(hash, _)| matches!(requests.donors.get(hash), Some(Some(_))))
        .count();
    Ok(Plan {
        extract,
        cached_extractions,
        chat_tokens,
        embeddings_current,
        embeddings_reused,
        requests,
    })
}

/// The embedding work of a run, exactly as it will be done: which texts need a
/// row written, which of those a cached vector can serve, and which have to be
/// requested.
async fn embedding_work(db: &DatabaseConnection, embedding_model: &str) -> Result<EmbeddingWork> {
    let cached = dataset::all_cached_issues(db).await?;
    let (aspect_rows, embedding_rows) = dataset::grouped_rows(db).await?;

    let mut current = 0;
    let mut wanted: Vec<(usize, MissingEmbedding)> = Vec::new();
    for (index, issue) in cached.iter().enumerate() {
        let Some(rows) = aspect_rows.get(&issue.content.issue_id) else {
            continue;
        };
        let aspects = Aspects::from_rows(&issue.content.identifier, rows)?;
        let stored = embedding_rows
            .get(&issue.content.issue_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let missing = dataset::missing_embeddings(&aspects, stored, embedding_model);
        current += TEXT_ASPECTS.len() - missing.len();
        wanted.extend(missing.into_iter().map(|miss| (index, miss)));
    }

    let texts: Vec<(String, String)> = wanted
        .iter()
        .map(|(_, miss)| (miss.text_hash.clone(), miss.text.clone()))
        .collect();
    let requests = plan_requests(db, embedding_model, &texts, 0).await?;

    Ok(EmbeddingWork {
        current,
        misses: wanted
            .into_iter()
            .map(|(issue, miss)| {
                let donor = requests
                    .donors
                    .get(&miss.text_hash)
                    .cloned()
                    .unwrap_or(None);
                EmbeddingMiss {
                    issue,
                    aspect: miss.aspect,
                    text_hash: miss.text_hash,
                    donor,
                }
            })
            .collect(),
        requests: requests.requests,
        tokens: requests.tokens,
    })
}

/// One aspect text that needs a vector written.
struct EmbeddingMiss {
    /// Index of the issue in the cached list.
    issue: usize,
    /// One of [`TEXT_ASPECTS`].
    aspect: &'static str,
    /// `sha256(text)`.
    text_hash: String,
    /// The vector of an identical text, already embedded: a cache hit that
    /// needs no request.
    donor: Option<Vec<f32>>,
}

/// The embedding work of a run.
struct EmbeddingWork {
    /// Vectors already current for their issue.
    current: usize,
    /// Rows to write.
    misses: Vec<EmbeddingMiss>,
    /// Texts to request, deduplicated by text hash and sorted.
    requests: Vec<(String, String)>,
    /// Input tokens of those texts, estimated as chars/4.
    tokens: usize,
}

/// Which of `texts` the cache already holds, and which would have to be
/// requested (spec 06 §0: one request per *text*, never per issue).
struct EmbeddingRequests {
    requests: Vec<(String, String)>,
    tokens: usize,
    unknown_inputs: usize,
    /// Vector of an identical text for every hash the cache holds.
    donors: HashMap<String, Option<Vec<f32>>>,
}

/// Resolve `texts` against the embedding cache.
async fn plan_requests(
    db: &DatabaseConnection,
    embedding_model: &str,
    texts: &[(String, String)],
    unknown_inputs: usize,
) -> Result<EmbeddingRequests> {
    let mut requests: Vec<(String, String)> = Vec::new();
    let mut donors: HashMap<String, Option<Vec<f32>>> = HashMap::new();
    for (hash, text) in texts {
        if donors.contains_key(hash) || requests.iter().any(|(seen, _)| seen == hash) {
            continue;
        }
        match repo::estimates::embedding_by_text(db, hash, embedding_model).await? {
            Some(row) => {
                donors.insert(hash.clone(), Some(row.decode()?));
            }
            None => {
                donors.insert(hash.clone(), None);
                requests.push((hash.clone(), text.clone()));
            }
        }
    }
    requests.sort();
    let tokens = requests.iter().map(|(_, text)| estimate_tokens(text)).sum();
    Ok(EmbeddingRequests {
        requests,
        tokens,
        unknown_inputs,
        donors,
    })
}

/// `true` when the seven rows of one issue were written in one pass for the
/// extraction key `key` (spec 06 §0).
fn aspect_rows_are_current(rows: &[EstimateAspectRow], key: &str) -> bool {
    rows.len() == ASPECT_KEYS.len() && rows.iter().all(|row| row.content_hash == key)
}

/// Input tokens of one extraction prompt (system prompt included), estimated
/// as chars/4 (spec 06 §0).
fn prompt_tokens(issue: &CachedIssue) -> usize {
    estimate_tokens(&issue.content.prompt()) + estimate_tokens(IssueContent::system_prompt())
}

/// Estimate tokens from characters, as spec 06 §0 asks (chars/4).
fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}
