//! `placement` and `discard` repositories.

mod common;

use autosched_db::position;
use autosched_db::repo::{buckets, discards, placements};
use autosched_db::testing::memory_db;
use common::{at, now};

#[tokio::test]
async fn place_append_and_read_back() {
    let db = memory_db().await;
    let bucket = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");

    // Placements in the implicit root bucket.
    let first = placements::append(&db, "issue-1", None, now())
        .await
        .expect("append");
    assert_eq!(first.bucket_id, None);
    assert_eq!(first.position, 1.0);
    let second = placements::append(&db, "issue-2", None, now())
        .await
        .expect("append");
    assert_eq!(second.position, 2.0);

    // Placements in a named bucket have their own position space.
    let third = placements::append(&db, "issue-3", Some(bucket.id), now())
        .await
        .expect("append");
    assert_eq!(third.bucket_id, Some(bucket.id));
    assert_eq!(third.position, 1.0);

    assert_eq!(placements::list(&db).await.expect("list").len(), 3);
    let in_bucket = placements::in_bucket(&db, Some(bucket.id))
        .await
        .expect("in bucket");
    assert_eq!(in_bucket.len(), 1);
    assert_eq!(in_bucket[0].issue_id, "issue-3");
    let in_root = placements::in_bucket(&db, None).await.expect("in root");
    assert_eq!(
        in_root
            .iter()
            .map(|placement| placement.issue_id.as_str())
            .collect::<Vec<_>>(),
        vec!["issue-1", "issue-2"]
    );
    assert_eq!(
        placements::placed_issue_ids(&db).await.expect("placed ids"),
        vec![
            "issue-1".to_owned(),
            "issue-2".to_owned(),
            "issue-3".to_owned()
        ]
    );
    assert_eq!(
        placements::get(&db, "issue-1")
            .await
            .expect("get")
            .expect("row")
            .position,
        1.0
    );
    assert_eq!(placements::get(&db, "issue-99").await.expect("get"), None);
}

#[tokio::test]
async fn place_moves_an_existing_placement() {
    let db = memory_db().await;
    let clients = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");
    let internal = buckets::create(&db, None, "Internal", now())
        .await
        .expect("create");

    placements::append(&db, "issue-1", Some(clients.id), now())
        .await
        .expect("place");
    placements::append(&db, "issue-2", Some(clients.id), now())
        .await
        .expect("place");
    placements::append(&db, "issue-3", Some(clients.id), now())
        .await
        .expect("place");

    // Drag "issue-2" between "issue-1" and "issue-3" in another bucket.
    let position = position::between(Some(1.0), Some(3.0)).expect("room");
    placements::place(&db, "issue-2", Some(internal.id), position, at(90))
        .await
        .expect("move");

    assert_eq!(
        placements::in_bucket(&db, Some(clients.id))
            .await
            .expect("clients")
            .iter()
            .map(|placement| placement.issue_id.as_str())
            .collect::<Vec<_>>(),
        vec!["issue-1", "issue-3"]
    );
    let moved = placements::in_bucket(&db, Some(internal.id))
        .await
        .expect("internal");
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].issue_id, "issue-2");
    assert_eq!(moved[0].position, 2.0);
    assert_eq!(moved[0].placed_at, at(90));
    assert_eq!(
        placements::list(&db).await.expect("list").len(),
        3,
        "no duplicate rows"
    );
}

#[tokio::test]
async fn reorder_renumbers_a_bucket() {
    let db = memory_db().await;
    placements::append(&db, "issue-1", None, now())
        .await
        .expect("place");
    placements::append(&db, "issue-2", None, now())
        .await
        .expect("place");
    placements::append(&db, "issue-3", None, now())
        .await
        .expect("place");

    let moved = placements::reorder(
        &db,
        None,
        &[
            "issue-3".to_owned(),
            "issue-1".to_owned(),
            "issue-2".to_owned(),
        ],
        at(90),
    )
    .await
    .expect("reorder");
    assert_eq!(moved, 3);

    let roots = placements::in_bucket(&db, None).await.expect("root");
    assert_eq!(
        roots
            .iter()
            .map(|placement| placement.issue_id.as_str())
            .collect::<Vec<_>>(),
        vec!["issue-3", "issue-1", "issue-2"]
    );
    assert_eq!(
        roots
            .iter()
            .map(|placement| placement.position)
            .collect::<Vec<_>>(),
        vec![1.0, 2.0, 3.0]
    );

    // Ids that are not in that bucket are ignored.
    let moved = placements::reorder(&db, None, &["issue-1".to_owned()], now())
        .await
        .expect("reorder one");
    assert_eq!(moved, 1);
}

#[tokio::test]
async fn remove_moves_a_sequence_back_to_triage() {
    let db = memory_db().await;
    placements::append(&db, "issue-1", None, now())
        .await
        .expect("place");

    assert!(placements::remove(&db, "issue-1").await.expect("remove"));
    assert!(
        !placements::remove(&db, "issue-1")
            .await
            .expect("remove again")
    );
    assert!(
        placements::placed_issue_ids(&db)
            .await
            .expect("ids")
            .is_empty()
    );
    assert_eq!(placements::append_position(&[], None), 1.0);
}

#[tokio::test]
async fn discard_and_undo() {
    let db = memory_db().await;

    let discarded = discards::discard(&db, "issue-1", Some("later"), at(10))
        .await
        .expect("discard");
    assert_eq!(discarded.issue_id, "issue-1");
    assert_eq!(discarded.reason.as_deref(), Some("later"));
    assert_eq!(discarded.discarded_at, at(10));
    assert!(
        discards::is_discarded(&db, "issue-1")
            .await
            .expect("is discarded")
    );
    assert!(
        !discards::is_discarded(&db, "issue-2")
            .await
            .expect("is discarded")
    );

    // Discarding again refreshes instead of failing.
    let again = discards::discard(&db, "issue-1", None, at(20))
        .await
        .expect("discard again");
    assert_eq!(again.discarded_at, at(20));
    assert_eq!(again.reason, None);
    assert_eq!(discards::list(&db).await.expect("list").len(), 1);

    discards::discard(&db, "issue-2", None, at(30))
        .await
        .expect("discard 2");
    let list = discards::list(&db).await.expect("list");
    assert_eq!(
        list.iter()
            .map(|row| row.issue_id.as_str())
            .collect::<Vec<_>>(),
        vec!["issue-2", "issue-1"],
        "most recently discarded first"
    );
    assert_eq!(
        discards::discarded_issue_ids(&db).await.expect("ids"),
        vec!["issue-1".to_owned(), "issue-2".to_owned()]
    );

    assert!(discards::undo(&db, "issue-1").await.expect("undo"));
    assert!(!discards::undo(&db, "issue-1").await.expect("undo again"));
    assert!(
        !discards::is_discarded(&db, "issue-1")
            .await
            .expect("is discarded")
    );
    assert_eq!(
        discards::discarded_issue_ids(&db).await.expect("ids"),
        vec!["issue-2".to_owned()]
    );
}
