//! The Everhour client against a local mock server
//! (`docs/spec/11-everhour-export.md` §2, spec 12 §2 "Test connection").

use autosched_everhour::{Error, EverhourClient};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn the_user_endpoint_authenticates_with_the_api_key_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/me"))
        .and(header("X-Api-Key", "ev_key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 42,
            "name": "Rémy",
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key").expect("client");
    let user = client.user().await.expect("the user");
    assert_eq!(user.id, "42");
    assert_eq!(user.name, "Rémy");
}

#[tokio::test]
async fn a_rejected_key_is_the_message_everhour_sent() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/me"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(serde_json::json!({"message": "Invalid API key"})),
        )
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "wrong").expect("client");
    let error = client.user().await.expect_err("unauthorized");
    assert!(
        matches!(error, Error::Status { status: 401, ref message } if message == "Invalid API key"),
        "error was {error:?}"
    );
}

#[tokio::test]
async fn a_rate_limited_request_waits_and_tries_again() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/me"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "0")
                .set_body_json(serde_json::json!({"message": "Too many requests"})),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "7"})))
        .expect(1)
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key").expect("client");
    let user = client.user().await.expect("the second attempt succeeds");
    assert_eq!(user.id, "7");
}

#[tokio::test]
async fn a_rate_limit_that_never_clears_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/me"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "0")
                .set_body_string("slow down"),
        )
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key")
        .expect("client")
        .with_max_attempts(2);
    let error = client.user().await.expect_err("still rate limited");
    assert!(
        matches!(error, Error::Status { status: 429, ref message } if message == "slow down"),
        "error was {error:?}"
    );
}
