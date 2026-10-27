//! The Everhour REST client.

use std::time::Duration;

use serde::{Deserialize, Deserializer};

use crate::error::{Error, Result};

/// The production endpoint (`docs/spec/11-everhour-export.md` §2).
pub const DEFAULT_BASE_URL: &str = "https://api.everhour.com";

/// How many attempts a rate-limited request may take before it fails.
const DEFAULT_MAX_ATTEMPTS: u32 = 4;

/// How long to wait when Everhour sends no `Retry-After` header.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(1);

/// The client of one Everhour account.
pub struct EverhourClient {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    max_attempts: u32,
}

/// The authenticated user (`GET /users/me`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct User {
    /// Everhour user id, as the text the account row stores.
    #[serde(deserialize_with = "text_id")]
    pub id: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
}

impl std::fmt::Debug for EverhourClient {
    /// Never print the API key: the client describes itself by its endpoint.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EverhourClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl EverhourClient {
    /// A client for `base_url` authenticating with `api_key`.
    ///
    /// The key is only ever put in the `X-Api-Key` header: it is never logged,
    /// never part of an error message.
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Result<Self> {
        let base_url = base_url.into();
        if base_url.trim().is_empty() {
            return Err(Error::InvalidBaseUrl);
        }
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err(Error::InvalidApiKey("the key is empty".to_owned()));
        }
        Ok(Self {
            http: reqwest::Client::builder().build()?,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
        })
    }

    /// Replace the number of attempts a rate-limited request may take.
    pub fn with_max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts.max(1);
        self
    }

    /// The authenticated user: what the Settings window shows as the account's
    /// detected user (`docs/spec/12-application.md` §2).
    pub async fn user(&self) -> Result<User> {
        let value = self.get("/users/me").await?;
        Ok(serde_json::from_value(value)?)
    }

    /// `GET path`, retrying while Everhour answers 429.
    async fn get(&self, path: &str) -> Result<serde_json::Value> {
        let url = format!("{}{path}", self.base_url);
        let mut attempt = 1;
        loop {
            let response = self
                .http
                .get(&url)
                .header("X-Api-Key", &self.api_key)
                .send()
                .await?;
            let status = response.status();

            if status.as_u16() == 429 && attempt < self.max_attempts {
                let wait = retry_after(&response).unwrap_or(DEFAULT_RETRY_AFTER);
                tracing::warn!(
                    attempt,
                    wait_secs = wait.as_secs(),
                    "Everhour rate limited the request; retrying"
                );
                tokio::time::sleep(wait).await;
                attempt += 1;
                continue;
            }

            let body = response.text().await?;
            if !status.is_success() {
                return Err(Error::Status {
                    status: status.as_u16(),
                    message: message_of(&body),
                });
            }
            return Ok(serde_json::from_str(&body)?);
        }
    }
}

/// The `Retry-After` of a response, in seconds.
fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    let seconds: u64 = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds))
}

/// The readable part of an error body: Everhour's `message` field when there
/// is one, the body itself otherwise (truncated — an error page is not a log
/// line).
fn message_of(body: &str) -> String {
    let message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(|message| message.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.trim().to_owned());

    match message.char_indices().nth(300) {
        Some((index, _)) => format!("{}…", &message[..index]),
        None => message,
    }
}

/// Everhour sends the user id as a number; the account row stores text, so the
/// client accepts either (it does not depend on which JSON number type the API
/// picks).
fn text_id<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::String(text) => Ok(text),
        serde_json::Value::Number(number) => Ok(number.to_string()),
        other => Err(serde::de::Error::custom(format!(
            "expected a user id, got {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn an_empty_endpoint_or_key_is_rejected() {
        assert!(matches!(
            EverhourClient::new("", "key").unwrap_err(),
            Error::InvalidBaseUrl
        ));
        assert!(matches!(
            EverhourClient::new(DEFAULT_BASE_URL, "  ").unwrap_err(),
            Error::InvalidApiKey(_)
        ));
    }

    #[test]
    fn a_trailing_slash_does_not_double_in_the_url() {
        let client = EverhourClient::new("https://api.everhour.com/", "key").unwrap();
        assert_eq!(client.base_url, "https://api.everhour.com");
    }

    #[test]
    fn an_error_body_is_read_but_truncated() {
        assert_eq!(
            message_of(r#"{"message":"Invalid API key"}"#),
            "Invalid API key"
        );
        assert_eq!(message_of("  plain text  "), "plain text");
        let long = "x".repeat(500);
        let message = message_of(&long);
        assert!(message.ends_with('…'), "message was {message}");
        assert_eq!(message.chars().count(), 301);
    }

    #[test]
    fn the_user_id_is_read_as_text_whatever_json_type_it_has() {
        let user: User = serde_json::from_str(r#"{"id":42,"name":"Rémy"}"#).unwrap();
        assert_eq!((user.id.as_str(), user.name.as_str()), ("42", "Rémy"));
        let user: User = serde_json::from_str(r#"{"id":"42"}"#).unwrap();
        assert_eq!(user.id, "42");
        assert!(serde_json::from_str::<User>(r#"{"id":[1]}"#).is_err());
    }
}
