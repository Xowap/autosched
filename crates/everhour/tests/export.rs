//! The export calls of the Everhour client against a local mock server
//! (`docs/spec/11-everhour-export.md` §2, §4): the time records of a range, the
//! task lookup, the search fallback and posting time.

use autosched_everhour::EverhourClient;
use chrono::NaiveDate;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("a valid date")
}

/// One time record, as Everhour sends it.
fn record(id: u64, seconds: u64, day: &str, task: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "time": seconds,
        "date": day,
        "task": {"id": task, "name": "Task"},
    })
}

#[tokio::test]
async fn the_time_records_of_a_range_are_asked_for_with_its_bounds() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/42/time"))
        .and(header("X-Api-Key", "ev_key"))
        .and(query_param("from", "2026-10-19"))
        .and(query_param("to", "2026-10-25"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            record(1, 3600, "2026-10-20", "li:abc"),
            record(2, 1800, "2026-10-21", "li:def"),
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key").expect("client");
    let records = client
        .time_records("42", date(2026, 10, 19), date(2026, 10, 25))
        .await
        .expect("the records");

    assert_eq!(records.len(), 2);
    assert_eq!(records[0].date, date(2026, 10, 20));
    assert_eq!(records[0].time, 3600);
    assert_eq!(records[0].task.as_deref(), Some("li:abc"));
}

/// A full page is followed by the next one; a short page ends the range
/// (spec 11 §2: Everhour answers a bare array with no total).
#[tokio::test]
async fn a_full_page_is_followed_by_the_next_one() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/42/time"))
        .and(query_param("page", "1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                (1..=1000)
                    .map(|index| record(index, 60, "2026-10-20", "li:abc"))
                    .collect::<Vec<_>>(),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/users/42/time"))
        .and(query_param("page", "2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([record(
                1001,
                120,
                "2026-10-21",
                "li:def"
            )])),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key").expect("client");
    let records = client
        .time_records("42", date(2026, 10, 20), date(2026, 10, 21))
        .await
        .expect("both pages");

    assert_eq!(records.len(), 1001);
    assert_eq!(records[1000].date, date(2026, 10, 21));
}

/// A range longer than Everhour's own 31-day cap is read as several requests,
/// one per window, so no time is missed at the join.
#[tokio::test]
async fn a_long_range_is_read_in_windows() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/42/time"))
        .and(query_param("from", "2026-10-01"))
        .and(query_param("to", "2026-10-31"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([record(
                1,
                60,
                "2026-10-15",
                "li:abc"
            )])),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/users/42/time"))
        .and(query_param("from", "2026-11-01"))
        .and(query_param("to", "2026-11-05"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([record(
                2,
                120,
                "2026-11-02",
                "li:def"
            )])),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key").expect("client");
    let records = client
        .time_records("42", date(2026, 10, 1), date(2026, 11, 5))
        .await
        .expect("both windows");

    assert_eq!(records.len(), 2);
    assert_eq!(records[1].date, date(2026, 11, 2));
}

#[tokio::test]
async fn a_task_is_read_by_id_and_a_missing_one_is_not_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tasks/li:abc"))
        .and(header("X-Api-Key", "ev_key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "li:abc",
            "name": "Seminal",
            "number": "KFF-129",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tasks/li:nope"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(serde_json::json!({"message": "Task not found"})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key").expect("client");
    let task = client
        .task("li:abc")
        .await
        .expect("the task")
        .expect("found");
    assert_eq!(task.number.as_deref(), Some("KFF-129"));
    assert_eq!(client.task("li:nope").await.expect("no error"), None);
}

#[tokio::test]
async fn the_search_fallback_asks_for_closed_tasks_too() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tasks/search"))
        .and(query_param("query", "KFF-129"))
        .and(query_param("searchInClosed", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "li:abc", "name": "Seminal", "number": "KFF-129"},
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key").expect("client");
    let tasks = client.search_tasks("KFF-129").await.expect("the search");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, "li:abc");
}

#[tokio::test]
async fn posting_time_sends_the_task_the_date_the_seconds_the_user_and_the_comment() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/time"))
        .and(header("X-Api-Key", "ev_key"))
        .and(body_json(serde_json::json!({
            "task": "li:abc",
            "date": "2026-10-20",
            "time": 3600,
            "user": "42",
            "comment": "autosched: KFF-129",
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(record(
            7,
            3600,
            "2026-10-20",
            "li:abc",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key").expect("client");
    let posted = client
        .add_time(
            "42",
            "li:abc",
            date(2026, 10, 20),
            3600,
            "autosched: KFF-129",
        )
        .await
        .expect("the post");

    assert_eq!(posted.time, 3600);
    assert_eq!(posted.task.as_deref(), Some("li:abc"));
}

#[tokio::test]
async fn a_search_query_is_percent_encoded() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tasks/search"))
        .and(query_param("query", "KFF 129 / rémy"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(1)
        .mount(&server)
        .await;

    let client = EverhourClient::new(server.uri(), "ev_key").expect("client");
    assert!(
        client
            .search_tasks("KFF 129 / rémy")
            .await
            .expect("asked")
            .is_empty()
    );
}
