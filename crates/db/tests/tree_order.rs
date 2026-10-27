//! `tree` repository: the sibling order buckets and placements share.

mod common;

use autosched_db::migration::{Migrator, MigratorTrait};
use autosched_db::position;
use autosched_db::repo::tree::{self, ChildRef, reorder};
use autosched_db::repo::{buckets, placements};
use autosched_db::testing::memory_db;
use common::{at, now};
use sea_orm::{ConnectionTrait, Database};

/// The positions of the children of `parent_id` (`None` = the implicit root),
/// from both tables, in queue order.
async fn positions(db: &impl ConnectionTrait, parent_id: Option<i32>) -> Vec<f64> {
    let mut positions: Vec<f64> = buckets::children(db, parent_id)
        .await
        .expect("buckets")
        .into_iter()
        .map(|bucket| bucket.position)
        .chain(
            placements::in_bucket(db, parent_id)
                .await
                .expect("placements")
                .into_iter()
                .map(|placement| placement.position),
        )
        .collect();
    positions.sort_by(f64::total_cmp);
    positions
}

/// Assert the invariant of `docs/spec/04` §Inputs for one bucket: its child
/// buckets and its placements hold one position each.
async fn assert_one_position_space(db: &impl ConnectionTrait, parent_id: Option<i32>) {
    let positions = positions(db, parent_id).await;
    let mut deduped = positions.clone();
    deduped.dedup();
    assert_eq!(
        deduped, positions,
        "the children of {parent_id:?} share a position: {positions:?}"
    );
}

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

/// Every write that puts a child into a parent numbers it in the parent's one
/// position space (spec 04 §Inputs).
#[tokio::test]
async fn create_and_append_share_the_queue_of_the_implicit_root() {
    let db = memory_db().await;
    let clients = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");
    let placed = placements::append(&db, "issue-1", None, now())
        .await
        .expect("append");
    let internal = buckets::create(&db, None, "Internal", now())
        .await
        .expect("create");

    assert_eq!(clients.position, 1.0);
    assert_eq!(
        placed.position, 2.0,
        "the placement goes after the bucket, not beside it"
    );
    assert_eq!(internal.position, 3.0);
    assert_eq!(tree::append_position(&db, None).await.expect("next"), 4.0);

    // A drop between two children takes the midpoint of its neighbours, of
    // either table.
    let between = position::between(Some(clients.position), Some(placed.position)).expect("room");
    let dropped = placements::place(&db, "issue-2", None, between, now())
        .await
        .expect("place between");
    assert_eq!(dropped.position, 1.5);
    assert_eq!(positions(&db, None).await, vec![1.0, 1.5, 2.0, 3.0]);
    assert_one_position_space(&db, None).await;
}

/// Moving a bucket appends it after every child of the new parent, placements
/// included.
#[tokio::test]
async fn move_bucket_appends_after_the_placements_of_the_parent() {
    let db = memory_db().await;
    let clients = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");
    placements::append(&db, "issue-1", Some(clients.id), now())
        .await
        .expect("append");
    placements::append(&db, "issue-2", Some(clients.id), now())
        .await
        .expect("append");
    let internal = buckets::create(&db, None, "Internal", now())
        .await
        .expect("create");

    let moved = buckets::move_bucket(&db, internal.id, Some(clients.id), now())
        .await
        .expect("move");
    assert_eq!(
        moved.position, 3.0,
        "the two placements already hold 1.0 and 2.0"
    );
    assert_one_position_space(&db, Some(clients.id)).await;
}

/// A drop between two rows takes the midpoint of its neighbours of *both*
/// tables, so it never lands on one of them.
#[tokio::test]
async fn a_drop_between_two_children_stays_free() {
    let db = memory_db().await;
    let root = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");
    let placed = placements::append(&db, "issue-1", None, now())
        .await
        .expect("append");
    let moved = buckets::create(&db, None, "Internal", now())
        .await
        .expect("create");

    // Drop "Internal" between "Clients" (1.0) and "issue-1" (2.0).
    let between = position::between(Some(root.position), Some(placed.position)).expect("room");
    assert_eq!(between, 1.5);
    let dropped = buckets::move_bucket_to(&db, moved.id, None, between, now())
        .await
        .expect("move between");
    assert_eq!(dropped.position, 1.5);
    assert_eq!(
        tree::children(&db, None).await.expect("children"),
        vec![
            ChildRef::Bucket(root.id),
            ChildRef::Bucket(moved.id),
            ChildRef::Placement("issue-1".to_owned()),
        ]
    );
    assert_one_position_space(&db, None).await;
}

/// Deleting a bucket re-parents its children: they keep their order and take
/// positions after the children the parent already had.
#[tokio::test]
async fn delete_appends_the_reparented_children_to_the_parents_queue() {
    let db = memory_db().await;
    let clients = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");
    let primagaz = buckets::create(&db, Some(clients.id), "Primagaz", now())
        .await
        .expect("create");
    let food = buckets::create(&db, Some(clients.id), "Food@Home", now())
        .await
        .expect("create");
    placements::append(&db, "issue-1", Some(primagaz.id), now())
        .await
        .expect("append");
    placements::append(&db, "issue-2", Some(clients.id), now())
        .await
        .expect("append");

    // Clients: Primagaz (1.0), Food@Home (2.0), issue-2 (3.0). Deleting
    // Primagaz moves issue-1 to the end of Clients' queue.
    buckets::delete(&db, primagaz.id, now())
        .await
        .expect("delete");

    assert_eq!(positions(&db, Some(clients.id)).await, vec![2.0, 3.0, 4.0]);
    assert_eq!(
        tree::children(&db, Some(clients.id))
            .await
            .expect("children"),
        vec![
            ChildRef::Bucket(food.id),
            ChildRef::Placement("issue-2".to_owned()),
            ChildRef::Placement("issue-1".to_owned()),
        ]
    );
    assert_one_position_space(&db, Some(clients.id)).await;
    assert_one_position_space(&db, None).await;
}

/// The migration renumbers the rows two index spaces left behind, keeping the
/// order the tree showed (`docs/spec/04` §Inputs).
#[tokio::test]
async fn the_renumbering_migration_keeps_the_order_and_one_position_space() {
    let db = Database::connect("sqlite::memory:")
        .await
        .expect("an in-memory sqlite database");
    // The schema as the two-space version wrote it.
    Migrator::up(&db, Some(2)).await.expect("migrate up to #2");
    let timestamp = "2027-01-15T08:00:00+00:00";
    for (id, parent_id, position) in [(1, "NULL", 1.0), (2, "1", 1.0), (3, "NULL", 2.0)] {
        db.execute_unprepared(&format!(
            "INSERT INTO bucket (id, parent_id, name, weight, position, created_at, updated_at)
             VALUES ({id}, {parent_id}, 'Bucket {id}', 10, {position}, '{timestamp}', '{timestamp}')"
        ))
        .await
        .expect("insert a bucket");
    }
    // The children of Bucket 1 and of the root, two rows per position: a bucket
    // and a placement, the tie the tree order broke by kind.
    db.execute_unprepared(&format!(
        "INSERT INTO placement (issue_id, bucket_id, position, placed_at)
         VALUES ('issue-1', 1, 1.0, '{timestamp}'), ('issue-2', NULL, 1.0, '{timestamp}'),
                ('issue-3', 2, 2.0, '{timestamp}')"
    ))
    .await
    .expect("insert placements");

    let before = (
        tree::children(&db, None).await.expect("root order"),
        tree::children(&db, Some(1)).await.expect("Bucket 1 order"),
    );
    assert_eq!(
        before.0,
        vec![
            ChildRef::Bucket(1),
            ChildRef::Placement("issue-2".to_owned()),
            ChildRef::Bucket(3),
        ],
        "the tree shows a bucket before a placement of the same position"
    );

    Migrator::up(&db, None)
        .await
        .expect("apply the renumbering");

    assert_eq!(positions(&db, None).await, vec![1.0, 2.0, 3.0]);
    assert_eq!(positions(&db, Some(1)).await, vec![1.0, 2.0]);
    assert_eq!(positions(&db, Some(2)).await, vec![1.0]);
    assert_one_position_space(&db, None).await;
    assert_one_position_space(&db, Some(1)).await;
    assert_eq!(
        (
            tree::children(&db, None).await.expect("root order"),
            tree::children(&db, Some(1)).await.expect("Bucket 1 order"),
        ),
        before,
        "the renumbering kept the order the user saw"
    );
}
