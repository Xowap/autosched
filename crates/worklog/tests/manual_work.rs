//! The application's **Start working** / **Stop working** commands, end to end
//! through the ordinary pipeline (spec 08 §Quick actions, spec 05 §1, §5, §6):
//! the manual events are appended to this machine's own live report file, the
//! ordinary ingestion reads them from that file, and the interval the user
//! declared comes out of the derivation.

mod common;

use autosched_core::worklog::{
    IntervalTuning, MANUAL_SESSION, MarkerSource, current_manual, marker_report,
};
use autosched_db::repo;
use autosched_db::testing;
use autosched_worklog::{ManualEvent, ingest_local, recompute_intervals, work_reports_root};
use tempfile::TempDir;

use common::{at, issue, now};

/// The machine directory of a test: a throwaway tree, never the user's.
fn machine_dir(dir: &TempDir) -> std::path::PathBuf {
    work_reports_root(dir.path(), "zbook")
}

/// **Start working** then **Stop working**, hours later: one interval that
/// covers exactly what was declared.
#[tokio::test]
async fn a_manual_start_and_stop_become_the_declared_interval() {
    let dir = TempDir::new().expect("a temporary directory");
    let machine_dir = machine_dir(&dir);
    let db = testing::memory_db().await;
    repo::issues::upsert(&db, &issue("KFF-129"))
        .await
        .expect("cache the ticket the user is working on");

    ManualEvent::start("zbook", "KFF-129", at("2026-10-27T09:00:00.000Z"))
        .append(&machine_dir)
        .await
        .expect("the Start is written");
    ManualEvent::stop("zbook", at("2026-10-27T12:30:00.000Z"))
        .append(&machine_dir)
        .await
        .expect("the Stop is written");

    // The ordinary ingestion: it reads the file past its cursor like any other.
    let ingested = ingest_local(&db, &machine_dir, now())
        .await
        .expect("ingest the machine's own reports");
    assert_eq!(ingested.files, 1);
    assert_eq!(ingested.events, 2, "a marker and an end");

    let stored = repo::worklog::events(&db).await.expect("the events");
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].source, Some(MarkerSource::Manual));
    assert_eq!(stored[0].confidence, Some(1.0));
    assert_eq!(stored[0].session_id, MANUAL_SESSION);
    assert_eq!(
        current_manual(&stored, "zbook"),
        None,
        "the Stop ended the work"
    );

    let summary = recompute_intervals(&db, IntervalTuning::default(), now())
        .await
        .expect("derive the intervals");
    assert_eq!(summary.intervals, 1);
    let intervals = repo::worklog::intervals(&db).await.expect("the intervals");
    assert_eq!(intervals.len(), 1);
    assert_eq!(intervals[0].ticket, "KFF-129");
    assert_eq!(intervals[0].start, at("2026-10-27T09:00:00.000Z"));
    assert_eq!(
        intervals[0].end,
        at("2026-10-27T12:30:00.000Z"),
        "no idle gap and no trailing pad: the declaration is the interval"
    );

    // Re-reading the same file changes nothing (the ids are the contract's).
    let again = ingest_local(&db, &machine_dir, now())
        .await
        .expect("ingest again");
    assert_eq!(again.events, 0, "the cursor moved past the appended lines");

    // And the application's own path is idempotent too: it inserts the event
    // into `work_event` when the user clicks (spec 08 §Quick actions), which is
    // the same row the ingestion would later write from the file.
    let written = repo::worklog::insert_events(&db, &stored)
        .await
        .expect("insert the already-stored events");
    assert_eq!(
        written, 0,
        "an event the repository already has writes nothing"
    );
    assert_eq!(
        repo::worklog::events(&db).await.expect("the events").len(),
        2
    );
}

/// A Start with no Stop is the work in progress, and the derivation still has a
/// bounded interval for it (`ts + trailing_pad`).
#[tokio::test]
async fn an_open_manual_start_is_the_work_in_progress() {
    let dir = TempDir::new().expect("a temporary directory");
    let machine_dir = machine_dir(&dir);
    let db = testing::memory_db().await;
    repo::issues::upsert(&db, &issue("KFF-129"))
        .await
        .expect("cache the ticket");

    ManualEvent::start("zbook", "KFF-129", at("2026-10-27T09:00:00.000Z"))
        .append(&machine_dir)
        .await
        .expect("the Start is written");
    ingest_local(&db, &machine_dir, now())
        .await
        .expect("ingest");

    let stored = repo::worklog::events(&db).await.expect("the events");
    let work = current_manual(&stored, "zbook").expect("the user is working");
    assert_eq!(work.ticket, "KFF-129");
    assert_eq!(work.started, at("2026-10-27T09:00:00.000Z"));

    // And the Work log explains the marker as the work that started.
    let tuning = IntervalTuning::default();
    let known: std::collections::HashSet<String> = ["KFF-129".to_owned()].into_iter().collect();
    let params = autosched_core::worklog::IntervalParams::new(tuning, known);
    let report = marker_report(&stored, &params);
    assert_eq!(report.len(), 1);
    assert_eq!(
        report[0].verdict,
        autosched_core::worklog::MarkerVerdict::Accepted
    );
    assert_eq!(report[0].source, Some(MarkerSource::Manual));

    assert_eq!(
        recompute_intervals(&db, IntervalTuning::default(), now())
            .await
            .expect("derive")
            .intervals,
        1
    );
}
