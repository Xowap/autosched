//! Shared helpers for the `autosched-linear` integration tests.
//!
//! Every test talks to a `wiremock` server that replays the recorded
//! responses of `tests/fixtures/*.json` (spec 02 §Testability), with a
//! millisecond backoff so the rate-limit tests never wait for real seconds.

use std::time::Duration;

use autosched_db::repo;
use autosched_db::testing::memory_db;
use autosched_linear::{LinearClient, SyncMode, SyncReport, sync};
use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Path the client appends to the mock server's base URL.
pub const GRAPHQL_PATH: &str = "/graphql";

/// API key handed to the client; never a real one.
pub const API_KEY: &str = "lin_api_test_key";

// Linear UUIDs of the recorded workspace.
pub const ME: &str = "00000000-0000-4000-8000-000000000001";
pub const A: &str = "11111111-0000-4000-8000-000000000001";
pub const P: &str = "22222222-0000-4000-8000-000000000001";
pub const GP: &str = "33333333-0000-4000-8000-000000000001";
pub const C: &str = "44444444-0000-4000-8000-000000000001";
pub const GC: &str = "55555555-0000-4000-8000-000000000001";
pub const B: &str = "66666666-0000-4000-8000-000000000001";
pub const OTHER: &str = "99999999-0000-4000-8000-000000000001";
pub const N: &str = "bbbbbbbb-0000-4000-8000-000000000001";
pub const C1: &str = "cccccccc-0000-4000-8000-000000000001";
pub const C2: &str = "dddddddd-0000-4000-8000-000000000001";
pub const X: &str = "eeeeeeee-0000-4000-8000-000000000001";
/// UUID of the workspace the recorded viewer belongs to.
pub const WORKSPACE: &str = "aaaaaaaa-0000-4000-8000-000000000001";

/// `now` of every test: 2027-01-15T08:00:00Z.
pub const NOW: i64 = 1_800_000_000;

/// A fresh mock server.
pub async fn server() -> MockServer {
    MockServer::start().await
}

/// A client pointed at `server`, with a millisecond backoff.
pub fn client(server: &MockServer) -> LinearClient {
    LinearClient::new(format!("{}{GRAPHQL_PATH}", server.uri()), API_KEY)
        .expect("linear client")
        .with_backoff(Duration::from_millis(1), Duration::from_millis(5))
}

/// The id of the Linear account every test syncs: `db()` creates it, so the
/// per-account cursors, viewer and unknown identifiers (spec 13) have a row to
/// belong to.
pub const ACCOUNT: i32 = 1;

/// A migrated in-memory database with one Linear account.
pub async fn db() -> DatabaseConnection {
    let db = memory_db().await;
    let account = repo::accounts::create_linear(
        &db,
        "recorded workspace",
        "https://api.linear.app/graphql",
        now(),
    )
    .await
    .expect("the account is created");
    assert_eq!(account.id, ACCOUNT, "the first account is the test account");
    db
}

/// A recorded response, parsed.
pub fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    serde_json::from_str(&raw).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// A fixed UTC instant.
pub fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(seconds, 0).expect("valid timestamp")
}

/// The `now` every test syncs with.
pub fn now() -> DateTime<Utc> {
    at(NOW)
}

/// An RFC3339 instant, as the tests read it from the fixtures.
pub fn instant(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .unwrap_or_else(|error| panic!("{value}: {error}"))
        .with_timezone(&Utc)
}

/// The filter of a full (cursor-less) `mine` query.
pub fn full_filter() -> Value {
    json!({
        "or": [
            { "assignee": { "isMe": { "eq": true } } },
            { "creator": { "isMe": { "eq": true } } },
        ]
    })
}

/// Answer exactly one request whose GraphQL `variables` include `variables`
/// with `body`; the mock panic-checks the expectation when the server drops.
pub async fn mount_graphql(server: &MockServer, variables: Value, body: Value) {
    Mock::given(method("POST"))
        .and(path(GRAPHQL_PATH))
        .and(body_partial_json(json!({ "variables": variables })))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .expect(1)
        .mount(server)
        .await;
}

/// The `variables` of every GraphQL request the server received.
pub async fn received_variables(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .expect("requests are recorded")
        .iter()
        .map(|request| request.body_json::<Value>().expect("a graphql body")["variables"].clone())
        .collect()
}

/// The `Authorization` header of every request the server received.
pub async fn authorizations(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("requests are recorded")
        .iter()
        .map(|request| {
            request
                .headers
                .get("authorization")
                .expect("every GraphQL request is authenticated")
                .to_str()
                .expect("an ASCII header value")
                .to_owned()
        })
        .collect()
}

/// Sync one "mine" page (the fixture's `pageInfo` is forced to a single page)
/// against a fresh server and database.
///
/// The viewer query and the workflow states of the page's team are answered for
/// you; there is no closure, so a page whose issues have neighbours would need
/// more mocks.
pub async fn sync_one_mine_page(page: Value) -> Result<SyncReport, autosched_linear::Error> {
    let mut page = page;
    page["data"]["issues"]["pageInfo"]["hasNextPage"] = json!(false);

    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(&server, json!({ "after": null }), page).await;
    mount_team_states(&server, &[TEAM]).await;

    let db = db().await;
    sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now()).await
}

/// The team of the recorded workspace: the fixtures' team UUID and key.
pub const TEAM: &str = "team-KFF";
/// The team key of the recorded workspace.
pub const TEAM_KEY: &str = "KFF";

/// Answer the workflow-states query of every team of `teams` (spec 02
/// §Mutations): the sync asks each team it saw once.
///
/// The mock matches any number of requests, so a test that never syncs a team
/// does not have to mount it.
pub async fn mount_team_states(server: &MockServer, teams: &[&str]) {
    for team in teams {
        Mock::given(method("POST"))
            .and(path(GRAPHQL_PATH))
            .and(body_partial_json(json!({ "variables": { "id": team } })))
            .respond_with(ResponseTemplate::new(200).set_body_json(team_states_fixture(team)))
            .mount(server)
            .await;
    }
}

/// The `issueUpdate` payload of `docs/spec/02-linear-sync.md` §Mutations: the
/// issue as Linear answers it after the write.
pub fn issue_update(issue: Value, success: bool) -> Value {
    json!({ "data": { "issueUpdate": { "success": success, "issue": issue } } })
}

/// The workflow states of `team_id`, as Linear answers `team(id:)`: the
/// states of one team of the recorded workspace, including the *two* completed
/// ones a "Mark done" menu has to offer (spec 02 §Mutations).
pub fn team_states_fixture(team_id: &str) -> Value {
    json!({ "data": { "team": {
        "id": team_id,
        "key": TEAM_KEY,
        "name": "Kerfufoo",
        "states": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [
            { "id": "state-triage", "name": "Triage", "type": "triage", "position": 0.0 },
            { "id": "state-todo", "name": "Todo", "type": "unstarted", "position": 1.0 },
            { "id": "state-in-progress", "name": "In Progress", "type": "started", "position": 2.0 },
            { "id": "state-done", "name": "Done", "type": "completed", "position": 3.0 },
            { "id": "state-in-production", "name": "In Production", "type": "completed", "position": 4.0 },
            { "id": "state-canceled", "name": "Canceled", "type": "canceled", "position": 5.0 }
        ] }
    } } })
}
