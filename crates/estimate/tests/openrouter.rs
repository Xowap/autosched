//! The OpenRouter transport against `wiremock` (docs/spec/06-estimation.md
//! §1, §2): the chat body and its `json_object` response format, the
//! embeddings batch, the retry of an invalid reply, and the backoff on `429`
//! and `5xx`. No test ever talks to the real OpenRouter.

mod common;

use std::time::Duration;

use autosched_estimate::{
    AspectExtractor, Aspects, ChatMessage, Embedder, Error, OpenRouterClient, OpenRouterEmbedder,
    OpenRouterExtractor, SizeHint, Uncertainty,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const API_KEY: &str = "or_test_key";

fn client(server: &MockServer) -> OpenRouterClient {
    OpenRouterClient::new(server.uri(), API_KEY)
        .expect("client")
        .with_backoff(Duration::from_millis(1), Duration::from_millis(5))
}

fn content(identifier: &str, title: &str) -> autosched_estimate::IssueContent {
    autosched_estimate::IssueContent {
        issue_id: format!("id-{identifier}"),
        identifier: identifier.to_owned(),
        title: title.to_owned(),
        description: Some("The CSV export is broken for large tenants.".to_owned()),
        labels: vec!["bug".to_owned()],
        team_key: "KFF".to_owned(),
        project_name: Some("Portal".to_owned()),
        parent_title: None,
        children_titles: vec!["Part one".to_owned()],
        linear_estimate: Some(3.0),
    }
}

fn aspects_json() -> Value {
    json!({
        "outcome": "The export button downloads a CSV again.",
        "work_type": "bugfix - the report is broken",
        "technical_scope": "Django REST API, PostgreSQL",
        "complexity": "two steps, no unknowns",
        "domain": "logistics portal",
        "size_hint": "S",
        "uncertainty": "low"
    })
}

fn chat_response(text: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "gen-1",
        "object": "chat.completion",
        "model": "deepseek/deepseek-v4.1-flash",
        "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": text } }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14 }
    }))
}

fn embeddings_response(inputs: usize) -> ResponseTemplate {
    let data: Vec<Value> = (0..inputs)
        .map(|index| {
            json!({
                "object": "embedding",
                "index": index,
                "embedding": [1.0 + index as f64, 0.0, 0.0, 0.0],
            })
        })
        .collect();
    ResponseTemplate::new(200).set_body_json(json!({
        "object": "list",
        "model": "qwen/qwen3-embedding-8b",
        "data": data,
    }))
}

#[tokio::test]
async fn chat_sends_the_documented_body_and_reads_the_reply() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("authorization", format!("Bearer {API_KEY}")))
        .and(header("content-type", "application/json"))
        .and(body_partial_json(json!({
            "model": "deepseek/deepseek-v4.1-flash",
            "temperature": 0,
            "response_format": { "type": "json_object" },
        })))
        .and(body_partial_json(json!({
            "messages": [
                { "role": "system", "content": autosched_estimate::IssueContent::system_prompt() },
                { "role": "user" },
            ]
        })))
        .respond_with(chat_response(&aspects_json().to_string()))
        .expect(1)
        .mount(&server)
        .await;

    let extractor = OpenRouterExtractor::new(client(&server), "deepseek/deepseek-v4.1-flash");
    let aspects = extractor
        .extract(&content("KFF-129", "Fix the export"))
        .await
        .expect("extract");
    assert_eq!(aspects.size_hint, SizeHint::S);
    assert_eq!(aspects.uncertainty, Uncertainty::Low);
    assert!(aspects.technical_scope.contains("Django"));
}

#[tokio::test]
async fn chat_retries_once_when_the_reply_is_not_the_contract() {
    let server = MockServer::start().await;
    // First answer: valid JSON, wrong shape. Second answer: the real thing.
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(chat_response(r#"{"outcome": "only one key"}"#))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(json!({
            "messages": [
                { "role": "system", "content": autosched_estimate::IssueContent::system_prompt() },
                { "role": "user" },
                { "role": "assistant", "content": r#"{"outcome": "only one key"}"# },
                { "role": "user" },
            ]
        })))
        .respond_with(chat_response(&aspects_json().to_string()))
        .expect(1)
        .mount(&server)
        .await;

    let extractor = OpenRouterExtractor::new(client(&server), "chat-model");
    let aspects = extractor
        .extract(&content("KFF-129", "Fix the export"))
        .await
        .expect("the retry answers");
    assert_eq!(aspects.size_hint, SizeHint::S);
}

#[tokio::test]
async fn chat_gives_up_after_one_retry_and_the_issue_is_skipped() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(chat_response("I cannot answer that."))
        .expect(2)
        .mount(&server)
        .await;

    let extractor = OpenRouterExtractor::new(client(&server), "chat-model");
    let error = extractor
        .extract(&content("KFF-129", "Fix the export"))
        .await
        .expect_err("two invalid replies are a failure");
    assert!(matches!(error, Error::Aspects { .. }), "{error}");
    // The mock asserts two requests were made: the first try and the retry.
}

#[tokio::test]
async fn chat_reports_a_reply_without_content() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{ "message": { "role": "assistant", "content": null } }]
        })))
        .mount(&server)
        .await;

    let extractor = OpenRouterExtractor::new(client(&server), "chat-model");
    let error = extractor
        .extract(&content("KFF-129", "Fix"))
        .await
        .expect_err("no content");
    assert!(matches!(error, Error::EmptyCompletion), "{error}");
}

#[tokio::test]
async fn embeddings_send_a_batch_and_keep_the_input_order() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .and(header("authorization", format!("Bearer {API_KEY}")))
        .and(body_partial_json(json!({
            "model": "qwen/qwen3-embedding-8b",
            "input": ["one", "two", "three"],
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "model": "qwen/qwen3-embedding-8b",
            "data": [
                { "object": "embedding", "index": 2, "embedding": [3.0, 0.0] },
                { "object": "embedding", "index": 0, "embedding": [1.0, 0.0] },
                { "object": "embedding", "index": 1, "embedding": [0.0, 2.0] },
            ],
        })))
        .expect(1)
        .mount(&server)
        .await;

    let embedder = OpenRouterEmbedder::new(client(&server), "qwen/qwen3-embedding-8b");
    let vectors = embedder
        .embed(&["one".to_owned(), "two".to_owned(), "three".to_owned()])
        .await
        .expect("embed");
    assert_eq!(vectors.len(), 3);
    assert!((vectors[0][0] - 1.0).abs() < 1e-6, "index 0 comes first");
    assert!((vectors[1][1] - 1.0).abs() < 1e-6);
    assert!((vectors[2][0] - 1.0).abs() < 1e-6);
    for vector in &vectors {
        let norm: f32 = vector.iter().map(|value| value * value).sum();
        assert!((norm - 1.0).abs() < 1e-5, "L2-normalized (spec 06 §2)");
    }
}

#[tokio::test]
async fn embeddings_refuse_a_batch_over_the_limit() {
    let server = MockServer::start().await;
    // No mock: the request must never be sent.
    let embedder = OpenRouterEmbedder::new(client(&server), "model");
    let inputs = vec!["text".to_owned(); 65];
    let error = embedder.embed(&inputs).await.expect_err("too many inputs");
    assert!(matches!(error, Error::BatchTooLarge { .. }), "{error}");
}

#[tokio::test]
async fn embeddings_report_a_count_mismatch() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .respond_with(embeddings_response(1))
        .mount(&server)
        .await;

    let embedder = OpenRouterEmbedder::new(client(&server), "model");
    let error = embedder
        .embed(&["one".to_owned(), "two".to_owned()])
        .await
        .expect_err("one vector for two inputs");
    assert!(matches!(error, Error::EmbeddingCount { .. }), "{error}");
}

#[tokio::test]
async fn embeddings_report_a_malformed_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;

    let embedder = OpenRouterEmbedder::new(client(&server), "model");
    let error = embedder
        .embed(&["one".to_owned()])
        .await
        .expect_err("not JSON");
    assert!(matches!(error, Error::EmbeddingsDecode { .. }), "{error}");
}

#[tokio::test]
async fn rate_limits_are_retried_with_backoff() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(429).set_body_string("slow down"))
        .up_to_n_times(2)
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(chat_response(&aspects_json().to_string()))
        .expect(1)
        .mount(&server)
        .await;

    let extractor = OpenRouterExtractor::new(client(&server), "chat-model");
    let aspects = extractor
        .extract(&content("KFF-129", "Fix"))
        .await
        .expect("the third attempt works");
    assert_eq!(aspects.size_hint, SizeHint::S);
}

#[tokio::test]
async fn server_errors_are_retried_and_then_reported() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(503).set_body_string("unavailable"))
        .expect(5)
        .mount(&server)
        .await;

    let extractor = OpenRouterExtractor::new(client(&server), "chat-model");
    let error = extractor
        .extract(&content("KFF-129", "Fix"))
        .await
        .expect_err("five attempts are not enough");
    match error {
        Error::Status {
            endpoint, status, ..
        } => {
            assert_eq!(endpoint, "chat");
            assert_eq!(status, 503);
        }
        other => panic!("expected a status error, got {other}"),
    }
}

#[tokio::test]
async fn client_errors_are_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_string("bad key"))
        .expect(1)
        .mount(&server)
        .await;

    let extractor = OpenRouterExtractor::new(client(&server), "chat-model");
    let error = extractor
        .extract(&content("KFF-129", "Fix"))
        .await
        .expect_err("a 401 is final");
    assert!(
        matches!(error, Error::Status { status: 401, .. }),
        "{error}"
    );
}

#[tokio::test]
async fn chat_messages_map_to_the_api_roles() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(chat_response(&aspects_json().to_string()))
        .expect(1)
        .mount(&server)
        .await;

    let client = client(&server);
    let reply = client
        .chat(
            "chat-model",
            &[
                ChatMessage::System("be terse".to_owned()),
                ChatMessage::User("hello".to_owned()),
            ],
        )
        .await
        .expect("chat");
    assert!(reply.contains("outcome"));
    let aspects = Aspects::parse_json("KFF-1", &reply).expect("the reply is the contract");
    assert_eq!(aspects.size_hint, SizeHint::S);
}
