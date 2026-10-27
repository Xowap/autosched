//! Remote ingestion over the `RemoteShell` port (spec 05 §5): listing, tail
//! offsets, cursors and non-fatal failures.

mod common;

use autosched_db::config::RemoteWorklogConfig;
use autosched_worklog::{ingest_remote, listing_command, tail_command};
use common::{FakeShell, activity, at, jsonl, marker, memory_db};

const ROOT: &str = "/home/remys/.local/share/autosched/work-reports/laptop";

fn remote() -> RemoteWorklogConfig {
    RemoteWorklogConfig {
        name: "laptop".to_owned(),
        ssh: "remys@laptop.local".to_owned(),
        path: ROOT.to_owned(),
        ssh_args: vec!["-p".to_owned(), "2222".to_owned()],
    }
}

fn live() -> String {
    jsonl(&[
        activity("r1", "ses_r", "2026-10-26T09:00:00Z", "user", "m1"),
        marker(
            "r2",
            "ses_r",
            "2026-10-26T09:00:00Z",
            "KFF-129",
            "user_intent",
            0.8,
            "m1",
        ),
    ])
}

fn shell() -> FakeShell {
    FakeShell::new(ROOT).with_file("live/2026-10-26.jsonl", &live(), at("2026-10-26T10:00:00Z"))
}

#[tokio::test]
async fn first_run_lists_then_tails_every_file() {
    let db = memory_db().await;
    let shell = shell().with_file(
        "backfill/2026-10-20.jsonl",
        &jsonl(&[activity(
            "b1",
            "ses_b",
            "2026-10-20T09:00:00Z",
            "user",
            "m1",
        )]),
        at("2026-10-20T10:00:00Z"),
    );

    let summary = ingest_remote(&db, &shell, &remote(), at("2026-10-27T10:00:00Z"))
        .await
        .expect("ingest");

    assert_eq!(summary.name, "laptop");
    assert_eq!(summary.source, "remote:laptop");
    assert_eq!(summary.files, 2);
    assert_eq!(summary.events, 3);
    assert_eq!(summary.inserted, 3);
    assert!(summary.failures.is_empty());
    assert_eq!(
        shell.commands(),
        vec![
            listing_command(ROOT),
            tail_command(ROOT, "backfill/2026-10-20.jsonl", 0),
            tail_command(ROOT, "live/2026-10-26.jsonl", 0),
        ]
    );

    let position = autosched_db::repo::cursors::get(&db, "remote:laptop")
        .await
        .expect("cursor")
        .expect("cursor row");
    assert_eq!(
        position,
        format!(
            r#"{{"backfill/2026-10-20.jsonl":{},"live/2026-10-26.jsonl":{}}}"#,
            jsonl(&[activity(
                "b1",
                "ses_b",
                "2026-10-20T09:00:00Z",
                "user",
                "m1"
            )])
            .len(),
            live().len()
        )
    );
}

#[tokio::test]
async fn second_run_only_lists() {
    let db = memory_db().await;
    let shell = shell();

    ingest_remote(&db, &shell, &remote(), at("2026-10-27T10:00:00Z"))
        .await
        .expect("first ingest");
    let before = shell.commands().len();

    let summary = ingest_remote(&db, &shell, &remote(), at("2026-10-27T10:02:00Z"))
        .await
        .expect("second ingest");

    assert_eq!(summary.files, 0);
    assert_eq!(summary.events, 0);
    assert_eq!(
        shell.commands()[before..],
        [listing_command(ROOT)],
        "only the listing runs again"
    );
}

#[tokio::test]
async fn grown_file_is_read_from_its_cursor() {
    let db = memory_db().await;
    let shell = shell();

    ingest_remote(&db, &shell, &remote(), at("2026-10-27T10:00:00Z"))
        .await
        .expect("first ingest");
    let line = activity("r3", "ses_r", "2026-10-26T09:30:00Z", "user", "m2");
    shell.append("live/2026-10-26.jsonl", &format!("{line}\n"));

    let summary = ingest_remote(&db, &shell, &remote(), at("2026-10-27T10:02:00Z"))
        .await
        .expect("second ingest");

    assert_eq!(summary.files, 1);
    assert_eq!(summary.events, 1);
    assert_eq!(summary.bytes, (line.len() + 1) as u64);
    assert_eq!(
        shell.commands().last().expect("a tail command"),
        &tail_command(ROOT, "live/2026-10-26.jsonl", live().len() as u64)
    );
}

#[tokio::test]
async fn regenerated_backfill_file_is_read_again_from_zero() {
    let db = memory_db().await;
    let long = jsonl(&[
        activity("b1", "ses_b", "2026-10-20T09:00:00Z", "user", "m1"),
        activity("b2", "ses_b", "2026-10-20T09:30:00Z", "user", "m2"),
    ]);
    let shell = shell().with_file(
        "backfill/2026-10-20.jsonl",
        &long,
        at("2026-10-20T10:00:00Z"),
    );

    ingest_remote(&db, &shell, &remote(), at("2026-10-27T10:00:00Z"))
        .await
        .expect("first ingest");
    // Fewer events but written after the cursor row: the file was regenerated.
    let regenerated = jsonl(&[activity(
        "b2",
        "ses_b",
        "2026-10-20T09:30:00Z",
        "user",
        "m2",
    )]);
    shell.write(
        "backfill/2026-10-20.jsonl",
        &regenerated,
        at("2026-10-27T11:00:00Z"),
    );

    let summary = ingest_remote(&db, &shell, &remote(), at("2026-10-27T12:00:00Z"))
        .await
        .expect("second ingest");
    assert_eq!(summary.files, 1);
    assert_eq!(summary.inserted, 0, "the event is already known");
    assert_eq!(
        shell.commands().last().expect("a tail command"),
        &tail_command(ROOT, "backfill/2026-10-20.jsonl", 0)
    );
}

#[tokio::test]
async fn an_unreachable_host_is_surfaced_not_fatal() {
    let db = memory_db().await;
    let shell = shell().failing(
        "cd ",
        "ssh exited with exit status: 255: connection refused",
    );

    let summary = ingest_remote(&db, &shell, &remote(), at("2026-10-27T10:00:00Z"))
        .await
        .expect("an unreachable host is not an error");

    assert_eq!(summary.files, 0);
    assert_eq!(summary.failures.len(), 1);
    assert_eq!(
        summary.failures[0].message,
        "ssh exited with exit status: 255: connection refused"
    );
    assert!(
        autosched_db::repo::cursors::get(&db, "remote:laptop")
            .await
            .expect("cursor query")
            .is_none(),
        "a failed listing leaves no cursor behind"
    );
}

#[tokio::test]
async fn a_failed_tail_keeps_the_other_files() {
    let db = memory_db().await;
    let shell = shell()
        .with_file(
            "backfill/2026-10-20.jsonl",
            &jsonl(&[activity(
                "b1",
                "ses_b",
                "2026-10-20T09:00:00Z",
                "user",
                "m1",
            )]),
            at("2026-10-20T10:00:00Z"),
        )
        .failing("backfill/2026-10-20.jsonl", "no such file");

    let summary = ingest_remote(&db, &shell, &remote(), at("2026-10-27T10:00:00Z"))
        .await
        .expect("the failure is not fatal");

    assert_eq!(summary.files, 1, "the live file still worked");
    assert_eq!(summary.events, 2);
    assert_eq!(summary.failures.len(), 1);
    assert_eq!(
        summary.failures[0].command,
        tail_command(ROOT, "backfill/2026-10-20.jsonl", 0)
    );

    // The failed file keeps its (empty) cursor and is retried next time.
    let position = autosched_db::repo::cursors::get(&db, "remote:laptop")
        .await
        .expect("cursor")
        .expect("cursor row");
    assert!(!position.contains("backfill"), "{position}");
}

#[tokio::test]
async fn a_remote_root_with_spaces_survives_the_shell_quoting() {
    let root = "/home/remys/My Documents/work-reports/laptop";
    let db = memory_db().await;
    let shell = FakeShell::new(root).with_file(
        "live/2026-10-26.jsonl",
        &live(),
        at("2026-10-26T10:00:00Z"),
    );
    let remote = RemoteWorklogConfig {
        path: root.to_owned(),
        ..remote()
    };

    let summary = ingest_remote(&db, &shell, &remote, at("2026-10-27T10:00:00Z"))
        .await
        .expect("ingest");

    assert_eq!(summary.files, 1);
    assert_eq!(summary.events, 2);
    assert!(shell.commands()[0].contains("'/home/remys/My Documents"));
}
