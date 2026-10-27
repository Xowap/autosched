//! `bucket` repository: CRUD, weights, moves (cycle prevention), deletion
//! (re-parenting) and fractional positions.

mod common;

use autosched_db::repo::{buckets, placements};
use autosched_db::testing::memory_db;
use autosched_db::{Error, position};
use common::{at, now};

#[tokio::test]
async fn create_lists_children_in_position_order() {
    let db = memory_db().await;
    let clients = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");
    let internal = buckets::create(&db, None, "Internal", now())
        .await
        .expect("create");
    let primagaz = buckets::create(&db, Some(clients.id), "Primagaz", now())
        .await
        .expect("create child");

    assert_eq!(
        clients.weight,
        buckets::DEFAULT_WEIGHT,
        "spec default is 10"
    );
    assert_eq!(clients.position, 1.0);
    assert_eq!(internal.position, 2.0);
    assert_eq!(primagaz.parent_id, Some(clients.id));
    assert_eq!(primagaz.position, 1.0, "first child of a bucket");

    let roots = buckets::children(&db, None).await.expect("roots");
    assert_eq!(
        roots
            .iter()
            .map(|bucket| bucket.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Clients", "Internal"]
    );

    let children = buckets::children(&db, Some(clients.id))
        .await
        .expect("children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, primagaz.id);

    assert_eq!(buckets::list(&db).await.expect("list").len(), 3);
    assert_eq!(
        buckets::get(&db, internal.id)
            .await
            .expect("get")
            .expect("row")
            .name,
        "Internal"
    );
    assert_eq!(buckets::get(&db, 999).await.expect("get"), None);
    assert!(matches!(
        buckets::require(&db, 999).await,
        Err(Error::BucketNotFound(999))
    ));
}

#[tokio::test]
async fn rename_and_set_weight_update_the_timestamp() {
    let db = memory_db().await;
    let bucket = buckets::create(&db, None, "Clients", at(0))
        .await
        .expect("create");

    let renamed = buckets::rename(&db, bucket.id, "Clients 2027", at(30))
        .await
        .expect("rename");
    assert_eq!(renamed.name, "Clients 2027");
    assert_eq!(renamed.created_at, at(0));
    assert_eq!(renamed.updated_at, at(30));

    let weighted = buckets::set_weight(&db, bucket.id, 0, at(60))
        .await
        .expect("weight 0");
    assert_eq!(weighted.weight, 0, "0 kills the bucket but is allowed");
    let weighted = buckets::set_weight(&db, bucket.id, 1000, at(60))
        .await
        .expect("weight 1000");
    assert_eq!(weighted.weight, 1000);
}

#[tokio::test]
async fn set_weight_rejects_out_of_range_values() {
    let db = memory_db().await;
    let bucket = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");

    for weight in [-1, 1001, i32::MAX] {
        assert!(
            matches!(
                buckets::set_weight(&db, bucket.id, weight, now()).await,
                Err(Error::InvalidWeight(w)) if w == weight
            ),
            "weight {weight} must be refused before touching the database"
        );
    }
    assert_eq!(
        buckets::require(&db, bucket.id).await.expect("row").weight,
        buckets::DEFAULT_WEIGHT
    );
}

#[tokio::test]
async fn move_bucket_appends_and_refuses_cycles() {
    let db = memory_db().await;
    let clients = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");
    let internal = buckets::create(&db, None, "Internal", now())
        .await
        .expect("create");
    let kerfufoo = buckets::create(&db, Some(clients.id), "Kerfufoo", now())
        .await
        .expect("create");
    let deep = buckets::create(&db, Some(kerfufoo.id), "Deep", now())
        .await
        .expect("create");

    // Into itself, and into any descendant: refused, nothing changes.
    for target in [clients.id, kerfufoo.id, deep.id] {
        let error = buckets::move_bucket(&db, clients.id, Some(target), now()).await;
        assert!(
            matches!(error, Err(Error::BucketCycle { bucket, target: t }) if bucket == clients.id && t == target),
            "moving {clients:?} into {target} must be a cycle error, got {error:?}"
        );
    }
    let unchanged = buckets::require(&db, clients.id).await.expect("row");
    assert_eq!(unchanged.parent_id, None);
    assert_eq!(unchanged.position, 1.0);

    // Moving under a sibling appends last.
    let moved = buckets::move_bucket(&db, kerfufoo.id, Some(internal.id), now())
        .await
        .expect("move");
    assert_eq!(moved.parent_id, Some(internal.id));
    assert_eq!(moved.position, 1.0);
    assert_eq!(
        buckets::children(&db, Some(clients.id))
            .await
            .expect("children")
            .len(),
        0
    );

    // Moving to the root appends last among roots.
    let moved = buckets::move_bucket(&db, kerfufoo.id, None, now())
        .await
        .expect("move to root");
    assert_eq!(moved.parent_id, None);
    assert_eq!(moved.position, 3.0);

    // The subtree of the moved bucket travelled with it.
    assert_eq!(
        buckets::subtree_ids(&buckets::list(&db).await.expect("list"), kerfufoo.id),
        vec![deep.id]
    );
    // And moving a bucket that is not an ancestor of anything involved is
    // fine: "Clients" now has no children left.
    buckets::move_bucket(&db, clients.id, Some(internal.id), now())
        .await
        .expect("clients under internal");
}

#[tokio::test]
async fn move_bucket_to_uses_an_explicit_position() {
    let db = memory_db().await;
    let clients = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");
    let internal = buckets::create(&db, None, "Internal", now())
        .await
        .expect("create");
    let someday = buckets::create(&db, None, "Someday", now())
        .await
        .expect("create");

    // Drop "Someday" between "Clients" (1.0) and "Internal" (2.0).
    buckets::move_bucket_to(&db, someday.id, None, 1.5, now())
        .await
        .expect("move between");
    assert_eq!(
        buckets::children(&db, None)
            .await
            .expect("roots")
            .iter()
            .map(|bucket| bucket.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Clients", "Someday", "Internal"]
    );
    assert_eq!(clients.position, 1.0);
    assert_eq!(internal.position, 2.0);
}

#[tokio::test]
async fn positions_leave_room_for_insert_between() {
    let db = memory_db().await;
    let first = buckets::create(&db, None, "First", now())
        .await
        .expect("create");
    let second = buckets::create(&db, None, "Second", now())
        .await
        .expect("create");
    let between = position::between(Some(first.position), Some(second.position)).expect("room");
    assert_eq!(between, 1.5);

    let middle = buckets::create(&db, None, "Middle", now())
        .await
        .expect("create");
    buckets::move_bucket_to(&db, middle.id, None, between, now())
        .await
        .expect("move");
    assert_eq!(
        buckets::children(&db, None)
            .await
            .expect("roots")
            .iter()
            .map(|bucket| bucket.id)
            .collect::<Vec<_>>(),
        vec![first.id, middle.id, second.id]
    );

    // Renumbering recovers room when the fractional space is exhausted.
    let tiny = buckets::create(&db, None, "Tiny", now())
        .await
        .expect("create");
    buckets::move_bucket_to(&db, tiny.id, None, first.position + f64::EPSILON, now())
        .await
        .expect("move");
    let roots = buckets::children(&db, None).await.expect("roots");
    let reordered: Vec<i32> = roots.iter().map(|bucket| bucket.id).collect();
    assert_eq!(
        buckets::reorder(&db, None, &reordered, now())
            .await
            .expect("reorder"),
        roots.len() as u64
    );
    assert_eq!(
        buckets::children(&db, None)
            .await
            .expect("roots")
            .iter()
            .map(|bucket| bucket.position)
            .collect::<Vec<_>>(),
        vec![1.0, 2.0, 3.0, 4.0]
    );
}

#[tokio::test]
async fn reorder_renumbers_in_the_given_order() {
    let db = memory_db().await;
    let a = buckets::create(&db, None, "A", now())
        .await
        .expect("create");
    let b = buckets::create(&db, None, "B", now())
        .await
        .expect("create");
    let c = buckets::create(&db, None, "C", now())
        .await
        .expect("create");

    assert_eq!(
        buckets::reorder(&db, None, &[c.id, a.id, b.id], at(90))
            .await
            .expect("reorder"),
        3
    );
    let roots = buckets::children(&db, None).await.expect("roots");
    assert_eq!(
        roots
            .iter()
            .map(|bucket| bucket.name.as_str())
            .collect::<Vec<_>>(),
        vec!["C", "A", "B"]
    );
    assert_eq!(
        roots
            .iter()
            .map(|bucket| bucket.position)
            .collect::<Vec<_>>(),
        vec![1.0, 2.0, 3.0]
    );
    assert!(roots.iter().all(|bucket| bucket.updated_at == at(90)));
}

#[tokio::test]
async fn delete_reparents_children_buckets_and_placements() {
    let db = memory_db().await;
    let parent = buckets::create(&db, None, "Clients", now())
        .await
        .expect("create");
    let doomed = buckets::create(&db, Some(parent.id), "Primagaz", now())
        .await
        .expect("create");
    let grandchild = buckets::create(&db, Some(doomed.id), "Sub", now())
        .await
        .expect("create");
    placements::append(&db, "issue-1", Some(doomed.id), now())
        .await
        .expect("place 1");
    placements::append(&db, "issue-2", Some(doomed.id), now())
        .await
        .expect("place 2");
    placements::append(&db, "issue-3", Some(parent.id), now())
        .await
        .expect("place 3");

    let deletion = buckets::delete(&db, doomed.id, now())
        .await
        .expect("delete");
    assert_eq!(deletion.children_moved, 1);
    assert_eq!(deletion.placements_moved, 2);

    assert_eq!(buckets::get(&db, doomed.id).await.expect("get"), None);
    assert_eq!(
        buckets::require(&db, grandchild.id)
            .await
            .expect("grandchild")
            .parent_id,
        Some(parent.id),
        "the child bucket moved to the deleted bucket's parent"
    );
    let moved: Vec<String> = placements::in_bucket(&db, Some(parent.id))
        .await
        .expect("placements")
        .into_iter()
        .map(|placement| placement.issue_id)
        .collect();
    assert_eq!(moved.len(), 3);
    assert!(moved.contains(&"issue-1".to_owned()));
    assert!(moved.contains(&"issue-2".to_owned()));

    // Deleting a childless bucket just removes it.
    let empty = buckets::create(&db, None, "Empty", now())
        .await
        .expect("create");
    assert_eq!(
        buckets::delete(&db, empty.id, now()).await.expect("delete"),
        buckets::BucketDeletion::default()
    );
    assert!(matches!(
        buckets::delete(&db, empty.id, now()).await,
        Err(Error::BucketNotFound(_))
    ));
}

#[tokio::test]
async fn delete_of_a_bucket_with_only_children_buckets_is_atomic() {
    let db = memory_db().await;
    let root = buckets::create(&db, None, "Root", now())
        .await
        .expect("create");
    let middle = buckets::create(&db, Some(root.id), "Middle", now())
        .await
        .expect("create");
    let leaf = buckets::create(&db, Some(middle.id), "Leaf", now())
        .await
        .expect("create");

    let deletion = buckets::delete(&db, middle.id, now())
        .await
        .expect("delete");
    assert_eq!(
        deletion,
        buckets::BucketDeletion {
            children_moved: 1,
            placements_moved: 0
        }
    );
    assert_eq!(
        buckets::ancestors(&buckets::list(&db).await.expect("list"), leaf.id),
        vec![root.id]
    );
}
