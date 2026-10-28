//! The fakes of `docs/spec/10-e2e.md`: the only things a scenario is allowed to
//! fake.
//!
//! Each fake is a **local HTTP server** the real client code talks to through
//! its normal settings (`base_url`) — never a stub of an Autosched trait, so
//! the wire format, the headers and the retry logic of the real clients are
//! exercised. The servers are real HTTP servers: a request no handler matches
//! is answered with 404, and a document a fake does not implement comes back as
//! a GraphQL error, so a scenario can never pass against a fake that quietly
//! ignored what it was asked.

pub mod everhour;
pub mod linear;
pub mod llm;

use serde_json::Value;
use wiremock::matchers::{method, path as path_matcher};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// Mount `handler` for the `method_name` requests to `path` (`None`: any
/// path), so a fixture whose endpoint the client composes itself (an Everhour
/// account's `/users/{id}/time`) can answer it.
pub(crate) fn mount(
    runtime: &tokio::runtime::Runtime,
    server: &MockServer,
    method_name: &'static str,
    path: Option<&str>,
    handler: impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static,
) {
    runtime.block_on(async move {
        let mock = match path {
            Some(path) => Mock::given(method(method_name))
                .and(path_matcher(path.to_owned()))
                .respond_with(handler),
            None => Mock::given(method(method_name)).respond_with(handler),
        };
        mock.mount(server).await;
    });
}

/// A JSON response with `status`.
pub(crate) fn json(status: u16, body: Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(body)
}

/// A `text/event-stream` response: what OpenCode's OpenAI-compatible runtime
/// expects when it asks for a streamed completion (`docs/spec/10-e2e.md`).
pub(crate) fn stream(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

/// A fresh mock server on the fixture's runtime.
pub(crate) fn server(runtime: &tokio::runtime::Runtime) -> MockServer {
    runtime.block_on(MockServer::start())
}

/// The JSON body of a request, failing loudly when it is not JSON at all.
pub(crate) fn body(request: &Request) -> Result<Value, String> {
    serde_json::from_slice::<Value>(&request.body)
        .map_err(|error| format!("the request body is not JSON ({error})"))
}
