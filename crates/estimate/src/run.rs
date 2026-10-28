//! The estimation run — extract → embed → train → predict — with the caches
//! and the budget of `docs/spec/06-estimation.md` §0.
//!
//! The job driver is the app's `JobRunner` (spec 12 §5); this module only
//! knows the pipeline and the [`RunReport`] it produces.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;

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
const CONCURRENCY: usize = 4;

/// Paid calls one run may make when the caller does not set a cap: the
/// `[openrouter] max_calls_per_run` default of spec 00.
pub const DEFAULT_MAX_CALLS: usize = 500;

/// Options of [`run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    /// Hard cap on the paid calls (chat + embeddings) one run may make
    /// (`[openrouter] max_calls_per_run`, spec 06 §0).
    pub max_calls: usize,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            max_calls: DEFAULT_MAX_CALLS,
        }
    }
}

impl RunOptions {
    /// Options for a full run under the default budget.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cap the paid calls of the run.
    pub fn with_max_calls(mut self, max_calls: usize) -> Self {
        self.max_calls = max_calls;
        self
    }
}

/// What a run would pay for (spec 06 §0): the calls it would make, what the
/// cache already covers, and whether that fits `max_calls_per_run`.
///
/// This is what Settings › Estimation shows before **Train on history** runs
/// (spec 06 §7): the number of paid calls a run needs *now*, without making a
/// single one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallPlan {
    /// Issues whose aspects are not cached: one chat call each.
    pub chat_calls: usize,
    /// Issues whose aspects the cache already holds.
    pub chat_calls_cached: usize,
    /// Embedding requests a run would make (≤ 64 inputs each).
    pub embedding_calls: usize,
    /// Aspect vectors the cache already holds.
    pub embeddings_cached: usize,
    /// Paid calls the plan needs: `chat_calls + embedding_calls`.
    pub planned_calls: usize,
    /// The budget the caller asked about (`max_calls_per_run`).
    pub max_calls: usize,
    /// Whether the plan needs more calls than the budget allows; a run then
    /// refuses to start (spec 06 §0: no silent partial skipping).
    pub budget_exceeded: bool,
}

/// The paid calls a run would make right now, reading only the caches
/// (spec 06 §0, §7).
///
/// The caller passes the models its clients use, so the plan is the plan of
/// *those* clients.
pub async fn plan_calls(
    db: &DatabaseConnection,
    chat_model: &str,
    embedding_model: &str,
    max_calls: usize,
) -> Result<CallPlan> {
    let cached = dataset::pipeline_issues(db).await?;
    let (aspect_rows, embedding_rows) = dataset::grouped_rows(db).await?;
    let plan = plan(
        db,
        &cached,
        &aspect_rows,
        &embedding_rows,
        chat_model,
        embedding_model,
    )
    .await?;
    let planned_calls = plan.planned_calls();
    Ok(CallPlan {
        chat_calls: plan.extract.len(),
        chat_calls_cached: plan.cached_extractions,
        embedding_calls: plan.embedding_calls(),
        embeddings_cached: plan.embeddings_current,
        planned_calls,
        max_calls,
        budget_exceeded: planned_calls > max_calls,
    })
}

/// An issue whose extraction failed, so it was skipped (spec 06 §1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionFailure {
    /// e.g. `KFF-129`.
    pub identifier: String,
    /// Why it was skipped.
    pub message: String,
}

/// What one run did.
///
/// The chat figures are what was extracted; the embedding figures count the
/// texts a run sent — the texts stored for the issues that still needed
/// extraction. This is what the Activity summary and the Settings › Estimation
/// panel show (spec 06 §0, §6; spec 12 §2, §3): the calls made against the
/// cache hits, and the model that is now in use.
#[derive(Debug, Clone, PartialEq)]
pub struct RunReport {
    /// Chat calls made: one per issue to extract.
    pub chat_calls: usize,
    /// Issues whose aspects were already cached.
    pub chat_calls_cached: usize,
    /// Input tokens of those prompts, estimated as chars/4 (spec 06 §0).
    pub chat_input_tokens: usize,
    /// Issues skipped because their extraction did not produce the payload of
    /// spec 06 §1.
    pub extraction_failures: Vec<ExtractionFailure>,
    /// Embeddings requests made.
    pub embedding_calls: usize,
    /// Input tokens of those texts, estimated as chars/4.
    pub embedding_input_tokens: usize,
    /// Aspect vectors the cache already held for their issue: nothing to
    /// write, nothing to request.
    pub embeddings_cached: usize,
    /// Vectors written — from their own request or from the vector of an
    /// identical text (spec 06 §0).
    pub embedded: usize,
    /// Labelled training examples used.
    pub training_examples: usize,
    /// Whether the model was retrained; `false` when the active artefact
    /// already carries this `model_version` (spec 06 §0).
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
    let cached = dataset::pipeline_issues(db).await?;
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
    )
    .await?;
    if plan.planned_calls() > options.max_calls {
        return Err(Error::Budget {
            planned: plan.planned_calls(),
            max: options.max_calls,
        });
    }

    // 2. Extract the aspects the cache does not hold.
    let chat_input_tokens: usize = plan
        .extract
        .iter()
        .map(|index| prompt_tokens(&cached[*index]))
        .sum();
    let mut failures = Vec::new();
    // The indices are copied into the closure and the futures are boxed, so the
    // closure takes a value and returns one concrete type: an async block
    // inferred over a borrowed argument does not survive another crate's
    // higher-ranked `Send` check (rustc's "`FnOnce` is not general enough").
    let cached_issues = &cached;
    let results = stream::iter(plan.extract.iter().copied().map(|index| {
        let issue = &cached_issues[index];
        Box::pin(async move { (index, extractor.extract(&issue.content).await) })
            as Pin<Box<dyn Future<Output = (usize, Result<Aspects>)> + Send + '_>>
    }))
    .buffered(CONCURRENCY)
    .collect::<Vec<_>>()
    .await;

    for (index, result) in results {
        let issue = &cached[index];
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
        Box::pin(async move {
            let count = inputs.len();
            (batch, count, embedder.embed(&inputs).await)
        })
            as Pin<Box<dyn Future<Output = (Vec<usize>, usize, Result<Vec<Vec<f32>>>)> + Send + '_>>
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

    // 4. Train — unless the active artefact already is this model. The
    // cross-validation and the fit are pure CPU (minutes on a real history)
    // and must not run on an async worker: a worker stuck in sync code stops
    // the whole task tree it is running, including sqlx's own task that puts a
    // released connection back into the pool (spec 06 §0, §6; spec 08
    // §Async). They run on the blocking pool with owned data.
    //
    // The complete issues are read once: the training examples are the
    // labelled ones among them, and step 5 predicts all of them.
    let complete: Vec<IssueFeatures> = dataset::complete_issues(db, embedder.model()).await?;
    let hours = dataset::worked_hours_split(db).await?;
    let examples = dataset::training_examples(&complete, &hours);
    let training_examples = examples.len();
    let version = model::model_version(&examples, embedder.model(), extractor.model());
    let stored: HashMap<String, EstimateRow> = repo::estimates::estimates(db)
        .await?
        .into_iter()
        .map(|row| (row.issue_id.clone(), row))
        .collect();

    // A model of the same feature space trained less than a day ago stands in
    // for this training set (spec 06 §0.1): its version keys the predictions.
    let (fitted, metrics, trained, version) = match model::active(db).await? {
        Some(active) if model::reusable(&active, &version, now) => {
            (active.model, active.metrics, false, active.version)
        }
        _ => {
            let (fitted, metrics) = blocking("the cross-validation and the fit", move || {
                let metrics = cross_validate(&examples, FOLDS)?;
                let fitted = FittedModel::fit(&examples, metrics.selected)?;
                Ok((fitted, metrics))
            })
            .await?;
            model::save(db, &fitted, &metrics, &version, now).await?;
            (fitted, metrics, true, version)
        }
    };

    // 5. Estimate, reusing the predictions of an unchanged
    // (content_hash, model_version). One prediction is milliseconds; the loop
    // over a real corpus projects every vector through the PCA and is sync CPU
    // like the fit, so it is blocking work too.
    let method = fitted.method();
    let chat_model = extractor.model().to_owned();
    let predicted_version = version.clone();
    let (rows, predictions_cached) = blocking("the predictions", move || {
        let mut predictions_cached = 0;
        let mut rows = Vec::with_capacity(complete.len());
        for issue in &complete {
            let key = issue.issue.content.extraction_key(&chat_model);
            if prediction_is_current(stored.get(issue.issue_id()), &predicted_version, &key) {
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
                model_version: predicted_version.clone(),
                method: fitted.method().name().to_owned(),
                content_hash: key,
                created_at: now,
            });
        }
        Ok((rows, predictions_cached))
    })
    .await?;
    let predicted = repo::estimates::upsert_estimates(db, &rows).await?;

    Ok(RunReport {
        chat_calls: plan.extract.len(),
        chat_calls_cached: plan.cached_extractions,
        chat_input_tokens,
        extraction_failures: failures,
        embedding_calls,
        embedding_input_tokens: work.tokens,
        embeddings_cached: work.current,
        embedded,
        training_examples,
        trained,
        method: Some(method),
        model_version: version,
        metrics,
        predicted,
        predictions_cached,
    })
}

/// Run a CPU-bound step of the pipeline on the blocking pool, with data it
/// owns, so no async worker is taken by it (spec 06 §6, spec 08 §Async).
///
/// A worker busy in sync code cannot run the tasks queued behind it — starting
/// with the one sqlx spawns to put a released connection back into the pool,
/// which is what makes a database read wait for its whole duration.
async fn blocking<T>(
    what: &'static str,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T>
where
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Error::Task {
            stage: what,
            message: error.to_string(),
        })?
}

/// `true` when the stored estimate was computed from the same
/// `(content_hash, model_version)` as the one the run would compute (spec 06
/// §0): the prediction is then left alone. An issue with no estimate yet, or
/// one written before the key columns existed (empty hashes), is recomputed.
fn prediction_is_current(stored: Option<&EstimateRow>, version: &str, key: &str) -> bool {
    stored.is_some_and(|row| row.model_version == version && row.content_hash == key)
}

/// The plan of one run (spec 06 §0): what would be paid for, and what the
/// cache already holds.
struct Plan {
    /// Indices of the issues whose aspects must be (re-)extracted.
    extract: Vec<usize>,
    /// Issues whose aspects are already in the cache.
    cached_extractions: usize,
    /// Aspect vectors the cache already holds for their issue.
    embeddings_current: usize,
    /// Texts that would be requested, deduplicated by text hash.
    requests: EmbeddingRequests,
}

impl Plan {
    /// Embeddings requests the run would make.
    fn embedding_calls(&self) -> usize {
        self.requests.requests.len().div_ceil(MAX_EMBED_BATCH)
            + self.requests.unknown_inputs.div_ceil(MAX_EMBED_BATCH)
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
    let extracting: HashSet<usize> = extract.iter().copied().collect();

    // The texts a run would embed: the ones it is missing for the issues
    // whose aspects are cached, plus — for the issues it still has to extract
    // — the texts currently stored for them (they rarely change), and a token
    // estimate for the ones that have none.
    let mut embeddings_current = 0;
    let mut texts: Vec<(String, String)> = Vec::new();
    let mut unknown_inputs = 0;
    for (index, issue) in cached.iter().enumerate() {
        if extracting.contains(&index) {
            // The stored texts are only candidates: every one of them is
            // about to be produced again, so a set this crate would never have
            // written (an unknown aspect name, a mangled size hint) is simply
            // not reusable.
            match aspect_rows.get(&issue.content.issue_id) {
                Some(rows) => match Aspects::from_rows(&issue.content.identifier, rows) {
                    Ok(aspects) => texts.extend(
                        TEXT_ASPECTS
                            .iter()
                            .zip(aspects.texts())
                            .map(|(_, text)| (text_hash(&text), text)),
                    ),
                    Err(_) => unknown_inputs += TEXT_ASPECTS.len(),
                },
                None => unknown_inputs += TEXT_ASPECTS.len(),
            }
            continue;
        }
        // These aspects are current, so they are not rewritten: a set that
        // cannot be read back is a real inconsistency, reported rather than
        // silently re-requested.
        let Some(rows) = aspect_rows.get(&issue.content.issue_id) else {
            continue;
        };
        let aspects = Aspects::from_rows(&issue.content.identifier, rows)?;
        let stored_rows = embedding_rows
            .get(&issue.content.issue_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let missing = dataset::missing_embeddings(&aspects, stored_rows, embedding_model);
        embeddings_current += TEXT_ASPECTS.len() - missing.len();
        texts.extend(missing.into_iter().map(|miss| (miss.text_hash, miss.text)));
    }

    let requests = plan_requests(db, embedding_model, &texts, unknown_inputs).await?;
    Ok(Plan {
        extract,
        cached_extractions,
        embeddings_current,
        requests,
    })
}

/// The embedding work of a run, exactly as it will be done: which texts need a
/// row written, which of those a cached vector can serve, and which have to be
/// requested.
async fn embedding_work(db: &DatabaseConnection, embedding_model: &str) -> Result<EmbeddingWork> {
    let cached = dataset::pipeline_issues(db).await?;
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
