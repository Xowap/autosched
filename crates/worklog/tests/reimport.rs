//! Re-import: replacing what a report tree produced, so a new detector applies
//! to history that was already ingested (spec 05 §4, §5).

mod common;

use std::path::{Path, PathBuf};

use autosched_db::repo;
use autosched_worklog::{LOCAL_SOURCE, covered_sessions, forget_reports, ingest_local};
use tempfile::TempDir;

use common::{activity, at, issue, jsonl, marker, memory_db, now, write_file};

fn root(dir: &TempDir) -> PathBuf {
    dir.path().join("work-reports").join("zbook")
}

fn backfill_file(root: &Path) -> PathBuf {
    root.join("backfill/2026-10-20.jsonl")
}

/// The events of `2026-10-20` an older detector wrote: a work marker on
/// `KFF-129` **and** the management marker (`linear_tool` of a `save_issue`
/// call) that the current detector no longer produces, on a second ticket.
fn old_detector_report() -> String {
    jsonl(&[
        marker(
            "m1",
            "ses_1",
            "2026-10-20T09:00:00Z",
            "KFF-129",
            "user_intent",
            0.85,
            "msg1",
        ),
        marker(
            "m2",
            "ses_1",
            "2026-10-20T09:01:00Z",
            "GAZ-286",
            "linear_tool",
            0.9,
            "msg2",
        ),
        activity("a1", "ses_1", "2026-10-20T09:02:00Z", "assistant", "msg2"),
    ])
}

/// What the current detector writes for the same session: the management one is
/// gone and a `commit` marker appeared on the real ticket.
fn new_detector_report() -> String {
    jsonl(&[
        marker(
            "m1",
            "ses_1",
            "2026-10-20T09:00:00Z",
            "KFF-129",
            "user_intent",
            0.85,
            "msg1",
        ),
        marker(
            "m3",
            "ses_1",
            "2026-10-20T09:02:00Z",
            "KFF-129",
            "commit",
            0.7,
            "msg2",
        ),
        activity("a1", "ses_1", "2026-10-20T09:02:00Z", "assistant", "msg2"),
    ])
}

async fn ingested_tickets(db: &sea_orm::DatabaseConnection) -> Vec<String> {
    let mut tickets: Vec<String> = repo::worklog::events(db)
        .await
        .expect("events")
        .into_iter()
        .filter_map(|event| event.ticket)
        .collect();
    tickets.sort();
    tickets.dedup();
    tickets
}

#[tokio::test]
async fn covered_sessions_reads_the_sessions_of_the_tree() {
    let dir = TempDir::new().expect("temp dir");
    let root = root(&dir);
    write_file(
        &backfill_file(&root),
        &old_detector_report(),
        at("2026-10-20T09:00:00Z"),
    );
    write_file(
        &root.join("live/2026-10-21.jsonl"),
        &jsonl(&[activity(
            "l1",
            "ses_2",
            "2026-10-21T09:00:00Z",
            "user",
            "m1",
        )]),
        at("2026-10-21T09:00:00Z"),
    );

    let mut sessions: Vec<String> = covered_sessions(&root)
        .expect("the tree is readable")
        .into_iter()
        .collect();
    sessions.sort();
    assert_eq!(sessions, vec!["ses_1".to_owned(), "ses_2".to_owned()]);
}

#[tokio::test]
async fn a_missing_tree_covers_nothing() {
    let dir = TempDir::new().expect("temp dir");
    let root = root(&dir);
    std::fs::create_dir_all(&root).expect("an empty tree");
    assert!(covered_sessions(&root).expect("readable").is_empty());
}

#[tokio::test]
async fn re_import_replaces_the_markers_of_an_older_detector() {
    let dir = TempDir::new().expect("temp dir");
    let db = memory_db().await;
    let root = root(&dir);
    let file = backfill_file(&root);
    write_file(&file, &old_detector_report(), at("2026-10-20T09:00:00Z"));

    let first = ingest_local(&db, &root, now()).await.expect("ingest");
    assert_eq!(first.events, 3);
    assert_eq!(ingested_tickets(&db).await, vec!["GAZ-286", "KFF-129"]);

    // The backfill is run again with the new rules: the file is rewritten, the
    // same way `plugins/work-report/src/backfill.ts` regenerates it.
    write_file(&file, &new_detector_report(), at("2026-10-27T09:00:00Z"));
    let sessions = covered_sessions(&root).expect("sessions");
    let replaced = forget_reports(&db, LOCAL_SOURCE, &sessions, now())
        .await
        .expect("forget");
    assert_eq!(replaced.sessions, 1);
    assert_eq!(replaced.events, 3, "the whole session is forgotten");
    assert!(
        repo::worklog::events(&db).await.expect("events").is_empty(),
        "a re-import never leaves a stale marker behind"
    );

    let second = ingest_local(&db, &root, now()).await.expect("ingest");
    assert_eq!(second.events, 3, "the tree is read from byte 0 again");
    let events = repo::worklog::events(&db).await.expect("events");
    let sources: Vec<&str> = events
        .iter()
        .filter_map(|event| event.source.map(|source| source.wire_name()))
        .collect();
    assert!(sources.contains(&"commit"), "{sources:?}");
    assert!(!sources.contains(&"linear_tool"), "{sources:?}");
    assert_eq!(ingested_tickets(&db).await, vec!["KFF-129"]);
}

#[tokio::test]
async fn forget_reports_touches_the_named_sessions_only() {
    let dir = TempDir::new().expect("temp dir");
    let db = memory_db().await;
    let root = root(&dir);
    write_file(
        &backfill_file(&root),
        &old_detector_report(),
        at("2026-10-20T09:00:00Z"),
    );
    ingest_local(&db, &root, now()).await.expect("ingest");

    // A session another machine (or an earlier tree) recorded, outside the tree.
    let other = jsonl(&[marker(
        "o1",
        "ses_other",
        "2026-10-19T09:00:00Z",
        "LOG-12",
        "user_intent",
        0.85,
        "m1",
    )]);
    let events = autosched_core::worklog::WorkEvent::from_jsonl_line(other.trim()).expect("event");
    repo::worklog::insert_events(&db, &[events])
        .await
        .expect("insert");

    let mut sessions = std::collections::HashSet::new();
    sessions.insert("ses_1".to_owned());
    let replaced = forget_reports(&db, LOCAL_SOURCE, &sessions, now())
        .await
        .expect("forget");
    assert_eq!(replaced.events, 3);
    assert_eq!(ingested_tickets(&db).await, vec!["LOG-12"]);
}

#[tokio::test]
async fn intervals_are_recomputed_from_the_replaced_events() {
    let dir = TempDir::new().expect("temp dir");
    let db = memory_db().await;
    let root = root(&dir);
    repo::issues::upsert_many(&db, &[issue("KFF-129"), issue("GAZ-286")])
        .await
        .expect("issues");
    let file = backfill_file(&root);
    write_file(&file, &old_detector_report(), at("2026-10-20T09:00:00Z"));
    ingest_local(&db, &root, now()).await.expect("ingest");
    autosched_worklog::recompute_intervals(&db, Default::default(), now())
        .await
        .expect("recompute");
    let stored = repo::worklog::intervals(&db).await.expect("intervals");
    let mut tickets: Vec<&str> = stored.iter().map(|row| row.ticket.as_str()).collect();
    tickets.sort();
    tickets.dedup();
    assert_eq!(tickets, vec!["GAZ-286", "KFF-129"]);

    write_file(&file, &new_detector_report(), at("2026-10-27T09:00:00Z"));
    let sessions = covered_sessions(&root).expect("sessions");
    forget_reports(&db, LOCAL_SOURCE, &sessions, now())
        .await
        .expect("forget");
    ingest_local(&db, &root, now()).await.expect("ingest");
    autosched_worklog::recompute_intervals(&db, Default::default(), now())
        .await
        .expect("recompute");

    let stored = repo::worklog::intervals(&db).await.expect("intervals");
    let mut tickets: Vec<&str> = stored.iter().map(|row| row.ticket.as_str()).collect();
    tickets.sort();
    tickets.dedup();
    assert_eq!(
        tickets,
        vec!["KFF-129"],
        "the ticket only a management call ever named has no interval left"
    );
}
