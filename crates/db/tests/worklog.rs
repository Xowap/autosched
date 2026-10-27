//! `work_event` / `work_interval` repositories: idempotent ingestion and
//! interval replacement.

mod common;

use autosched_db::repo::worklog;
use autosched_db::testing::memory_db;
use common::{at, interval, now, work_event};

#[tokio::test]
async fn inserting_events_is_idempotent() {
    let db = memory_db().await;
    let events = vec![
        work_event("zbook:a", "marker", at(10)),
        work_event("zbook:b", "activity", at(11)),
        work_event("laptop:a", "marker", at(12)),
    ];

    assert_eq!(
        worklog::insert_events(&db, &events).await.expect("insert"),
        3
    );
    // The same file read twice (or two machines sending the same event) must
    // not duplicate anything.
    assert_eq!(
        worklog::insert_events(&db, &events)
            .await
            .expect("re-insert"),
        0
    );
    assert_eq!(worklog::event_count(&db).await.expect("count"), 3);

    let stored = worklog::events(&db).await.expect("events");
    assert_eq!(
        stored
            .iter()
            .map(|event| event.id.as_str())
            .collect::<Vec<_>>(),
        vec!["zbook:a", "zbook:b", "laptop:a"]
    );
    assert_eq!(stored[0].kind, "marker");
    assert_eq!(stored[0].source.as_deref(), Some("linear_tool"));
    assert_eq!(stored[1].role.as_deref(), Some("user"));
    assert_eq!(stored[1].confidence, None);
    assert!(stored[0].payload_json.contains("\"id\":\"zbook:a\""));
}

#[tokio::test]
async fn insert_events_handles_empty_and_large_batches() {
    let db = memory_db().await;
    assert_eq!(worklog::insert_events(&db, &[]).await.expect("empty"), 0);

    let events: Vec<_> = (0..120)
        .map(|i| work_event(&format!("zbook:{i}"), "activity", at(i)))
        .collect();
    assert_eq!(
        worklog::insert_events(&db, &events).await.expect("batch"),
        120
    );
    assert_eq!(worklog::event_count(&db).await.expect("count"), 120);
}

#[tokio::test]
async fn events_since_filters_by_timestamp() {
    let db = memory_db().await;
    worklog::insert_events(
        &db,
        &[
            work_event("zbook:a", "marker", at(10)),
            work_event("zbook:b", "marker", at(20)),
            work_event("zbook:c", "marker", at(30)),
        ],
    )
    .await
    .expect("insert");

    let since = worklog::events_since(&db, at(20)).await.expect("since");
    assert_eq!(
        since
            .iter()
            .map(|event| event.id.as_str())
            .collect::<Vec<_>>(),
        vec!["zbook:b", "zbook:c"]
    );
}

#[tokio::test]
async fn replace_intervals_swaps_the_whole_table_in_one_transaction() {
    let db = memory_db().await;

    let (deleted, inserted) = worklog::replace_intervals(
        &db,
        &[
            interval("KFF-1", at(0), at(600)),
            interval("KFF-2", at(1200), at(1800)),
        ],
    )
    .await
    .expect("first replace");
    assert_eq!((deleted, inserted), (0, 2));
    assert_eq!(worklog::intervals(&db).await.expect("intervals").len(), 2);

    let (deleted, inserted) = worklog::replace_intervals(&db, &[interval("KFF-1", at(0), at(900))])
        .await
        .expect("second replace");
    assert_eq!((deleted, inserted), (2, 1));

    let intervals = worklog::intervals(&db).await.expect("intervals");
    assert_eq!(intervals.len(), 1);
    assert_eq!(intervals[0].ticket, "KFF-1");
    assert_eq!(intervals[0].end, at(900));
    assert_eq!(intervals[0].machine, "zbook");
    assert!(intervals[0].id > 0, "ids are assigned by the database");
    assert_eq!(intervals[0].computed_at, now());
}

#[tokio::test]
async fn replace_intervals_can_empty_the_table() {
    let db = memory_db().await;
    worklog::replace_intervals(&db, &[interval("KFF-1", at(0), at(60))])
        .await
        .expect("insert");
    let (deleted, inserted) = worklog::replace_intervals(&db, &[]).await.expect("clear");
    assert_eq!((deleted, inserted), (1, 0));
    assert!(worklog::intervals(&db).await.expect("intervals").is_empty());
}

#[tokio::test]
async fn interval_queries() {
    let db = memory_db().await;
    worklog::replace_intervals(
        &db,
        &[
            interval("KFF-1", at(0), at(600)),
            interval("KFF-2", at(1200), at(1800)),
            interval("KFF-1", at(9000), at(9600)),
        ],
    )
    .await
    .expect("intervals");

    let all = worklog::intervals(&db).await.expect("all");
    assert_eq!(
        all.iter().map(|row| row.start).collect::<Vec<_>>(),
        vec![at(0), at(1200), at(9000)],
        "ordered by start"
    );

    let kff1 = worklog::intervals_for_ticket(&db, "KFF-1")
        .await
        .expect("by ticket");
    assert_eq!(kff1.len(), 2);
    assert!(
        worklog::intervals_for_ticket(&db, "GAZ-1")
            .await
            .expect("by ticket")
            .is_empty()
    );

    // Overlap with [1000, 2000).
    let overlapping = worklog::intervals_between(&db, at(1000), at(2000))
        .await
        .expect("between");
    assert_eq!(
        overlapping
            .iter()
            .map(|row| row.ticket.as_str())
            .collect::<Vec<_>>(),
        vec!["KFF-2"]
    );
    // An interval ending exactly at `from` does not overlap.
    let touching = worklog::intervals_between(&db, at(600), at(1200))
        .await
        .expect("between");
    assert!(touching.is_empty());
}

#[tokio::test]
async fn events_and_intervals_survive_a_reopen() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("autosched.db");

    let db = autosched_db::connect(&path).await.expect("connect");
    worklog::insert_events(&db, &[work_event("zbook:a", "marker", at(10))])
        .await
        .expect("insert");
    worklog::replace_intervals(&db, &[interval("KFF-1", at(0), at(60))])
        .await
        .expect("intervals");
    drop(db);

    let db = autosched_db::connect(&path).await.expect("reconnect");
    assert_eq!(worklog::event_count(&db).await.expect("count"), 1);
    assert_eq!(worklog::intervals(&db).await.expect("intervals").len(), 1);
}
