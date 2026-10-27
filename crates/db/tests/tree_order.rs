//! `tree` repository: the sibling order buckets and placements share.

mod common;

use autosched_db::repo::tree::{ChildRef, reorder};
use autosched_db::repo::{buckets, placements};
use autosched_db::testing::memory_db;
use common::{at, now};

#[tokio::test]
async fn reorder_numbers_both_tables_in_one_index_space() {
    let db = memory_db().await;
    let first = buckets::create(&db, None, "First", now())
        .await
        .expect("create");
    let second = buckets::create(&db, None, "Second", now())
        .await
        .expect("create");
    placements::append(&db, "issue-1", None, now())
        .await
        .expect("place");
    placements::append(&db, "issue-2", None, now())
        .await
        .expect("place");

    // A placement between the two buckets, then another after both (spec 04
    // §Inputs: buckets and placements share one position space).
    reorder(
        &db,
        None,
        &[
            ChildRef::Bucket(first.id),
            ChildRef::Placement("issue-1".to_owned()),
            ChildRef::Bucket(second.id),
            ChildRef::Placement("issue-2".to_owned()),
        ],
        at(90),
    )
    .await
    .expect("reorder");

    let root_buckets = buckets::children(&db, None).await.expect("buckets");
    assert_eq!(
        root_buckets
            .iter()
            .map(|bucket| (bucket.name.as_str(), bucket.position))
            .collect::<Vec<_>>(),
        vec![("First", 1.0), ("Second", 3.0)]
    );
    let root_placements = placements::in_bucket(&db, None).await.expect("placements");
    assert_eq!(
        root_placements
            .iter()
            .map(|placement| (placement.issue_id.as_str(), placement.position))
            .collect::<Vec<_>>(),
        vec![("issue-1", 2.0), ("issue-2", 4.0)]
    );
    assert_eq!(root_placements[0].placed_at, at(90));
}

#[tokio::test]
async fn reorder_moves_the_row_it_numbers() {
    let db = memory_db().await;
    let root = buckets::create(&db, None, "Root", now())
        .await
        .expect("create");
    let placed = placements::append(&db, "issue-1", None, now())
        .await
        .expect("place");
    assert_eq!(placed.bucket_id, None);

    reorder(
        &db,
        Some(root.id),
        &[ChildRef::Placement("issue-1".to_owned())],
        at(90),
    )
    .await
    .expect("reorder");

    let moved = placements::in_bucket(&db, Some(root.id))
        .await
        .expect("inside Root");
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].issue_id, "issue-1");
    assert_eq!(moved[0].position, 1.0);
    assert_eq!(moved[0].placed_at, at(90));
    assert!(
        placements::in_bucket(&db, None)
            .await
            .expect("root")
            .is_empty(),
        "the row left the implicit root"
    );
}

#[tokio::test]
async fn reorder_moves_a_bucket_and_its_placement_in_one_transaction() {
    let db = memory_db().await;
    let outside = buckets::create(&db, None, "Outside", now())
        .await
        .expect("create");
    let root = buckets::create(&db, None, "Root", now())
        .await
        .expect("create");
    placements::append(&db, "issue-1", Some(outside.id), now())
        .await
        .expect("place");

    reorder(
        &db,
        Some(root.id),
        &[
            ChildRef::Placement("issue-1".to_owned()),
            ChildRef::Bucket(outside.id),
        ],
        now(),
    )
    .await
    .expect("reorder");

    let children = buckets::children(&db, Some(root.id))
        .await
        .expect("children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, outside.id);
    assert_eq!(children[0].position, 2.0, "the bucket took its slot");
    let inside = placements::in_bucket(&db, Some(root.id))
        .await
        .expect("inside Root");
    assert_eq!(inside.len(), 1);
    assert_eq!(inside[0].issue_id, "issue-1");
    assert!(
        placements::in_bucket(&db, Some(outside.id))
            .await
            .expect("inside Outside")
            .is_empty(),
        "the placement left the bucket it was in"
    );
}
