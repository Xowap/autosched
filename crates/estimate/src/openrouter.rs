//! The OpenRouter transport: one POST per request, with the `429`/`5xx`
//! backoff of `docs/spec/06-estimation.md` §2.
//!
//! [`OpenRouterClient`] is an *Adapter* over `reqwest`. It knows nothing about
//! aspects or features, only how to send the two documented bodies
//! (`/chat/completions` and `/embeddings`, verified against
//! <https://openrouter.ai/docs/api-reference/overview> and
//! <https://openrouter.ai/docs/api-reference/embeddings>) and hand back the
//! decoded payload.
//!
//! The base URL and the API key are constructor parameters, so tests point the
//! client at a local mock server; the composition root reads
//! `OPENROUTER_API_KEY` and `[openrouter] base_url`, this crate never reads
//! the environment. The client is cheap to clone (one connection pool is
//! shared by the extractor and the embedder).

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{Error, Result, truncate};

/// Path of the chat completions endpoint, appended to the base URL.
pub const CHAT_PATH: &str = "/chat/completions";

/// Path of the embeddings endpoint, appended to the base URL.
pub const EMBEDDINGS_PATH: &str = "/embeddings";

/// Backoff base: 1s, 2s, 4s … (spec 06 §2).
const DEFAULT_BACKOFF_BASE: Duration = Duration::from_secs(1);

/// Backoff ceiling.
const DEFAULT_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// How many times a `429`/`5xx` response is retried before giving up
/// (1 + 2 + 4 + 8 = 15s of waiting with the default backoff).
const DEFAULT_MAX_ATTEMPTS: u32 = 5;

/// One message of a chat request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatMessage {
    /// The system prompt.
    System(String),
    /// A user turn.
    User(String),
    /// An assistant turn (used to hand back an invalid reply).
    Assistant(String),
}

impl ChatMessage {
    fn role(&self) -> &'static str {
        match self {
            ChatMessage::System(_) => "system",
            ChatMessage::User(_) => "user",
            ChatMessage::Assistant(_) => "assistant",
        }
    }

    fn content(&self) -> &str {
        match self {
            ChatMessage::System(text) | ChatMessage::User(text) | ChatMessage::Assistant(text) => {
                text
            }
        }
    }

    fn to_json(&self) -> Value {
        json!({ "role": self.role(), "content": self.content() })
    }
}

/// OpenRouter base URL plus the retry policy.
#[derive(Clone)]
pub struct OpenRouterClient {
    http: reqwest::Client,
    base_url: String,
    api_key: HeaderValue,
    backoff_base: Duration,
    backoff_max: Duration,
    max_attempts: u32,
}

impl OpenRouterClient {
    /// A client for `base_url` (production:
    /// `https://openrouter.ai/api/v1`), authenticating with `api_key`
    /// (`Authorization: Bearer …`).
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Result<Self> {
        let api_key = api_key.into();
        let api_key =
            HeaderValue::from_str(&format!("Bearer {api_key}")).map_err(Error::InvalidApiKey)?;
        let base_url = base_url.into();
        let base_url = base_url.trim().trim_end_matches('/').to_owned();
        if base_url.is_empty() {
            return Err(Error::InvalidBaseUrl);
        }
        Ok(Self {
            http: reqwest::Client::builder().build()?,
            base_url,
            api_key,
            backoff_base: DEFAULT_BACKOFF_BASE,
            backoff_max: DEFAULT_BACKOFF_MAX,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
        })
    }

    /// Replace the exponential backoff schedule. Tests inject a millisecond
    /// base so the suite never waits a real second.
    pub fn with_backoff(mut self, base: Duration, max: Duration) -> Self {
        self.backoff_base = base;
        self.backoff_max = max;
        self
    }

    /// Ask `model` to complete `messages`, with `temperature: 0` and
    /// `response_format: {"type": "json_object"}`, and return the raw content
    /// of the first choice.
    ///
    /// The caller parses the content (spec 06 §1 owns the schema).
    pub async fn chat(&self, model: &str, messages: &[ChatMessage]) -> Result<String> {
        let body = json!({
            "model": model,
            "messages": messages.iter().map(ChatMessage::to_json).collect::<Vec<_>>(),
            "temperature": 0,
            "response_format": { "type": "json_object" },
        });
        let text = self.post("chat", CHAT_PATH, &body).await?;

        let envelope: ChatEnvelope =
            serde_json::from_str(&text).map_err(|source| Error::ChatDecode {
                body: truncate(&text),
                source,
            })?;
        let content = envelope
            .choices
            .into_iter()
            .next()
            .and_then(|choice| choice.message.content)
            .ok_or(Error::EmptyCompletion)?;
        Ok(content)
    }

    /// Embed `inputs` (at most [`crate::embedder::MAX_EMBED_BATCH`]) with
    /// `model`, in input order.
    pub async fn embeddings(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        let body = json!({ "model": model, "input": inputs });
        let text = self.post("embeddings", EMBEDDINGS_PATH, &body).await?;

        let envelope: EmbeddingsEnvelope =
            serde_json::from_str(&text).map_err(|source| Error::EmbeddingsDecode {
                body: truncate(&text),
                source,
            })?;
        let mut data = envelope.data;
        if data.len() != inputs.len() {
            return Err(Error::EmbeddingCount {
                expected: inputs.len(),
                got: data.len(),
            });
        }
        data.sort_by_key(|entry| entry.index);
        // The response carries the index of each input; a gap means the two
        // sides disagree about what was sent.
        for (position, entry) in data.iter().enumerate() {
            if entry.index != position {
                return Err(Error::EmbeddingIndex {
                    expected: position,
                    got: entry.index,
                });
            }
        }
        Ok(data.into_iter().map(|entry| entry.embedding).collect())
    }

    /// POST `body` to `base_url + path`, retrying `429` and `5xx` with the
    /// exponential backoff of spec 06 §2, and return the body text of a
    /// successful response.
    async fn post(&self, endpoint: &'static str, path: &str, body: &Value) -> Result<String> {
        let url = format!("{}{path}", self.base_url);
        let mut attempt = 0;
        loop {
            let response = self
                .http
                .post(&url)
                .header(AUTHORIZATION, self.api_key.clone())
                .header(CONTENT_TYPE, "application/json")
                .json(body)
                .send()
                .await?;
            let status = response.status();
            let text = response.text().await?;

            let retryable =
                status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
            if retryable && self.retry(endpoint, attempt, &text).await {
                attempt += 1;
                continue;
            }
            if !status.is_success() {
                return Err(Error::Status {
                    endpoint,
                    status: status.as_u16(),
                    body: truncate(&text),
                });
            }
            return Ok(text);
        }
    }

    /// Wait before the next attempt. Returns `false` when the attempts are
    /// exhausted (the caller then reports the failure).
    async fn retry(&self, endpoint: &'static str, attempt: u32, body: &str) -> bool {
        if attempt + 1 >= self.max_attempts {
            return false;
        }
        let delay = self
            .backoff_base
            .saturating_mul(1u32 << attempt)
            .min(self.backoff_max);
        tracing::warn!(
            endpoint,
            attempt = attempt + 1,
            delay_ms = delay.as_millis(),
            body = truncate(body),
            "openrouter throttled, backing off"
        );
        tokio::time::sleep(delay).await;
        true
    }
}

/// `POST /chat/completions` response, reduced to what spec 06 §1 reads.
#[derive(Deserialize)]
struct ChatEnvelope {
    #[serde(default)]
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatChoiceMessage,
}

#[derive(Deserialize)]
struct ChatChoiceMessage {
    #[serde(default)]
    content: Option<String>,
}

/// `POST /embeddings` response.
#[derive(Deserialize)]
struct EmbeddingsEnvelope {
    #[serde(default)]
    data: Vec<EmbeddingEntry>,
}

#[derive(Deserialize)]
struct EmbeddingEntry {
    index: usize,
    embedding: Vec<f32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_roles_match_the_api() {
        assert_eq!(
            ChatMessage::System("s".to_owned()).to_json()["role"],
            "system"
        );
        assert_eq!(ChatMessage::User("u".to_owned()).to_json()["role"], "user");
        assert_eq!(
            ChatMessage::Assistant("a".to_owned()).to_json()["role"],
            "assistant"
        );
    }

    #[test]
    fn rejects_an_empty_base_url() {
        assert!(matches!(
            OpenRouterClient::new("", "key"),
            Err(Error::InvalidBaseUrl)
        ));
        assert!(matches!(
            OpenRouterClient::new("   ", "key"),
            Err(Error::InvalidBaseUrl)
        ));
    }

    #[test]
    fn rejects_a_key_that_is_not_a_header_value() {
        assert!(matches!(
            OpenRouterClient::new("https://example.test", "bad\nkey"),
            Err(Error::InvalidApiKey(_))
        ));
    }

    #[test]
    fn trailing_slashes_do_not_double_up() {
        let client = OpenRouterClient::new("https://example.test/api/v1/", "key").expect("client");
        assert_eq!(client.base_url, "https://example.test/api/v1");
    }
}
