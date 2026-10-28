//! Errors of the estimation pipeline.
//!
//! Everything that can go wrong is reported: a transport failure, a
//! non-success status of OpenRouter (including `429`/`5xx` once the backoff
//! attempts of `docs/spec/06-estimation.md` §2 are exhausted), a reply that is
//! not the documented JSON, an aspect payload that does not match §1, an
//! unusable model artifact, and anything the database rejects.

/// Result alias for the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong estimating.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Transport-level failure (connect, TLS, body read).
    #[error(transparent)]
    Http(#[from] reqwest::Error),

    /// The configured OpenRouter base URL is empty.
    #[error("openrouter base url is empty")]
    InvalidBaseUrl,

    /// The configured API key cannot be sent as an HTTP header.
    #[error("openrouter api key is not a valid HTTP header value")]
    InvalidApiKey(#[source] reqwest::header::InvalidHeaderValue),

    /// OpenRouter answered with a status other than `2xx`.
    #[error("openrouter {endpoint} http {status}: {body}")]
    Status {
        /// `chat` or `embeddings`.
        endpoint: &'static str,
        /// The HTTP status code.
        status: u16,
        /// A truncated body, for diagnostics.
        body: String,
    },

    /// A chat completion whose body is not the documented envelope.
    #[error("openrouter chat: malformed response ({source}): {body}")]
    ChatDecode {
        /// A truncated body, for diagnostics.
        body: String,
        /// The decoding failure.
        #[source]
        source: serde_json::Error,
    },

    /// A chat completion with no choice, or whose choice carries no content
    /// (a tool call, for instance).
    #[error("openrouter chat: the reply carried no completion")]
    EmptyCompletion,

    /// An embeddings body that is not the documented envelope.
    #[error("openrouter embeddings: malformed response ({source}): {body}")]
    EmbeddingsDecode {
        /// A truncated body, for diagnostics.
        body: String,
        /// The decoding failure.
        #[source]
        source: serde_json::Error,
    },

    /// The embeddings endpoint returned a different number of vectors than
    /// there were inputs.
    #[error("openrouter embeddings: asked for {expected} vectors, got {got}")]
    EmbeddingCount {
        /// Inputs sent.
        expected: usize,
        /// Vectors returned.
        got: usize,
    },

    /// The embeddings endpoint returned an index that does not match the
    /// position of the input it belongs to.
    #[error("openrouter embeddings: response index {got} does not match input {expected}")]
    EmbeddingIndex {
        /// Input position.
        expected: usize,
        /// Index sent with the vector.
        got: usize,
    },

    /// More inputs than one embeddings request may carry (spec 06 §2).
    #[error("{inputs} inputs exceed the {max} inputs of one embeddings request")]
    BatchTooLarge {
        /// Inputs asked for.
        inputs: usize,
        /// The protocol limit.
        max: usize,
    },

    /// An aspect payload that is not the JSON object of spec 06 §1.
    #[error("aspects of {identifier}: {message}")]
    Aspects {
        /// The issue the extraction was about.
        identifier: String,
        /// What is wrong with the payload.
        message: String,
    },

    /// The run would need more paid calls than `max_calls_per_run` allows
    /// (spec 06 §0): nothing is spent, the plan is reported instead.
    #[error(
        "this run would make {planned} paid calls, more than the {max} allowed by \
         [openrouter] max_calls_per_run; raise the cap in the estimation settings"
    )]
    Budget {
        /// Calls the plan needs.
        planned: usize,
        /// The configured cap.
        max: usize,
    },

    /// A feature vector or a training row that cannot be built.
    #[error("{0}")]
    Model(String),

    /// A model artifact that cannot be read back.
    #[error("model artifact {version}: {message}")]
    Artifact {
        /// Artifact version.
        version: String,
        /// What is wrong with it.
        message: String,
    },

    /// A blocking step of the pipeline (the cross-validation, the fit, the
    /// predictions) did not finish — it panicked or was cancelled.
    #[error("the estimation task for {stage} did not finish: {message}")]
    Task {
        /// What the task was doing.
        stage: &'static str,
        /// What the join reported.
        message: String,
    },

    /// Anything the database rejected.
    #[error(transparent)]
    Db(#[from] autosched_db::Error),

    /// JSON (de)serialization of an artifact or a metrics document.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Keep error messages and logs bounded.
pub(crate) fn truncate(body: &str) -> String {
    const MAX: usize = 512;
    if body.len() <= MAX {
        return body.to_owned();
    }
    let mut end = MAX;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &body[..end])
}
