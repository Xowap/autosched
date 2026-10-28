//! `autosched-estimate` — the estimation pipeline
//! (`docs/spec/06-estimation.md`).
//!
//! Predicts the total effort of an issue in hours from its *content* and the
//! history of the tickets whose real worked time is known:
//!
//! ```text
//! issue content --LLM--> aspects --embeddings--> vectors
//! vectors + numeric --> features (PCA per aspect) --\
//!                                                     > model (prior | knn | gbm) --> hours
//! work intervals (Split hours) --> ln(hours) labels --/
//! ```
//!
//! # Layers
//!
//! - [`run`] is the whole pipeline: extract the missing aspects, embed them,
//!   cross-validate the eligible methods, store the best model as an artefact
//!   and estimate every issue the pipeline knows enough about.
//! - [`eval`] cross-validates the methods over what is already stored, and
//!   [`show`] explains one issue: its aspects, its estimate and its nearest
//!   neighbours.
//! - The outside world is behind ports (*Adapter* pattern): [`AspectExtractor`]
//!   ([`OpenRouterExtractor`] in production, [`FakeExtractor`] offline) and
//!   [`Embedder`] ([`OpenRouterEmbedder`], [`FakeEmbedder`]). Both OpenRouter
//!   clients take their base URL and API key as constructor arguments: this
//!   crate never reads the environment, and tests point them at `wiremock`.
//! - The feature block is `features::Pca` (fitted with a `nalgebra` SVD, no
//!   BLAS) plus the numeric features of spec 06 §4.
//! - The models of spec 06 §5 are three *Strategies* behind a `Regressor`
//!   trait: `Prior`, `Knn` and `Gbm`. The GBM is pure Rust via the `gbdt`
//!   crate — `perpetual`, the spec's first choice, needs a nightly compiler
//!   (`#![feature(array_ptr_get)]`), which the workspace does not use.
//!
//! Repositories (*Repository* pattern) do all the SQL, through `autosched-db`:
//! `estimate_aspect`, `embedding`, `estimate` and `model_artifact`.
//!
//! # Caches and budget (spec 06 §0)
//!
//! Every step is keyed, so a re-run pays only for what changed:
//!
//! | Step | Key |
//! | --- | --- |
//! | Extraction | [`IssueContent::extraction_key`]: content + chat model + [`PROMPT_VERSION`] |
//! | Embedding | [`text_hash`] (the aspect text) + embedding model — identical texts are embedded once, across issues and after edits that left the text alone |
//! | Model | [`model_version`]: the training set (identifiers + labels on a coarse grid), the chat model and prompt version, the embedding model and [`FEATURE_VERSION`] — an unchanged model is not retrained, and editing one ticket is not a retrain |
//! | Prediction | `(content_hash, model_version)`, stored on the `estimate` row |
//!
//! [`RunOptions::max_calls`] (`[openrouter] max_calls_per_run`, default
//! [`DEFAULT_MAX_CALLS`]) is a hard cap: a plan that needs more stops the run
//! before the first call. [`plan_calls`] reports, without paying for anything,
//! the calls a run would make right now — what Settings › Estimation shows
//! before **Train on history** (spec 06 §0, §7) — and every [`RunReport`] says
//! what the run called and what came from the cache.
//!
//! The cross-validation, the fit and the prediction loop are CPU-bound
//! (minutes on a real history) and run on the blocking pool with data they
//! own: an async worker kept busy in sync code stops the tasks queued behind
//! it — including the task sqlx spawns to return a released connection to the
//! pool — so a page load would wait for the whole run (spec 06 §6, spec 08
//! §Async).

mod aspects;
mod dataset;
mod embedder;
mod error;
mod eval;
mod extractor;
mod features;
mod model;
mod openrouter;
mod regressor;
mod run;
mod show;

pub use aspects::{
    ASPECT_KEYS, Aspects, CHILDREN_LIMIT, DESCRIPTION_LIMIT, IssueContent, PROMPT_VERSION,
    SizeHint, TEXT_ASPECTS, Uncertainty,
};
pub use embedder::{
    EmbedFuture, Embedder, FAKE_EMBEDDER_DIM, FakeEmbedder, MAX_EMBED_BATCH, OpenRouterEmbedder,
    text_hash,
};
pub use error::{Error, Result};
pub use eval::{EvalReport, FOLDS, MethodMetrics, eval};
pub use extractor::{
    AspectExtractor, ExtractFuture, FAKE_EXTRACTOR_MODEL, FakeExtractor, OpenRouterExtractor,
};
pub use model::{ActiveModel, FEATURE_VERSION, active, model_version};
pub use openrouter::{ChatMessage, OpenRouterClient};
pub use regressor::Method;
pub use run::{
    CallPlan, DEFAULT_MAX_CALLS, ExtractionFailure, RunOptions, RunReport, plan_calls, run,
};
pub use show::{Neighbour, ShowReport, show};
