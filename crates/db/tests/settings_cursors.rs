//! `setting` and `ingest_cursor` repositories.

mod common;

use autosched_db::Error;
use autosched_db::repo::{cursors, settings};
use autosched_db::testing::memory_db;
use common::{at, now};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ScheduleParams {
    strategy: String,
    alpha: f64,
    max_slice_hours: f64,
}

#[tokio::test]
async fn typed_settings_round_trip() {
    let db = memory_db().await;

    assert_eq!(
        settings::get::<String>(&db, "ui.last_tab")
            .await
            .expect("get"),
        None
    );
    settings::set(&db, "ui.last_tab", &"buckets".to_owned())
        .await
        .expect("set");
    assert_eq!(
        settings::get::<String>(&db, "ui.last_tab")
            .await
            .expect("get"),
        Some("buckets".to_owned())
    );

    // Values are JSON, so the shape is preserved.
    assert_eq!(
        settings::get_raw(&db, "ui.last_tab").await.expect("raw"),
        Some("\"buckets\"".to_owned())
    );

    let params = ScheduleParams {
        strategy: "deadline-first".to_owned(),
        alpha: 0.8,
        max_slice_hours: 4.0,
    };
    settings::set(&db, "schedule.params", &params)
        .await
        .expect("set");
    assert_eq!(
        settings::get::<ScheduleParams>(&db, "schedule.params")
            .await
            .expect("get"),
        Some(params)
    );

    // Overwriting keeps a single row.
    settings::set(&db, "ui.last_tab", &"triage".to_owned())
        .await
        .expect("overwrite");
    assert_eq!(
        settings::get::<String>(&db, "ui.last_tab")
            .await
            .expect("get"),
        Some("triage".to_owned())
    );
    assert!(
        settings::get_raw(&db, "schedule.params")
            .await
            .expect("get raw")
            .is_some_and(|json| json.contains("deadline-first")),
        "the other keys are untouched"
    );
}

#[tokio::test]
async fn malformed_json_is_reported() {
    let db = memory_db().await;

    let error = settings::set_raw(&db, "broken", "{not json")
        .await
        .expect_err("invalid json on write");
    assert!(matches!(error, Error::Json(_)));

    // A value stored with another shape fails on the way out, typed.
    settings::set(&db, "ui.expanded_buckets", &vec![1, 2, 3])
        .await
        .expect("set");
    let error = settings::get::<String>(&db, "ui.expanded_buckets")
        .await
        .expect_err("shape mismatch");
    assert!(matches!(error, Error::Json(_)));

    // The triage hint is stored as plain JSON, too.
    settings::set_raw(&db, "linear.last_sync", "\"2026-10-27T10:00:00Z\"")
        .await
        .expect("set raw");
    assert_eq!(
        settings::get::<String>(&db, "linear.last_sync")
            .await
            .expect("get"),
        Some("2026-10-27T10:00:00Z".to_owned())
    );
}

#[tokio::test]
async fn cursor_lifecycle() {
    let db = memory_db().await;

    assert_eq!(cursors::get(&db, "local").await.expect("get"), None);

    cursors::set(&db, "local", r#"{"2026-10-27.jsonl":128}"#, at(10))
        .await
        .expect("set");
    assert_eq!(
        cursors::get(&db, "local").await.expect("get"),
        Some(r#"{"2026-10-27.jsonl":128}"#.to_owned())
    );

    // Upsert advances the position without adding a row.
    cursors::set(&db, "local", r#"{"2026-10-27.jsonl":256}"#, at(20))
        .await
        .expect("advance");
    assert_eq!(
        cursors::get(&db, "local").await.expect("get"),
        Some(r#"{"2026-10-27.jsonl":256}"#.to_owned())
    );
    assert_eq!(
        common::raw(&db, "SELECT updated_at FROM ingest_cursor")
            .await
            .first()
            .expect("one row")
            .try_get::<String>("", "updated_at")
            .expect("updated_at"),
        "1970-01-01T00:00:20+00:00"
    );
    assert_eq!(
        common::raw(&db, "SELECT COUNT(*) AS n FROM ingest_cursor")
            .await
            .first()
            .expect("one row")
            .try_get::<i64>("", "n")
            .expect("count"),
        1,
        "the cursor is keyed by source"
    );

    cursors::set(&db, "remote:laptop", "42", now())
        .await
        .expect("set remote");
    assert_eq!(
        cursors::get(&db, "remote:laptop").await.expect("get"),
        Some("42".to_owned())
    );
}
