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

    /// One ticket has two tasks in the same Everhour account: the cache cannot
    /// say which one its time belongs to (`docs/spec/13-multi-account.md`).
    #[error(
        "the ticket {identifier} has two Everhour tasks in {account} ({first} and {second}): \
         which one its time belongs to cannot be decided"
    )]
    AmbiguousTask {
        /// The ticket identifier, e.g. `KFF-129`.
        identifier: String,
        /// The name of the Everhour account the two tasks are in.
        account: String,
        /// The task the cache found first.
        first: String,
        /// The other task of the same account.
        second: String,
    },
}
