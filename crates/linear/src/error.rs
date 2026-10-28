//! Errors of the Linear client and the sync passes.
//!
//! Everything that goes wrong is reported: an HTTP failure, a non-success
//! status, a GraphQL error (except the per-alias errors of
//! [`crate::fetch_by_identifiers`], which the spec asks to *record*), a node
//! that cannot be cached, or anything the database rejects.

/// Result alias for the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong talking to Linear or caching it.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Transport-level failure (connect, TLS, decode).
    #[error(transparent)]
    Http(#[from] reqwest::Error),

    /// The configured base URL is empty.
    #[error("linear base url is empty")]
    InvalidBaseUrl,

    /// The configured API key cannot be sent as an HTTP header.
    #[error("linear api key is not a valid HTTP header value")]
    InvalidApiKey(#[source] reqwest::header::InvalidHeaderValue),

    /// Linear answered with a status other than `2xx` (including `429` once
    /// the backoff attempts of `docs/spec/02-linear-sync.md` are exhausted).
    #[error("linear api http {status}: {body}")]
    Status {
        /// The HTTP status code.
        status: u16,
        /// A truncated body, for diagnostics.
        body: String,
    },

    /// Linear answered `2xx` with GraphQL errors.
    #[error("linear graphql {operation}: {}", join_messages(.errors))]
    GraphQl {
        /// GraphQL operation name, for context.
        operation: &'static str,
        /// The errors as sent.
        errors: Vec<GraphQlError>,
    },

    /// Linear answered `2xx` with neither data nor errors.
    #[error("linear graphql {operation}: the response carried neither data nor errors")]
    Empty {
        /// GraphQL operation name, for context.
        operation: &'static str,
    },

    /// Linear answered `2xx` with a body that is not a GraphQL response.
    #[error("linear graphql {operation}: malformed response body ({source}): {body}")]
    Decode {
        /// GraphQL operation name, for context.
        operation: &'static str,
        /// A truncated body, for diagnostics.
        body: String,
        /// The decoding failure.
        #[source]
        source: serde_json::Error,
    },

    /// A cursor-paginated connection claimed `hasNextPage` but did not offer
    /// a cursor that makes progress; following it would loop forever.
    #[error("linear graphql {operation}: hasNextPage without an advancing endCursor")]
    MissingEndCursor {
        /// GraphQL operation name, for context.
        operation: &'static str,
    },

    /// An issue that must be cached (a closure ancestor, child or blocker)
    /// was not returned by Linear.
    #[error("linear issue {id}: {message}")]
    MissingIssue {
        /// Linear UUID (or identifier) that did not resolve.
        id: String,
        /// What Linear answered.
        message: String,
    },

    /// Linear accepted an `issueUpdate` and refused the change
    /// (`success: false`), so the issue did not move.
    #[error("linear refused to move issue {id} to state {state_id}")]
    StateUpdateRefused {
        /// Linear UUID of the issue.
        id: String,
        /// Linear UUID of the state the write asked for.
        state_id: String,
    },

    /// The workspace has no label with the name a quick action asked for
    /// (spec 02 §Mutations: the label is looked up, never created).
    #[error("the Linear workspace has no label named {name:?}")]
    MissingLabel {
        /// The label name that was looked up.
        name: String,
    },

    /// Linear accepted an `issueUpdate` and refused it (`success: false`).
    #[error("linear refused to update issue {id}")]
    UpdateRefused {
        /// Linear UUID of the issue.
        id: String,
    },

    /// A node that Linear sent cannot be cached as-is (unknown workflow state
    /// type, priority outside `0..=4`, `dueDate` that is not `YYYY-MM-DD`).
    #[error("linear issue {identifier}: {message}")]
    InvalidIssue {
        /// Human readable identifier of the offending issue.
        identifier: String,
        /// What is wrong with it.
        message: String,
    },

    /// Anything the database rejected.
    #[error(transparent)]
    Db(#[from] autosched_db::Error),

    /// JSON (de)serialization of a node, a label list or a setting value.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// One entry of a GraphQL `errors` array.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct GraphQlError {
    /// Human readable message.
    pub message: String,
    /// Location of the error, e.g. `["i3"]` for an aliased root field.
    #[serde(default)]
    pub path: Vec<serde_json::Value>,
    /// Server-specific details; Linear puts a `code` in there.
    #[serde(default)]
    pub extensions: Option<serde_json::Map<String, serde_json::Value>>,
}

impl GraphQlError {
    /// Linear's error code (`errors[].extensions.code`), when sent.
    pub(crate) fn code(&self) -> Option<&str> {
        self.extensions.as_ref()?.get("code")?.as_str()
    }

    /// `true` when Linear refused the request because of its rate limit; see
    /// `docs/spec/02-linear-sync.md`.
    pub(crate) fn is_rate_limited(&self) -> bool {
        self.code() == Some(RATE_LIMITED)
    }

    /// The response alias this error is attached to (`path[0]`).
    pub(crate) fn alias(&self) -> Option<&str> {
        self.path.first()?.as_str()
    }
}

impl std::fmt::Display for GraphQlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code() {
            Some(code) => write!(formatter, "{code}: {}", self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

/// GraphQL error code Linear uses for a rate-limited request.
const RATE_LIMITED: &str = "RATELIMITED";

/// Render a list of GraphQL errors as one line.
fn join_messages(errors: &[GraphQlError]) -> String {
    errors
        .iter()
        .map(GraphQlError::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}
