//! Identifier resolution across accounts (`docs/spec/13-multi-account.md`):
//! a marker naming a ticket that exists in two connected workspaces is
//! ambiguous, so it derives no interval — the pipeline never picks one of the
//! candidates.

mod common;

use autosched_core::worklog::IntervalTuning;
use autosched_db::repo::{accounts, issues, worklog};
use autosched_worklog::{ingest_local, recompute_intervals};
use common::{issue, memory_db, now, write_file};

/// One day of markers: `KFF-1` (in two accounts, hence ambiguous) and `LOG-7`
/// (in one), each in its own session and hour.
const DAY: &str = "\
{\"v\":1,\"id\":\"m1\",\"ts\":\"2026-10-20T09:00:00Z\",\"machine\":\"zbook\",\"session_id\":\"ses-a\",\"parent_session_id\":null,\"directory\":\"/home/remys/dev/foo\",\"kind\":\"marker\",\"ticket\":\"KFF-1\",\"source\":\"user_intent\",\"confidence\":0.9,\"evidence\":\"excerpt\",\"message_id\":\"msg-1\"}
{\"v\":1,\"id\":\"a1\",\"ts\":\"2026-10-20T09:10:00Z\",\"machine\":\"zbook\",\"session_id\":\"ses-a\",\"parent_session_id\":null,\"directory\":\"/home/remys/dev/foo\",\"kind\":\"activity\",\"role\":\"user\",\"message_id\":\"msg-1\"}
{\"v\":1,\"id\":\"m2\",\"ts\":\"2026-10-20T11:00:00Z\",\"machine\":\"zbook\",\"session_id\":\"ses-b\",\"parent_session_id\":null,\"directory\":\"/home/remys/dev/foo\",\"kind\":\"marker\",\"ticket\":\"LOG-7\",\"source\":\"user_intent\",\"confidence\":0.9,\"evidence\":\"excerpt\",\"message_id\":\"msg-2\"}
{\"v\":1,\"id\":\"a2\",\"ts\":\"2026-10-20T11:10:00Z\",\"machine\":\"zbook\",\"session_id\":\"ses-b\",\"parent_session_id\":null,\"directory\":\"/home/remys/dev/foo\",\"kind\":\"activity\",\"role\":\"user\",\"message_id\":\"msg-2\"}
";

#[tokio::test]
async fn a_marker_two_accounts_claim_derives_no_interval() {
    let db = memory_db().await;
    let work = accounts::create_linear(&db, "Work", "https://a", now())
        .await
        .expect("the first account");
    let personal = accounts::create_linear(&db, "Personal", "https://b", now())
        .await
        .expect("the second account");

    let mut shared = issue("KFF-1");
    shared.account_id = Some(work.id);
    let mut other = issue("KFF-1");
    other.id = "uuid-KFF-1-personal".to_owned();
    other.account_id = Some(personal.id);
    let mut alone = issue("LOG-7");
    alone.account_id = Some(work.id);
    issues::upsert_many(&db, &[shared, other, alone])
        .await
        .expect("both workspaces use KFF-1");

    let root = tempfile::tempdir().expect("a temporary report directory");
    write_file(&root.path().join("zbook/live/2026-10-20.jsonl"), DAY, now());
    let ingested = ingest_local(&db, root.path(), now()).await.expect("ingest");
    assert_eq!(ingested.events, 4);

    let recomputed = recompute_intervals(&db, IntervalTuning::default(), now())
        .await
        .expect("recompute");
    let intervals = worklog::intervals(&db).await.expect("intervals");

    assert_eq!(
        intervals
            .iter()
            .map(|interval| interval.ticket.as_str())
            .collect::<Vec<_>>(),
        vec!["LOG-7"],
        "the identifier that resolves to one issue keeps its interval; {recomputed:?}"
    );
}
