//! `FakeLlm`: an OpenRouter-compatible API over a local HTTP server
//! (`docs/spec/10-e2e.md`).
//!
//! The real `OpenRouterClient` of `autosched-estimate` and OpenCode itself
//! talk to it through the ordinary settings (`estimation.base_url`) and the
//! provider configuration of `TempHome`'s OpenCode. It answers the two
//! endpoints of `docs/spec/06-estimation.md` §2 — `/chat/completions` and
//! `/embeddings` — and records what it was asked, so a scenario can assert on
//! the prompts (which ticket a run mentioned) and on the number of calls.
//!
//! Chat replies are scripted: a scenario pushes the next answer with
//! [`FakeLlm::push_reply`]; with no script left, the extractor's own contract
//! (`docs/spec/06-estimation.md` §1) is used, so the estimation job of a
//! scenario runs without a script. Embeddings are deterministic vectors derived
//! from the text, so the same text always embeds to the same vector and a
//! cached aspect stays cached.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use wiremock::{MockServer, Request, ResponseTemplate};

use crate::fake::{self, body};

/// Dimensions of the vectors [`FakeLlm`] returns.
///
/// A real embedding model has thousands; the estimator stores whatever
/// dimension it is given (`embedding.dim`), so a small deterministic vector
/// keeps a scenario fast.
pub const EMBEDDING_DIM: usize = 64;

/// The model name the fake reports when a request does not name one.
const DEFAULT_MODEL: &str = "fake/model";

/// An OpenAI-compatible chat and embeddings endpoint.
pub struct FakeLlm {
    runtime: Arc<tokio::runtime::Runtime>,
    server: MockServer,
    state: Arc<Mutex<State>>,
}

/// What the fake was asked, and what it answers next.
#[derive(Default)]
struct State {
    chat_replies: VecDeque<String>,
    chats: Vec<Value>,
    embedded: Vec<String>,
}

impl FakeLlm {
    /// Start the fake on the estimator's OpenRouter path (`/api/v1/...`).
    pub fn start() -> Result<Self> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .context("starting the FakeLlm runtime")?,
        );
        let server = fake::server(&runtime);
        let state = Arc::new(Mutex::new(State::default()));

        {
            let state = Arc::clone(&state);
            fake::mount(
                &runtime,
                &server,
                "POST",
                Some(COMPLETIONS_PATH),
                move |request| chat(&state, request),
            );
        }
        {
            let state = Arc::clone(&state);
            fake::mount(
                &runtime,
                &server,
                "POST",
                Some(EMBEDDINGS_PATH),
                move |request| embeddings(&state, request),
            );
        }

        Ok(Self {
            runtime,
            server,
            state,
        })
    }

    /// The `base_url` an OpenRouter client or OpenCode provider is pointed at.
    pub fn base_url(&self) -> String {
        format!("{}{}", self.server.uri(), BASE_PATH)
    }

    /// Answer the next chat request with `content`, in order.
    pub fn push_reply(&self, content: impl Into<String>) {
        self.state
            .lock()
            .expect("the fake llm lock")
            .chat_replies
            .push_back(content.into());
    }

    /// Every chat request received, as the JSON body that was sent.
    pub fn chats(&self) -> Vec<Value> {
        self.state.lock().expect("the fake llm lock").chats.clone()
    }

    /// The text of every message of every chat request, in order.
    ///
    /// What a scenario greps to assert that a run mentioned a ticket.
    pub fn messages(&self) -> Vec<String> {
        self.chats()
            .iter()
            .flat_map(|chat| {
                chat.get("messages")
                    .and_then(Value::as_array)
                    .map(|messages| {
                        messages
                            .iter()
                            .filter_map(|message| {
                                message
                                    .get("content")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .collect()
    }

    /// The inputs of every embeddings request, in order.
    pub fn embedded_inputs(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("the fake llm lock")
            .embedded
            .clone()
    }

    /// How many requests the server answered.
    pub fn requests(&self) -> usize {
        self.runtime
            .block_on(self.server.received_requests())
            .map(|requests| requests.len())
            .unwrap_or(0)
    }
}

/// The path of a chat completion, under [`BASE_PATH`].
const COMPLETIONS_PATH: &str = "/api/v1/chat/completions";

/// The path of an embeddings request, under [`BASE_PATH`].
const EMBEDDINGS_PATH: &str = "/api/v1/embeddings";

/// The OpenRouter API prefix of the production default (`…/api/v1`).
const BASE_PATH: &str = "/api/v1";

/// Answer one chat completion.
fn chat(state: &Mutex<State>, request: &Request) -> ResponseTemplate {
    let body = match body(request) {
        Ok(body) => body,
        Err(error) => return bad_request(&error),
    };
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_MODEL)
        .to_owned();

    let mut state = state.lock().expect("the fake llm lock");
    state.chats.push(body.clone());
    let content = state.chat_replies.pop_front().unwrap_or_else(aspects_reply);

    fake::json(
        200,
        json!({
            "id": format!("chatcmpl-fake-{}", state.chats.len()),
            "object": "chat.completion",
            "model": model,
            "choices": [ {
                "index": 0,
                "message": { "role": "assistant", "content": content },
                "finish_reason": "stop",
            } ],
            "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 },
        }),
    )
}

/// Answer one embeddings request: `input` strings in, `EMBEDDING_DIM`-wide
/// vectors out, one per input, indexed as the API indexes them.
fn embeddings(state: &Mutex<State>, request: &Request) -> ResponseTemplate {
    let body = match body(request) {
        Ok(body) => body,
        Err(error) => return bad_request(&error),
    };
    let inputs: Vec<String> = match body.get("input") {
        Some(Value::String(single)) => vec![single.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| item.to_string())
            })
            .collect(),
        other => return bad_request(&format!("unsupported `input`: {other:?}")),
    };
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_MODEL)
        .to_owned();

    let mut state = state.lock().expect("the fake llm lock");
    state.embedded.extend(inputs.iter().cloned());
    let data: Vec<Value> = inputs
        .iter()
        .enumerate()
        .map(|(index, input)| {
            json!({
                "object": "embedding",
                "index": index,
                "embedding": vector_of(input),
            })
        })
        .collect();

    fake::json(
        200,
        json!({ "object": "list", "model": model, "data": data }),
    )
}

/// A deterministic unit-ish vector of `input`, so equal texts embed equally.
fn vector_of(input: &str) -> Vec<f32> {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in input.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (0..EMBEDDING_DIM)
        .map(|position| {
            let mixed = hash
                .wrapping_add(position as u64)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let unit = (mixed >> 40) as f32 / (1u64 << 24) as f32;
            unit * 2.0 - 1.0
        })
        .collect()
}

/// The reply of the aspect contract of `docs/spec/06-estimation.md` §1: the
/// seven keys, all non-empty, with `size_hint` and `uncertainty` inside their
/// enumerations.
fn aspects_reply() -> String {
    json!({
        "outcome": "the ticket is delivered and its tests pass",
        "work_type": "feature — the ticket asks for something that does not exist yet",
        "technical_scope": "one service, its database access and a page that shows the result",
        "complexity": "a few distinct steps, no external dependency beyond the existing stack",
        "domain": "internal tooling for a small team",
        "size_hint": "M",
        "uncertainty": "medium",
    })
    .to_string()
}

/// A 400 with a readable message: a request the fake cannot read is a bug in
/// the scenario, not an empty answer.
fn bad_request(message: &str) -> ResponseTemplate {
    fake::json(
        400,
        json!({ "error": { "message": format!("FakeLlm: {message}") } }),
    )
}
