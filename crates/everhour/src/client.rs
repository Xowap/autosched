//! The Everhour REST client.

use std::time::Duration;

use async_trait::async_trait;
use chrono::NaiveDate;
use serde::{Deserialize, Deserializer};

use crate::api::ExportApi;
use crate::error::{Error, Result};

/// The production endpoint (`docs/spec/11-everhour-export.md` §2).
pub const DEFAULT_BASE_URL: &str = "https://api.everhour.com";

/// How many attempts a rate-limited request may take before it fails.
const DEFAULT_MAX_ATTEMPTS: u32 = 4;

/// How long to wait when Everhour sends no `Retry-After` header.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(1);

/// How many records one page of `GET /users/{id}/time` asks for.
///
/// Everhour answers a bare JSON array with no total, so a page is the last one
/// as soon as it comes back shorter than this (`docs/spec/11-everhour-export.md`
/// §2).
const PAGE_LIMIT: u32 = 1000;

/// The longest range one time-record request asks for.
///
/// Everhour's own tooling caps a user's time range at 31 days, so a longer
/// range is read as several requests.
const MAX_RANGE_DAYS: i64 = 31;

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

/// One Everhour task (`GET /tasks/{id}`).
///
/// `number` is the issue key of the platform the task comes from (`ED-774`),
/// which is what the export matches a ticket identifier against when the task
/// id scheme does not hold (spec 11 §2).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Task {
    /// Task id, e.g. `li:<linear issue id>` (spec 11 §2).
    pub id: String,
    /// Task name.
    #[serde(default)]
    pub name: String,
    /// Issue key in the source platform, when the task comes from one.
    #[serde(default)]
    pub number: Option<String>,
}

/// One time record (`GET /users/{id}/time`).
///
/// Only the facts the export uses are read: the date the time sits on, how much
/// of it there is, and the task it belongs to. Everhour sends `task` as an
/// object on some endpoints and as an id elsewhere, so both are accepted.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TimeRecord {
    /// Time record id.
    #[serde(deserialize_with = "text_id")]
    pub id: String,
    /// Seconds recorded.
    pub time: u32,
    /// The date the time sits on, as the account's own day (`YYYY-MM-DD`).
    pub date: NaiveDate,
    /// The task's id, when the record carries one.
    #[serde(default, deserialize_with = "task_id")]
    pub task: Option<String>,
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
        let value = self.get("/users/me", &[]).await?;
        Ok(serde_json::from_value(value)?)
    }

    /// The time records of `user_id` between `from` and `to`, both included
    /// (spec 11 §2).
    ///
    /// The range is read in windows of at most [`MAX_RANGE_DAYS`] days, each
    /// paginated by [`PAGE_LIMIT`] records, and the records of every window are
    /// returned in the order Everhour sent them.
    pub async fn time_records(
        &self,
        user_id: &str,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Vec<TimeRecord>> {
        let path = format!("/users/{user_id}/time");
        let mut records = Vec::new();
        let mut window_start = from;
        while window_start <= to {
            let window_end = to.min(window_start + chrono::Duration::days(MAX_RANGE_DAYS - 1));
            let mut page = 1;
            loop {
                let query = [
                    ("from", window_start.to_string()),
                    ("to", window_end.to_string()),
                    ("limit", PAGE_LIMIT.to_string()),
                    ("page", page.to_string()),
                ];
                let value = self.get(&path, &query).await?;
                let mut page_records: Vec<TimeRecord> = serde_json::from_value(value)?;
                let last = page_records.len() < PAGE_LIMIT as usize;
                records.append(&mut page_records);
                if last {
                    break;
                }
                page += 1;
            }
            window_start = match window_end.succ_opt() {
                Some(next) => next,
                None => break,
            };
        }
        Ok(records)
    }

    /// One task by id (spec 11 §2), or `None` when this account has no such
    /// task (the 404 that sends the export to [`Self::search_tasks`]).
    pub async fn task(&self, task_id: &str) -> Result<Option<Task>> {
        match self.get_optional(&format!("/tasks/{task_id}")).await? {
            Some(value) => Ok(Some(serde_json::from_value(value)?)),
            None => Ok(None),
        }
    }

    /// The tasks matching `query`, closed ones included (spec 11 §2).
    pub async fn search_tasks(&self, query: &str) -> Result<Vec<Task>> {
        let value = self
            .get(
                "/tasks/search",
                &[
                    ("query", query.to_owned()),
                    ("searchInClosed", "true".to_owned()),
                ],
            )
            .await?;
        Ok(serde_json::from_value(value)?)
    }

    /// Post `seconds` on `task_id` for `user_id` on `date` (spec 11 §2:
    /// `POST /time`), with `comment`.
    pub async fn add_time(
        &self,
        user_id: &str,
        task_id: &str,
        date: NaiveDate,
        seconds: u32,
        comment: &str,
    ) -> Result<TimeRecord> {
        let value = self
            .post(
                "/time",
                &serde_json::json!({
                    "task": task_id,
                    "date": date.to_string(),
                    "time": seconds,
                    "user": user_id,
                    "comment": comment,
                }),
            )
            .await?;
        Ok(serde_json::from_value(value)?)
    }

    /// `GET path` with `query`, retrying while Everhour answers 429.
    async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<serde_json::Value> {
        let (status, body) = self
            .send(|| self.request(reqwest::Method::GET, path, query))
            .await?;
        self.decode(status, &body)
    }

    /// `GET path`, `None` when Everhour answers 404.
    async fn get_optional(&self, path: &str) -> Result<Option<serde_json::Value>> {
        let (status, body) = self
            .send(|| self.request(reqwest::Method::GET, path, &[]))
            .await?;
        match status {
            404 => Ok(None),
            _ => self.decode(status, &body).map(Some),
        }
    }

    /// `POST path` with `body`, retrying while Everhour answers 429.
    async fn post(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        let (status, body) = self
            .send(|| self.request(reqwest::Method::POST, path, &[]).json(body))
            .await?;
        self.decode(status, &body)
    }

    /// The request for `method path?query` of this account, authenticated with
    /// its key and never printing it.
    ///
    /// The query string is built here rather than with `RequestBuilder::query`
    /// (which needs reqwest's optional `query` feature): the values the export
    /// sends are dates, identifiers, numbers and a flag.
    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
    ) -> reqwest::RequestBuilder {
        let mut url = format!("{}{path}", self.base_url);
        for (index, (key, value)) in query.iter().enumerate() {
            url.push(match index {
                0 => '?',
                _ => '&',
            });
            url.push_str(&encode(key));
            url.push('=');
            url.push_str(&encode(value));
        }
        self.http
            .request(method, url)
            .header("X-Api-Key", &self.api_key)
    }

    /// Send the request `build` makes, waiting and retrying while Everhour rate
    /// limits it (spec 11 §2: on 429 wait `Retry-After` seconds).
    ///
    /// The request is built again for every attempt: a rate-limited request is
    /// sent more than once, and a `RequestBuilder` is consumed by `send`.
    async fn send(&self, build: impl Fn() -> reqwest::RequestBuilder) -> Result<(u16, String)> {
        let mut attempt = 1;
        loop {
            let response = build().send().await?;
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
            return Ok((status.as_u16(), body));
        }
    }

    /// The JSON body of a successful answer, or the error of any other status
    /// (spec 11 §2).
    fn decode(&self, status: u16, body: &str) -> Result<serde_json::Value> {
        if !(200..300).contains(&status) {
            return Err(Error::Status {
                status,
                message: message_of(body),
            });
        }
        Ok(serde_json::from_str(body)?)
    }
}

#[async_trait]
impl ExportApi for EverhourClient {
    async fn user(&self) -> Result<User> {
        EverhourClient::user(self).await
    }

    async fn time_records(
        &self,
        user_id: &str,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Vec<TimeRecord>> {
        EverhourClient::time_records(self, user_id, from, to).await
    }

    async fn task(&self, task_id: &str) -> Result<Option<Task>> {
        EverhourClient::task(self, task_id).await
    }

    async fn search_tasks(&self, query: &str) -> Result<Vec<Task>> {
        EverhourClient::search_tasks(self, query).await
    }

    async fn add_time(
        &self,
        user_id: &str,
        task_id: &str,
        date: NaiveDate,
        seconds: u32,
        comment: &str,
    ) -> Result<TimeRecord> {
        EverhourClient::add_time(self, user_id, task_id, date, seconds, comment).await
    }
}

/// Percent-encode one query value, so an identifier or a search text can hold
/// anything (RFC 3986's unreserved characters stay as they are).
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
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

/// The task id of a time record: Everhour sends the whole task object on some
/// endpoints and the bare id on others, so both are read.
fn task_id<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(id)) => Ok(Some(id)),
        Some(serde_json::Value::Object(task)) => match task.get("id") {
            Some(serde_json::Value::String(id)) => Ok(Some(id.clone())),
            Some(serde_json::Value::Number(id)) => Ok(Some(id.to_string())),
            Some(other) => Err(serde::de::Error::custom(format!(
                "expected a task id, got {other}"
            ))),
            None => Ok(None),
        },
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected a task, got {other}"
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

    #[test]
    fn a_time_record_is_read_with_either_task_shape() {
        // The whole task object (the documented shape of a user time record).
        let record: TimeRecord = serde_json::from_str(
            r#"{"id":2660155,"time":3600,"date":"2026-10-20","task":{"id":"li:abc","name":"t"}}"#,
        )
        .unwrap();
        assert_eq!(record.id, "2660155");
        assert_eq!(record.time, 3600);
        assert_eq!(record.date.to_string(), "2026-10-20");
        assert_eq!(record.task.as_deref(), Some("li:abc"));

        // The bare id, and no task at all.
        let record: TimeRecord =
            serde_json::from_str(r#"{"id":"1","time":60,"date":"2026-10-20","task":"li:abc"}"#)
                .unwrap();
        assert_eq!(record.task.as_deref(), Some("li:abc"));
        let record: TimeRecord =
            serde_json::from_str(r#"{"id":"1","time":60,"date":"2026-10-20"}"#).unwrap();
        assert_eq!(record.task, None);
        assert!(serde_json::from_str::<TimeRecord>(r#"{"id":"1","time":60}"#).is_err());
    }

    #[test]
    fn a_task_reads_its_number_and_ignores_what_it_does_not_use() {
        let task: Task = serde_json::from_str(
            r#"{"id":"li:abc","name":"Seminal","number":"KFF-129","projects":["li:p"],"labels":[]}"#,
        )
        .unwrap();
        assert_eq!(task.number.as_deref(), Some("KFF-129"));
        let task: Task = serde_json::from_str(r#"{"id":"ev:1","name":"Native"}"#).unwrap();
        assert_eq!(task.number, None);
    }
}
