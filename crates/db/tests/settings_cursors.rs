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
    assert_eq!(settings::all(&db).await.expect("all").len(), 2);
    assert_eq!(
        settings::get::<String>(&db, "ui.last_tab")
            .await
            .expect("get"),
        Some("triage".to_owned())
    );

    assert_eq!(
        settings::all(&db)
            .await
            .expect("all")
            .iter()
            .map(|row| row.key.as_str())
            .collect::<Vec<_>>(),
        vec!["schedule.params", "ui.last_tab"],
        "ordered by key"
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
async fn remove_setting() {
    let db = memory_db().await;
    settings::set(&db, "ui.last_tab", &"triage".to_owned())
        .await
        .expect("set");

    assert!(settings::remove(&db, "ui.last_tab").await.expect("remove"));
    assert!(
        !settings::remove(&db, "ui.last_tab")
            .await
            .expect("remove again")
    );
    assert_eq!(
        settings::get_raw(&db, "ui.last_tab").await.expect("get"),
        None
    );
}

#[tokio::test]
async fn cursor_lifecycle() {
    let db = memory_db().await;

    assert_eq!(cursors::get(&db, "local").await.expect("get"), None);

    let written = cursors::set(&db, "local", r#"{"2026-10-27.jsonl":128}"#, at(10))
        .await
        .expect("set");
    assert_eq!(written.source, "local");
    assert_eq!(written.updated_at, at(10));
    assert_eq!(
        cursors::get(&db, "local").await.expect("get"),
        Some(r#"{"2026-10-27.jsonl":128}"#.to_owned())
    );

    // Upsert advances the position without adding a row.
    cursors::set(&db, "local", r#"{"2026-10-27.jsonl":256}"#, at(20))
        .await
        .expect("advance");
    cursors::set(&db, "remote:laptop", "42", now())
        .await
        .expect("set remote");
    let all = cursors::all(&db).await.expect("all");
    assert_eq!(all.len(), 2);
    assert_eq!(
        all.iter()
            .map(|row| row.source.as_str())
            .collect::<Vec<_>>(),
        vec!["local", "remote:laptop"]
    );
    assert_eq!(all[0].position, r#"{"2026-10-27.jsonl":256}"#);
    assert_eq!(all[0].updated_at, at(20));

    assert!(cursors::remove(&db, "remote:laptop").await.expect("remove"));
    assert!(
        !cursors::remove(&db, "remote:laptop")
            .await
            .expect("remove again")
    );
    assert_eq!(cursors::all(&db).await.expect("all").len(), 1);
}
