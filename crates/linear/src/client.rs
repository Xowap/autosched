//! The Linear GraphQL transport: one POST per operation, with the
//! rate-limit backoff of `docs/spec/02-linear-sync.md`.
//!
//! [`LinearClient`] is an *Adapter* over `reqwest`: it knows nothing about
//! issues or settings, only how to send a GraphQL document and hand back the
//! decoded envelope (`data` plus `errors`). The operations themselves live in
//! [`crate::api`], the sync passes in [`crate::sync`].
//!
//! The base URL is a constructor parameter so tests point the client at a
//! local mock server; the API key is passed in by the caller (the composition
//! root reads `LINEAR_API_KEY`), this crate never reads the environment.

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{Error, GraphQlError, Result};

/// Backoff base of the spec: 1s, 2s, 4s …
const DEFAULT_BACKOFF_BASE: Duration = Duration::from_secs(1);

/// Backoff ceiling of the spec.
const DEFAULT_BACKOFF_MAX: Duration = Duration::from_secs(60);

/// How many times a rate-limited request is retried before giving up
/// (1 + 2 + 4 + 8 + 16 + 32 = 63s of waiting with the default backoff).
const DEFAULT_MAX_ATTEMPTS: u32 = 7;

/// Longest body kept in an error message.
const MAX_BODY_IN_ERROR: usize = 512;

/// A GraphQL response: `data` may be absent (or null) when `errors` is not
/// empty, which is exactly what the aliased batch lookups need to see.
///
/// The explicit `bound` is what keeps a missing `data` a `None`: without it
/// serde would add `T: Default` to the impl, which no response type is.
#[derive(Debug, serde::Deserialize)]
#[serde(bound(deserialize = "T: serde::Deserialize<'de>"))]
pub(crate) struct Envelope<T> {
    /// The requested data, when Linear returned any.
    #[serde(default)]
    pub(crate) data: Option<T>,
    /// The errors, in the order Linear sent them.
    #[serde(default)]
    pub(crate) errors: Vec<GraphQlError>,
}

impl<T> Envelope<T> {
    /// The data of a response, failing loudly on any GraphQL error.
    pub(crate) fn into_data(self, operation: &'static str) -> Result<T> {
        if !self.errors.is_empty() {
            return Err(Error::GraphQl {
                operation,
                errors: self.errors,
            });
        }
        self.data.ok_or(Error::Empty { operation })
    }
}

/// Linear GraphQL endpoint plus the retry policy.
pub struct LinearClient {
    http: reqwest::Client,
    endpoint: String,
    authorization: HeaderValue,
    backoff_base: Duration,
    backoff_max: Duration,
    max_attempts: u32,
}

impl LinearClient {
    /// A client for `base_url` (production:
    /// `https://api.linear.app/graphql`), authenticating with the personal
    /// API key `api_key` — personal keys are sent bare, without `Bearer`.
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Result<Self> {
        let authorization = HeaderValue::from_str(&api_key.into()).map_err(Error::InvalidApiKey)?;
        let endpoint = base_url.into();
        if endpoint.is_empty() {
            return Err(Error::InvalidBaseUrl);
        }
        Ok(Self {
            http: reqwest::Client::builder().build()?,
            endpoint,
            authorization,
            backoff_base: DEFAULT_BACKOFF_BASE,
            backoff_max: DEFAULT_BACKOFF_MAX,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
        })
    }

    /// Replace the exponential backoff schedule. Tests inject a millisecond
    /// base so the suite never waits a real second (spec 02 §Testability).
    pub fn with_backoff(mut self, base: Duration, max: Duration) -> Self {
        self.backoff_base = base;
        self.backoff_max = max;
        self
    }

    /// Run one GraphQL operation.
    ///
    /// Retries on HTTP 429 and on a `RATELIMITED` GraphQL error with the
    /// exponential backoff of the spec; every other response is returned as
    /// an [`Envelope`] so the caller decides whether `errors` are fatal.
    pub(crate) async fn query<T: DeserializeOwned>(
        &self,
        operation: &'static str,
        document: &str,
        variables: Value,
    ) -> Result<Envelope<T>> {
        let body = serde_json::json!({ "query": document, "variables": variables });
        let mut attempt = 0;
        loop {
            let response = self
                .http
                .post(&self.endpoint)
                .header(AUTHORIZATION, self.authorization.clone())
                .json(&body)
                .send()
                .await?;
            let status = response.status();
            let text = response.text().await?;

            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                if !self.retry(operation, attempt, &text).await {
                    return Err(Error::Status {
                        status: status.as_u16(),
                        body: truncate(&text),
                    });
                }
                attempt += 1;
                continue;
            }
            if !status.is_success() {
                return Err(Error::Status {
                    status: status.as_u16(),
                    body: truncate(&text),
                });
            }

            let envelope: Envelope<T> =
                serde_json::from_str(&text).map_err(|source| Error::Decode {
                    operation,
                    body: truncate(&text),
                    source,
                })?;
            if envelope.errors.iter().any(GraphQlError::is_rate_limited)
                && self.retry(operation, attempt, &text).await
            {
                attempt += 1;
                continue;
            }
            return Ok(envelope);
        }
    }

    /// Wait before the next attempt. Returns `false` when the attempts are
    /// exhausted (the caller then reports the failure).
    async fn retry(&self, operation: &'static str, attempt: u32, body: &str) -> bool {
        if attempt + 1 >= self.max_attempts {
            return false;
        }
        let delay = self
            .backoff_base
            .saturating_mul(1u32 << attempt)
            .min(self.backoff_max);
        tracing::warn!(
            operation,
            attempt = attempt + 1,
            delay_ms = delay.as_millis(),
            body = truncate(body),
            "linear rate limited, backing off"
        );
        tokio::time::sleep(delay).await;
        true
    }
}

/// Keep error messages and logs bounded.
fn truncate(body: &str) -> String {
    if body.len() <= MAX_BODY_IN_ERROR {
        return body.to_owned();
    }
    let mut end = MAX_BODY_IN_ERROR;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &body[..end])
}
