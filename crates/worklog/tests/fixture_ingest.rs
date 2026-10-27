//! End-to-end over the committed work-report fixture: the real JSONL of the
//! user's backfill history, ingested into a migrated SQLite database and
//! turned into intervals and report lines (spec 05 §5, §6).
//!
//! The fixture is a 246-line slice of a real `backfill/` run with the marker
//! `evidence` excerpts scrubbed (see `tests/fixtures/work-reports/README.md`);
//! the expected intervals below were derived by hand from the spec rules, not
//! from the implementation.

mod common;

use std::path::PathBuf;

use autosched_core::worklog::IntervalParams;
use autosched_worklog::{ingest_local, recompute_intervals, report};
use chrono_tz::UTC;

use common::{at, issue, memory_db, now, write_file};

fn fixture_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/work-reports")
}

/// The seven tickets with a confident marker in the fixture.
const TICKETS: [&str; 7] = [
    "GAZ-199", "GAZ-200", "GAZ-201", "GAZ-205", "KFF-272", "KFF-273", "LOG-167",
];

async fn ingest_fixture() -> sea_orm::DatabaseConnection {
    let db = memory_db().await;
    autosched_db::repo::issues::upsert_many(&db, &TICKETS.map(issue))
        .await
        .expect("cached issues");
    let summary = ingest_local(&db, &fixture_root(), now())
        .await
        .expect("fixture ingest");
    assert_eq!(summary.files, 3, "three backfill files");
    assert_eq!(summary.lines, 246);
    assert_eq!(summary.invalid, 0, "the fixture is valid JSONL");
    assert_eq!(summary.events, 246);
    assert_eq!(summary.inserted, 246);
    db
}

#[tokio::test]
async fn fixture_derives_the_expected_intervals_and_report() {
    let db = ingest_fixture().await;

    let recomputed = recompute_intervals(&db, &IntervalParams::default(), now())
        .await
        .expect("recompute");
    assert_eq!(recomputed.events, 246);
    assert_eq!(recomputed.intervals, 26);
    assert_eq!(recomputed.deleted, 0);
    assert_eq!(recomputed.inserted, 26);

    let lines = report(&db, None, None, UTC).await.expect("report");
    assert_eq!(
        lines,
        vec![
            "KFF-272: worked on from [2026-10-22 13:26, 2026-10-22 13:31]  (5m)",
            "KFF-273: worked on from [2026-10-22 13:25, 2026-10-22 13:31]  (6m)",
            "GAZ-201: worked on from [2026-05-20 08:23, 2026-05-20 08:41]  (18m)",
            "GAZ-199: worked on from [2026-05-20 08:20, 2026-05-20 08:23], \
             [2026-05-20 08:23, 2026-05-20 08:24], [2026-05-20 08:24, 2026-05-20 08:25]  (5m)",
            "GAZ-205: worked on from [2026-05-20 08:23, 2026-05-20 08:24]  (0m)",
            "GAZ-200: worked on from [2026-05-20 08:20, 2026-05-20 08:23]  (2m)",
            "LOG-167: worked on from [2026-04-24 07:06, 2026-04-24 07:11]  (5m)",
        ]
    );
}

#[tokio::test]
async fn fixture_ingestion_and_recomputation_are_idempotent() {
    let db = ingest_fixture().await;
    recompute_intervals(&db, &IntervalParams::default(), now())
        .await
        .expect("first recompute");

    let again = ingest_local(&db, &fixture_root(), now())
        .await
        .expect("second ingest");
    assert_eq!(again.events, 0, "the cursors are past every file");

    let recomputed = recompute_intervals(&db, &IntervalParams::default(), now())
        .await
        .expect("second recompute");
    assert_eq!(recomputed.deleted, 26);
    assert_eq!(recomputed.inserted, 26);
    assert_eq!(report(&db, None, None, UTC).await.expect("report").len(), 7);
}

#[tokio::test]
async fn tickets_unknown_to_the_issue_table_are_ignored() {
    let db = memory_db().await;
    // Only one of the seven tickets of the fixture is a known issue.
    autosched_db::repo::issues::upsert_many(&db, &[issue("KFF-272")])
        .await
        .expect("cached issues");
    ingest_local(&db, &fixture_root(), now())
        .await
        .expect("fixture ingest");
    recompute_intervals(&db, &IntervalParams::default(), now())
        .await
        .expect("recompute");

    let lines = report(&db, None, None, UTC).await.expect("report");
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("KFF-272:"));
}

#[tokio::test]
async fn report_filters_by_since_and_ticket() {
    let db = ingest_fixture().await;
    recompute_intervals(&db, &IntervalParams::default(), now())
        .await
        .expect("recompute");

    let recent = report(&db, Some(at("2026-10-01T00:00:00Z")), None, UTC)
        .await
        .expect("report");
    assert_eq!(
        recent,
        vec![
            "KFF-272: worked on from [2026-10-22 13:26, 2026-10-22 13:31]  (5m)",
            "KFF-273: worked on from [2026-10-22 13:25, 2026-10-22 13:31]  (6m)",
        ]
    );

    let one = report(&db, None, Some("LOG-167"), UTC)
        .await
        .expect("report");
    assert_eq!(
        one,
        vec!["LOG-167: worked on from [2026-04-24 07:06, 2026-04-24 07:11]  (5m)"]
    );

    let none = report(&db, Some(at("2026-11-01T00:00:00Z")), None, UTC)
        .await
        .expect("report");
    assert!(none.is_empty());
}

#[tokio::test]
async fn an_empty_issue_table_derives_no_interval() {
    let db = memory_db().await;
    ingest_local(&db, &fixture_root(), now())
        .await
        .expect("fixture ingest");

    let recomputed = recompute_intervals(&db, &IntervalParams::default(), now())
        .await
        .expect("recompute");
    assert_eq!(recomputed.events, 246);
    assert_eq!(recomputed.intervals, 0, "no known ticket, no interval");
    assert!(
        report(&db, None, None, UTC)
            .await
            .expect("report")
            .is_empty()
    );
}

#[tokio::test]
async fn a_live_file_appended_to_the_fixture_tree_is_ingested() {
    // The test tree is a copy so the ingested data really is a `live/` file
    // next to the committed `backfill/` ones (spec 05 §1 layout).
    let dir = tempfile::TempDir::new().expect("temp dir");
    let root = dir.path().join("zbook");
    for rel in [
        "backfill/2026-04-24.jsonl",
        "backfill/2026-05-20.jsonl",
        "backfill/2026-10-22.jsonl",
    ] {
        std::fs::create_dir_all(root.join("backfill")).expect("fixture dir");
        std::fs::copy(fixture_root().join(rel), root.join(rel)).expect("copy fixture");
    }
    write_file(
        &root.join("live/2026-10-27.jsonl"),
        &common::jsonl(&[
            common::activity("n1", "ses_new", "2026-10-27T09:00:00Z", "user", "m1"),
            common::marker(
                "n2",
                "ses_new",
                "2026-10-27T09:00:00Z",
                "KFF-272",
                "user_intent",
                0.8,
                "m1",
            ),
        ]),
        now(),
    );

    let db = memory_db().await;
    autosched_db::repo::issues::upsert_many(&db, &TICKETS.map(issue))
        .await
        .expect("cached issues");
    let summary = ingest_local(&db, &root, now()).await.expect("ingest");
    assert_eq!(summary.files, 4);
    assert_eq!(summary.events, 248);

    recompute_intervals(&db, &IntervalParams::default(), now())
        .await
        .expect("recompute");
    let lines = report(&db, None, None, UTC).await.expect("report");
    assert_eq!(lines.len(), 7);
    assert!(
        lines[0].contains("2026-10-27 09:05"),
        "the live session extends KFF-272: {}",
        lines[0]
    );
}
