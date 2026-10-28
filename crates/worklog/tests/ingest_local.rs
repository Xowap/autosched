//! Local ingestion: cursors, dedupe, partial lines, invalid lines, rewritten
//! backfill files (spec 05 §5).

mod common;

use std::path::{Path, PathBuf};

use autosched_worklog::{Error, LOCAL_SOURCE, ingest_local};
use sea_orm::DatabaseConnection;
use tempfile::TempDir;

use common::{activity, append_file, at, end, jsonl, marker, memory_db, now, write_file};

/// The cursor map stored for `source`, as `(relpath, offset)` pairs sorted by
/// path (the cursor JSON is a map keyed by relative path).
async fn cursor(db: &DatabaseConnection, source: &str) -> Vec<(String, u64)> {
    let position = autosched_db::repo::cursors::get(db, source)
        .await
        .expect("cursor query")
        .expect("cursor row");
    let map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&position).expect("cursor is a JSON object");
    map.into_iter()
        .map(|(rel, offset)| (rel, offset.as_u64().expect("offset is an integer")))
        .collect()
}

fn root(dir: &TempDir) -> PathBuf {
    dir.path().join("work-reports").join("zbook")
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).expect("file metadata").len()
}

/// A work-report tree with one live session and one backfill file.
fn tree(dir: &TempDir) -> PathBuf {
    let root = root(dir);
    let mtime = at("2026-10-27T09:00:00Z");
    write_file(
        &root.join("live/2026-10-27.jsonl"),
        &jsonl(&[
            activity("l1", "ses_live", "2026-10-27T08:00:00Z", "user", "m1"),
            marker(
                "l2",
                "ses_live",
                "2026-10-27T08:00:00Z",
                "KFF-129",
                "user_intent",
                0.8,
                "m1",
            ),
            activity("l3", "ses_live", "2026-10-27T08:10:00Z", "assistant", "m2"),
        ]),
        mtime,
    );
    write_file(
        &root.join("backfill/2026-10-20.jsonl"),
        &jsonl(&[
            activity("b1", "ses_old", "2026-10-20T09:00:00Z", "user", "m1"),
            marker(
                "b2",
                "ses_old",
                "2026-10-20T09:00:00Z",
                "FAH-84",
                "linear_tool",
                0.9,
                "m1",
            ),
            end("b3", "ses_old", "2026-10-20T09:20:00Z"),
        ]),
        mtime,
    );
    root
}

#[tokio::test]
async fn first_run_reads_every_file_and_stores_cursors() {
    let dir = TempDir::new().expect("temp dir");
    let root = tree(&dir);
    let db = memory_db().await;

    let summary = ingest_local(&db, &root, now()).await.expect("ingest");
    assert_eq!(summary.files, 2);
    assert_eq!(summary.lines, 6);
    assert_eq!(summary.invalid, 0);
    assert_eq!(summary.events, 6);
    assert_eq!(summary.written, 6);

    let live = root.join("live/2026-10-27.jsonl");
    let backfill = root.join("backfill/2026-10-20.jsonl");
    assert_eq!(
        cursor(&db, LOCAL_SOURCE).await,
        vec![
            ("backfill/2026-10-20.jsonl".to_owned(), file_size(&backfill)),
            ("live/2026-10-27.jsonl".to_owned(), file_size(&live)),
        ]
    );
    assert_eq!(summary.bytes, file_size(&live) + file_size(&backfill));

    let events = autosched_db::repo::worklog::events(&db)
        .await
        .expect("events");
    assert_eq!(events.len(), 6);
    assert_eq!(events[0].id, "b1", "stored oldest first");
}

#[tokio::test]
async fn second_run_reads_nothing() {
    let dir = TempDir::new().expect("temp dir");
    let root = tree(&dir);
    let db = memory_db().await;

    ingest_local(&db, &root, now()).await.expect("first ingest");
    let summary = ingest_local(&db, &root, now())
        .await
        .expect("second ingest");

    assert_eq!(
        summary,
        autosched_worklog::IngestSummary::default(),
        "nothing changed, so nothing is read"
    );
    assert_eq!(
        autosched_db::repo::worklog::events(&db)
            .await
            .expect("events")
            .len(),
        6
    );
}

#[tokio::test]
async fn appended_lines_are_picked_up_from_the_cursor() {
    let dir = TempDir::new().expect("temp dir");
    let root = tree(&dir);
    let db = memory_db().await;

    ingest_local(&db, &root, now()).await.expect("first ingest");
    let line = activity("l4", "ses_live", "2026-10-27T08:30:00Z", "user", "m3");
    append_file(&root.join("live/2026-10-27.jsonl"), &format!("{line}\n"));

    let summary = ingest_local(&db, &root, now())
        .await
        .expect("second ingest");
    assert_eq!(summary.files, 1);
    assert_eq!(summary.bytes, (line.len() + 1) as u64);
    assert_eq!(summary.events, 1);
    assert_eq!(summary.written, 1);
}

#[tokio::test]
async fn partial_line_is_left_for_the_next_run() {
    let dir = TempDir::new().expect("temp dir");
    let root = tree(&dir);
    let db = memory_db().await;

    ingest_local(&db, &root, now()).await.expect("first ingest");

    let line = activity("l5", "ses_live", "2026-10-27T08:40:00Z", "user", "m4");
    let (head, tail) = line.split_at(30);
    append_file(&root.join("live/2026-10-27.jsonl"), head);

    let partial = ingest_local(&db, &root, now())
        .await
        .expect("partial ingest");
    assert_eq!(partial.files, 0, "an unterminated line is not ingested");
    assert_eq!(partial.events, 0);

    append_file(&root.join("live/2026-10-27.jsonl"), &format!("{tail}\n"));
    let complete = ingest_local(&db, &root, now()).await.expect("rest ingest");
    assert_eq!(complete.events, 1);
    assert_eq!(complete.written, 1);
}

#[tokio::test]
async fn invalid_lines_are_counted_and_skipped() {
    let dir = TempDir::new().expect("temp dir");
    let root = tree(&dir);
    let db = memory_db().await;

    write_file(
        &root.join("live/2026-10-28.jsonl"),
        &format!(
            "{{ not json\n{}\n\n",
            end("e1", "ses_x", "2026-10-28T08:00:00Z")
        ),
        at("2026-10-28T09:00:00Z"),
    );

    let summary = ingest_local(&db, &root, now()).await.expect("ingest");
    assert_eq!(summary.invalid, 2, "bad JSON and the empty line");
    assert_eq!(summary.lines, 9, "the tree file and the new one");
    assert_eq!(summary.events, 7);
    assert_eq!(summary.written, 7);

    // The offending lines are behind the cursor: they are not retried.
    let again = ingest_local(&db, &root, now())
        .await
        .expect("second ingest");
    assert_eq!(again.invalid, 0);
    assert_eq!(again.files, 0);
}

#[tokio::test]
async fn regenerated_backfill_file_is_reread_but_deduped() {
    let dir = TempDir::new().expect("temp dir");
    let root = tree(&dir);
    let db = memory_db().await;

    ingest_local(&db, &root, at("2026-10-27T10:00:00Z"))
        .await
        .expect("first ingest");

    // The backfill script regenerates the file (spec 05 §4): shorter than the
    // cursor *and* written after the cursor row.
    let rewritten = jsonl(&[
        activity("b1", "ses_old", "2026-10-20T09:00:00Z", "user", "m1"),
        marker(
            "b2",
            "ses_old",
            "2026-10-20T09:00:00Z",
            "FAH-84",
            "linear_tool",
            0.9,
            "m1",
        ),
    ]);
    write_file(
        &root.join("backfill/2026-10-20.jsonl"),
        &rewritten,
        at("2026-10-27T11:00:00Z"),
    );

    let summary = ingest_local(&db, &root, at("2026-10-27T12:00:00Z"))
        .await
        .expect("second ingest");
    assert_eq!(summary.files, 1, "the backfill file is read again from 0");
    assert_eq!(summary.bytes, rewritten.len() as u64);
    assert_eq!(summary.events, 2);
    assert_eq!(summary.written, 0, "the ids are already known");
}

#[tokio::test]
async fn truncated_live_file_is_read_again_from_zero() {
    let dir = TempDir::new().expect("temp dir");
    let root = tree(&dir);
    let db = memory_db().await;

    ingest_local(&db, &root, at("2026-10-27T10:00:00Z"))
        .await
        .expect("first ingest");

    write_file(
        &root.join("live/2026-10-27.jsonl"),
        &jsonl(&[activity(
            "l1",
            "ses_live",
            "2026-10-27T08:00:00Z",
            "user",
            "m1",
        )]),
        at("2026-10-27T09:00:00Z"),
    );

    let summary = ingest_local(&db, &root, at("2026-10-27T12:00:00Z"))
        .await
        .expect("second ingest");
    assert_eq!(summary.files, 1);
    assert_eq!(summary.written, 0);
}

#[tokio::test]
async fn a_missing_root_is_an_error() {
    let dir = TempDir::new().expect("temp dir");
    let db = memory_db().await;
    let error = ingest_local(&db, &root(&dir), now())
        .await
        .expect_err("missing root");
    assert!(matches!(error, Error::Io { .. }));
}

#[tokio::test]
async fn only_jsonl_files_are_read() {
    let dir = TempDir::new().expect("temp dir");
    let root = root(&dir);
    let db = memory_db().await;

    write_file(
        &root.join("live/notes.txt"),
        "not a work report\n",
        at("2026-10-27T09:00:00Z"),
    );
    // The heartbeat a loaded plugin writes in its machine directory (spec 05
    // §3): it lives in the report tree and is not a report file, so ingestion
    // neither reads it nor counts it as an invalid line.
    write_file(
        &root.join("plugin.json"),
        &format!(
            "{}\n",
            serde_json::json!({
                "version": "0.1.0",
                "loaded_at": "2026-10-27T08:00:00Z",
                "last_seen": "2026-10-27T09:00:00Z",
                "pid": 4242,
            })
        ),
        at("2026-10-27T09:00:00Z"),
    );
    write_file(
        &root.join("live/nested/2026-10-27.jsonl"),
        &jsonl(&[end("e1", "ses_x", "2026-10-27T08:00:00Z")]),
        at("2026-10-27T09:00:00Z"),
    );

    let summary = ingest_local(&db, &root, now()).await.expect("ingest");
    assert_eq!(summary.files, 1);
    assert_eq!(summary.events, 1);
    assert_eq!(
        cursor(&db, LOCAL_SOURCE).await,
        vec![(
            "live/nested/2026-10-27.jsonl".to_owned(),
            file_size(&root.join("live/nested/2026-10-27.jsonl")),
        )]
    );
}
