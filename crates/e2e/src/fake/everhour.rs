//! `FakeEverhour`: Everhour's REST API over a local HTTP server
//! (`docs/spec/10-e2e.md`, `docs/spec/11-everhour-export.md` §2).
//!
//! The real `EverhourClient` talks to it through the account's `base_url`. It
//! serves the endpoints the export needs — the authenticated user, the time
//! records of a date range (what makes a day "empty"), the task of a Linear
//! issue (`li:<issue id>`) and its search fallback, and `POST /time` — and it
//! checks the `X-Api-Key` header, so a scenario proves the app sends the key it
//! read from the keyring.
//!
//! Its state is inspectable: which records it holds ([`FakeEverhour::times`])
//! and what was posted to it ([`FakeEverhour::posts`]).
//!
//! The envelopes are those of the real `autosched_everhour::EverhourClient` —
//! `GET /users/me`, `GET /users/<id>/time?from=&to=&limit=&page=`,
//! `GET /tasks/<id>`, `GET /tasks/search?query=&searchInClosed=true` and
//! `POST /time` with `{task, date, time, user, comment}` — and
//! `tests/fixtures.rs` drives every one of them through that client, so a
//! drift between the two fails there rather than in a scenario.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use autosched_app::demo;
use chrono::NaiveDate;
use serde_json::{Value, json};
use wiremock::{MockServer, Request, ResponseTemplate};

use crate::fake::{self, body};

/// An Everhour API for one account.
pub struct FakeEverhour {
    runtime: Arc<tokio::runtime::Runtime>,
    server: MockServer,
    state: Arc<Mutex<State>>,
}

/// What the fake holds: the user, the tasks, the time records.
struct State {
    api_key: String,
    user_id: String,
    user_name: String,
    /// Everhour task id → `(identifier it maps to, display name)`.
    tasks: BTreeMap<String, (String, String)>,
    times: Vec<TimeRecord>,
    posts: Vec<Value>,
    next_id: u64,
}

/// One time record of the account, as Everhour holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeRecord {
    /// The local date the record belongs to.
    pub date: NaiveDate,
    /// Seconds recorded on that date.
    pub seconds: u64,
    /// The Everhour task id (`li:<issue id>` for a Linear issue).
    pub task: String,
    /// The comment, when the caller sent one.
    pub comment: Option<String>,
}

impl FakeEverhour {
    /// Start the fake with one user and no records.
    pub fn start() -> Result<Self> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .context("starting the FakeEverhour runtime")?,
        );
        let server = fake::server(&runtime);
        let state = Arc::new(Mutex::new(State {
            api_key: "everhour-test-key".to_owned(),
            user_id: "42".to_owned(),
            user_name: "Rémy".to_owned(),
            tasks: BTreeMap::new(),
            times: Vec::new(),
            posts: Vec::new(),
            next_id: 1,
        }));

        for method in ["GET", "POST"] {
            let state = Arc::clone(&state);
            fake::mount(&runtime, &server, method, None, move |request| {
                dispatch(&state, request)
            });
        }

        Ok(Self {
            runtime,
            server,
            state,
        })
    }

    /// The `base_url` an Everhour account is pointed at.
    pub fn base_url(&self) -> String {
        self.server.uri()
    }

    /// The API key the fake accepts, for the scenario to store in the keyring.
    pub fn api_key(&self) -> String {
        self.state
            .lock()
            .expect("the fake everhour lock")
            .api_key
            .clone()
    }

    /// The detected user the Settings window shows.
    pub fn user(&self) -> (String, String) {
        let state = self.state.lock().expect("the fake everhour lock");
        (state.user_id.clone(), state.user_name.clone())
    }

    /// The Everhour task of the Linear issue `identifier`, as the Linear
    /// integration creates it (`docs/spec/11-everhour-export.md` §2:
    /// `li:<linear issue id>`), named `name`.
    ///
    /// Returns the task id.
    pub fn add_linear_task(&self, identifier: &str, name: &str) -> String {
        let task = format!("li:{}", demo::issue_id(identifier));
        self.state
            .lock()
            .expect("the fake everhour lock")
            .tasks
            .insert(task.clone(), (identifier.to_owned(), name.to_owned()));
        task
    }

    /// An existing time record: the day of `date` is then **not empty** for
    /// the export (`docs/spec/11-everhour-export.md` §3.2).
    pub fn fill(&self, date: NaiveDate, task: impl Into<String>, seconds: u64) {
        self.state
            .lock()
            .expect("the fake everhour lock")
            .times
            .push(TimeRecord {
                date,
                seconds,
                task: task.into(),
                comment: None,
            });
    }

    /// Every time record the fake holds, in the order it hands them out.
    pub fn times(&self) -> Vec<TimeRecord> {
        self.state
            .lock()
            .expect("the fake everhour lock")
            .times
            .clone()
    }

    /// How many requests the server answered (a cheap liveness check).
    pub fn requests(&self) -> usize {
        self.runtime
            .block_on(self.server.received_requests())
            .map(|requests| requests.len())
            .unwrap_or(0)
    }

    /// The bodies of every `POST /time`, in order.
    pub fn posts(&self) -> Vec<Value> {
        self.state
            .lock()
            .expect("the fake everhour lock")
            .posts
            .clone()
    }
}

/// Answer one request.
fn dispatch(state: &Mutex<State>, request: &Request) -> ResponseTemplate {
    let mut state = state.lock().expect("the fake everhour lock");
    let path = request.url.path().to_owned();

    // The API key is passed in the header of every call
    // (`docs/spec/11-everhour-export.md` §2); a client that forgot it must not
    // pass a scenario.
    let key = request
        .headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if key != state.api_key {
        return fake::json(
            401,
            json!({ "message": "Invalid API key: expected X-Api-Key" }),
        );
    }

    match (request.method.as_str(), path.as_str()) {
        ("GET", "/users/me") => {
            fake::json(200, json!({ "id": state.user_id, "name": state.user_name }))
        }
        ("GET", _) if path.ends_with("/time") => {
            let asked = path
                .trim_start_matches("/users/")
                .trim_end_matches("/time")
                .to_owned();
            if asked != state.user_id {
                return fake::json(
                    404,
                    json!({ "message": format!("FakeEverhour has no user {asked}") }),
                );
            }
            let range = match range_of(request) {
                Ok(range) => range,
                Err(error) => return bad_request(&error),
            };
            let records: Vec<Value> = state
                .times
                .iter()
                .filter(|record| range.contains(&record.date))
                .enumerate()
                .map(|(index, record)| time_record(&state, index, record))
                .collect();
            fake::json(200, Value::Array(records))
        }
        ("GET", "/tasks/search") => {
            let query = query_parameter(request, "query").unwrap_or_default();
            let matches: Vec<Value> = state
                .tasks
                .iter()
                .filter(|(_, (identifier, _))| identifier.eq_ignore_ascii_case(&query))
                .map(|(id, (identifier, name))| {
                    json!({ "id": id, "name": name, "number": identifier })
                })
                .collect();
            fake::json(200, Value::Array(matches))
        }
        ("GET", _) if path.starts_with("/tasks/") => {
            let id = path.trim_start_matches("/tasks/").to_owned();
            match state.tasks.get(&id) {
                Some((identifier, name)) => {
                    fake::json(200, json!({ "id": id, "name": name, "number": identifier }))
                }
                None => fake::json(404, json!({ "message": format!("Task {id} not found") })),
            }
        }
        ("POST", "/time") => {
            let body = match body(request) {
                Ok(body) => body,
                Err(error) => return bad_request(&error),
            };
            let record = match record_of(&body) {
                Ok(record) => record,
                Err(error) => return bad_request(&error),
            };
            if !state.tasks.contains_key(&record.task) {
                return fake::json(
                    400,
                    json!({ "message": format!("Task {} does not exist", record.task) }),
                );
            }
            state.posts.push(body.clone());
            state.times.push(record.clone());
            let id = state.next_id;
            state.next_id += 1;
            fake::json(201, time_record(&state, id as usize, &record))
        }
        (method, path) => fake::json(
            404,
            json!({
                "message": format!(
                    "FakeEverhour does not implement {method} {path}; it serves \
                     GET /users/me, GET /users/<id>/time, GET /tasks/<id>, \
                     GET /tasks/search and POST /time"
                ),
            }),
        ),
    }
}

/// One record in the shape Everhour returns.
fn time_record(state: &State, index: usize, record: &TimeRecord) -> Value {
    let task_name = state
        .tasks
        .get(&record.task)
        .map(|(identifier, _)| identifier.clone())
        .unwrap_or_else(|| record.task.clone());
    json!({
        "id": index + 1,
        "date": record.date.to_string(),
        "time": record.seconds,
        "task": { "id": record.task, "name": task_name },
        "user": { "id": state.user_id },
        "comment": record.comment,
    })
}

/// The `POST /time` body of `docs/spec/11-everhour-export.md` §2.
fn record_of(body: &Value) -> std::result::Result<TimeRecord, String> {
    let field = |key: &str| -> std::result::Result<&Value, String> {
        body.get(key)
            .ok_or_else(|| format!("POST /time has no {key}"))
    };
    let date = field("date")?
        .as_str()
        .ok_or_else(|| "`date` is not a string".to_owned())?;
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_err(|error| format!("`date` {date:?} is not YYYY-MM-DD ({error})"))?;
    let seconds = field("time")?
        .as_u64()
        .ok_or_else(|| "`time` is not a number of seconds".to_owned())?;
    let task = field("task")?
        .as_str()
        .ok_or_else(|| "`task` is not a string".to_owned())?
        .to_owned();
    Ok(TimeRecord {
        date,
        seconds,
        task,
        comment: body
            .get("comment")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

/// The `from`/`to` range of a time query.
fn range_of(request: &Request) -> std::result::Result<TimeRange, String> {
    let parse = |name: &str| -> std::result::Result<NaiveDate, String> {
        let value = query_parameter(request, name)
            .ok_or_else(|| format!("the time query has no {name} parameter"))?;
        NaiveDate::parse_from_str(&value, "%Y-%m-%d")
            .map_err(|error| format!("{name}={value} is not YYYY-MM-DD ({error})"))
    };
    let from = parse("from")?;
    let to = parse("to")?;
    Ok(TimeRange { from, to })
}

/// One date range, inclusive.
struct TimeRange {
    from: NaiveDate,
    to: NaiveDate,
}

impl TimeRange {
    fn contains(&self, date: &NaiveDate) -> bool {
        self.from <= *date && *date <= self.to
    }
}

/// One query parameter of a request URL.
fn query_parameter(request: &Request, name: &str) -> Option<String> {
    request
        .url
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// A 400 with a readable message.
fn bad_request(message: &str) -> ResponseTemplate {
    fake::json(
        400,
        json!({ "message": format!("FakeEverhour: {message}") }),
    )
}
