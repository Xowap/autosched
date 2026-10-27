//! `work_event` / `work_interval` repositories: idempotent ingestion and
//! interval replacement.

mod common;

use autosched_core::worklog::{EventKind, MarkerSource};
use autosched_db::repo::worklog;
use autosched_db::testing::memory_db;
use common::{at, interval, now, work_event};

#[tokio::test]
async fn inserting_events_is_idempotent() {
    let db = memory_db().await;
    let events = vec![
        work_event("zbook", "a", EventKind::Marker, at(10)),
        work_event("zbook", "b", EventKind::Activity, at(11)),
        work_event("laptop", "a", EventKind::Marker, at(12)),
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

    let stored = worklog::events(&db).await.expect("events");
    assert_eq!(
        stored
            .iter()
            .map(|event| (event.machine.as_str(), event.id.as_str()))
            .collect::<Vec<_>>(),
        vec![("zbook", "a"), ("zbook", "b"), ("laptop", "a")],
        "ordered by timestamp"
    );
    assert_eq!(stored, events, "round trip through `payload_json`");
}

/// The marker `id` at `confidence`/`source` with `evidence`.
///
/// The `id` of a marker is a function of session, message, ticket, kind and
/// role (spec 05 §1), not of its confidence or source: the *same* marker can
/// legitimately arrive twice with different confidence and source.
fn mention_at(
    id: &str,
    confidence: f64,
    source: MarkerSource,
    evidence: &str,
) -> autosched_core::worklog::WorkEvent {
    let mut event = work_event("zbook", id, EventKind::Marker, at(10));
    event.confidence = Some(confidence);
    event.source = Some(source);
    event.evidence = Some(evidence.to_owned());
    event
}

#[tokio::test]
async fn a_repeated_event_keeps_the_highest_confidence() {
    // The message first yields a cheap `user_mention` (0.4); once the session
    // title is known the detector recognises R6 and emits the same marker id
    // as a `user_intent` at 0.65 (spec 05 §5, §2 R6).
    let db = memory_db().await;
    let mention = mention_at(
        "abc",
        0.4,
        MarkerSource::UserMention,
        "as discussed in KFF-1 we should…",
    );
    let intent = mention_at("abc", 0.65, MarkerSource::UserIntent, "Implement KFF-1");

    assert_eq!(
        worklog::insert_events(&db, std::slice::from_ref(&mention))
            .await
            .expect("first insert"),
        1
    );
    assert_eq!(
        worklog::insert_events(&db, std::slice::from_ref(&intent))
            .await
            .expect("upgrade"),
        1,
        "the upgrade rewrites the stored row"
    );

    let stored = worklog::events(&db).await.expect("events");
    assert_eq!(stored.len(), 1, "one row per `machine:id`");
    assert_eq!(
        stored[0], intent,
        "the whole event is upgraded, not just the confidence: the source and \
         evidence of the recognised marker replace the mention"
    );

    // A lower or equal confidence changes nothing: the row stays put and the
    // statement writes no row at all.
    assert_eq!(
        worklog::insert_events(&db, std::slice::from_ref(&mention))
            .await
            .expect("downgrade"),
        0
    );
    assert_eq!(
        worklog::insert_events(&db, std::slice::from_ref(&intent))
            .await
            .expect("same confidence"),
        0
    );
    assert_eq!(worklog::events(&db).await.expect("events")[0], intent);
}

#[tokio::test]
async fn an_event_without_confidence_is_never_rewritten() {
    // `activity` and `end` events carry no confidence; the comparison is
    // false for them, so a re-read leaves the stored row alone (spec 05 §5).
    let db = memory_db().await;
    let mut event = work_event("zbook", "a1", EventKind::Activity, at(10));
    event.confidence = None;
    let mut again = event.clone();
    again.directory = Some("/somewhere/else".to_owned());

    assert_eq!(
        worklog::insert_events(&db, std::slice::from_ref(&event))
            .await
            .expect("insert"),
        1
    );
    assert_eq!(
        worklog::insert_events(&db, std::slice::from_ref(&again))
            .await
            .expect("re-read"),
        0
    );
    assert_eq!(worklog::events(&db).await.expect("events")[0], event);
}

#[tokio::test]
async fn events_are_keyed_by_machine_and_event_id() {
    let db = memory_db().await;
    let event = work_event("zbook", "abc", EventKind::Marker, at(10));
    worklog::insert_events(&db, std::slice::from_ref(&event))
        .await
        .expect("insert");

    let id: String = common::raw(&db, "SELECT id FROM work_event")
        .await
        .first()
        .expect("one row")
        .try_get("", "id")
        .expect("id");
    assert_eq!(id, "zbook:abc");

    // The same event id from another machine is a different row.
    worklog::insert_events(
        &db,
        &[work_event("laptop", "abc", EventKind::Marker, at(10))],
    )
    .await
    .expect("insert");
    assert_eq!(worklog::events(&db).await.expect("events").len(), 2);
}

#[tokio::test]
async fn insert_events_handles_empty_and_large_batches() {
    let db = memory_db().await;
    assert_eq!(worklog::insert_events(&db, &[]).await.expect("empty"), 0);

    let events: Vec<_> = (0..120)
        .map(|i| work_event("zbook", &i.to_string(), EventKind::Activity, at(i)))
        .collect();
    assert_eq!(
        worklog::insert_events(&db, &events).await.expect("batch"),
        120
    );
    assert_eq!(worklog::events(&db).await.expect("events").len(), 120);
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
        now(),
    )
    .await
    .expect("first replace");
    assert_eq!((deleted, inserted), (0, 2));
    assert_eq!(worklog::intervals(&db).await.expect("intervals").len(), 2);

    let (deleted, inserted) =
        worklog::replace_intervals(&db, &[interval("KFF-1", at(0), at(900))], at(90))
            .await
            .expect("second replace");
    assert_eq!((deleted, inserted), (2, 1));

    let intervals = worklog::intervals(&db).await.expect("intervals");
    assert_eq!(intervals.len(), 1);
    assert_eq!(intervals[0].ticket, "KFF-1");
    assert_eq!(intervals[0].end, at(900));
    assert_eq!(intervals[0].machine, "zbook");
}

#[tokio::test]
async fn replace_intervals_can_empty_the_table() {
    let db = memory_db().await;
    worklog::replace_intervals(&db, &[interval("KFF-1", at(0), at(60))], now())
        .await
        .expect("insert");
    let (deleted, inserted) = worklog::replace_intervals(&db, &[], now())
        .await
        .expect("clear");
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
        now(),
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

/// Every event of a session that has one in the window is loaded, and a
/// session that has none is not (spec 14 §Ticket detail: the rules are per
/// session, the page shows a window).
#[tokio::test]
async fn events_of_sessions_in_loads_whole_sessions() {
    let db = memory_db().await;
    let mut early = work_event("zbook", "old", EventKind::Activity, at(100));
    early.session_id = "ses_spanning".to_owned();
    let mut inside = work_event("zbook", "new", EventKind::Marker, at(1000));
    inside.session_id = "ses_spanning".to_owned();
    let mut other = work_event("laptop", "elsewhere", EventKind::Activity, at(1000));
    other.session_id = "ses_other".to_owned();
    // A session with no event in the window at all.
    let mut before = work_event("laptop", "before", EventKind::Activity, at(10));
    before.session_id = "ses_before".to_owned();
    worklog::insert_events(&db, &[early, inside, other, before])
        .await
        .expect("insert");

    let loaded = worklog::events_of_sessions_in(&db, at(900), at(1100))
        .await
        .expect("events");
    assert_eq!(
        loaded
            .iter()
            .map(|event| (event.session_id.as_str(), event.id.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("ses_spanning", "old"),
            ("ses_other", "elsewhere"),
            ("ses_spanning", "new"),
        ],
        "the window's sessions whole and nobody else, oldest first"
    );
    assert!(
        !loaded.iter().any(|event| event.session_id == "ses_before"),
        "a session with no event in the window is not loaded at all"
    );

    // An empty window loads nothing, without an error.
    assert!(
        worklog::events_of_sessions_in(&db, at(2000), at(2100))
            .await
            .expect("events")
            .is_empty()
    );
}

#[tokio::test]
async fn events_and_intervals_survive_a_reopen() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("autosched.db");

    let db = autosched_db::connect(&path).await.expect("connect");
    worklog::insert_events(&db, &[work_event("zbook", "a", EventKind::Marker, at(10))])
        .await
        .expect("insert");
    worklog::replace_intervals(&db, &[interval("KFF-1", at(0), at(60))], now())
        .await
        .expect("intervals");
    drop(db);

    let db = autosched_db::connect(&path).await.expect("reconnect");
    assert_eq!(worklog::events(&db).await.expect("events").len(), 1);
    assert_eq!(worklog::intervals(&db).await.expect("intervals").len(), 1);
}

#[tokio::test]
async fn marked_tickets_are_the_confident_markers() {
    let db = memory_db().await;
    let marker = |id: &str, ticket: &str, confidence: f64| {
        let mut event = work_event("zbook", id, EventKind::Marker, at(10));
        event.ticket = Some(ticket.to_owned());
        event.confidence = Some(confidence);
        event
    };
    let mut no_ticket = work_event("zbook", "end", EventKind::End, at(11));
    no_ticket.ticket = None;
    no_ticket.confidence = None;

    worklog::insert_events(
        &db,
        &[
            marker("a", "KFF-129", 0.9),
            // A mention is not a work start: below the interval threshold
            // (spec 05 §6 rule 1) it is not a ticket the history trains on.
            marker("b", "FAH-84", 0.4),
            marker("c", "KFF-129", 0.65),
            marker("d", "LOG-12", 0.6),
            no_ticket,
        ],
    )
    .await
    .expect("insert");

    assert_eq!(
        worklog::marked_tickets(&db, 0.6).await.expect("tickets"),
        vec!["KFF-129".to_owned(), "LOG-12".to_owned()],
        "one identifier per ticket, at or above the threshold, in order"
    );
    assert_eq!(
        worklog::marked_tickets(&db, 0.9).await.expect("tickets"),
        vec!["KFF-129".to_owned()],
        "a higher threshold keeps only the strongest markers"
    );
    assert!(
        worklog::marked_tickets(&db, 0.95)
            .await
            .expect("tickets")
            .is_empty(),
        "above every marker there is nothing to train on"
    );
}
