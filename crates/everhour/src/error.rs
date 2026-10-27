//! The errors of the Everhour adapter.

/// Result alias of the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong talking to Everhour.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The `base_url` is empty.
    #[error("the Everhour base URL is empty")]
    InvalidBaseUrl,

    /// The API key cannot be sent as a header (a newline in it, say).
    #[error("the Everhour API key cannot be used as a header: {0}")]
    InvalidApiKey(String),

    /// The request never completed (DNS, TLS, connection reset).
    #[error("Everhour request failed: {0}")]
    Http(#[from] reqwest::Error),

    /// Everhour answered with an error status.
    #[error("Everhour answered {status}: {message}")]
    Status {
        /// The HTTP status.
        status: u16,
        /// The `message` field of the body, or the body itself.
        message: String,
    },

    /// The answer was not the JSON the endpoint documents.
    #[error("Everhour answered something unexpected: {0}")]
    Json(#[from] serde_json::Error),

    /// The cache or the settings could not be read.
    #[error(transparent)]
    Db(#[from] autosched_db::Error),

    /// The export was asked to post through an account it has no client for.
    #[error("the Everhour account is not configured: {0}")]
    NotConfigured(String),
}
