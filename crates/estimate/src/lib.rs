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
    ASPECT_KEYS, Aspects, CHILDREN_LIMIT, DESCRIPTION_LIMIT, IssueContent, SizeHint, TEXT_ASPECTS,
    Uncertainty,
};
pub use embedder::{EmbedFuture, Embedder, FakeEmbedder, MAX_EMBED_BATCH, OpenRouterEmbedder};
pub use error::{Error, Result};
pub use eval::{EvalReport, FOLDS, MethodMetrics, eval};
pub use extractor::{
    AspectExtractor, ExtractFuture, FAKE_EXTRACTOR_MODEL, FakeExtractor, OpenRouterExtractor,
};
pub use model::{ActiveModel, active};
pub use openrouter::{ChatMessage, OpenRouterClient};
pub use regressor::Method;
pub use run::{ExtractionFailure, RunOptions, RunReport, run};
pub use show::{NEIGHBOURS, Neighbour, ShowReport, show};
