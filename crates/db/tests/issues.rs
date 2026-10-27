//! `issue` / `issue_relation` repositories.

mod common;

use autosched_db::repo::{issues, relations};
use autosched_db::testing::memory_db;
use common::{at, blocks, issue};

#[tokio::test]
async fn upsert_inserts_then_updates() {
    let db = memory_db().await;

    let row = issue("id-1", "KFF-1");
    issues::upsert(&db, &row).await.expect("insert");
    assert_eq!(issues::count(&db).await.expect("count"), 1);
    assert_eq!(
        issues::get(&db, "id-1").await.expect("get"),
        Some(row.clone())
    );

    let mut updated = row.clone();
    updated.title = "Renamed".to_owned();
    updated.state_type = "started".to_owned();
    updated.synced_at = at(60);
    issues::upsert(&db, &updated).await.expect("update");

    assert_eq!(
        issues::count(&db).await.expect("count"),
        1,
        "upsert must not duplicate"
    );
    let stored = issues::get(&db, "id-1").await.expect("get").expect("row");
    assert_eq!(stored.title, "Renamed");
    assert_eq!(stored.state_type, "started");
    assert_eq!(stored.synced_at, at(60));
}

#[tokio::test]
async fn upsert_many_and_lookups() {
    let db = memory_db().await;
    let rows = vec![issue("id-1", "KFF-1"), issue("id-2", "KFF-2")];
    assert_eq!(issues::upsert_many(&db, &rows).await.expect("batch"), 2);
    assert_eq!(issues::count(&db).await.expect("count"), 2);

    // Re-running the batch updates in place.
    assert_eq!(
        issues::upsert_many(&db, &rows).await.expect("batch again"),
        2
    );
    assert_eq!(issues::count(&db).await.expect("count"), 2);

    assert_eq!(
        issues::get_by_identifier(&db, "KFF-2")
            .await
            .expect("by identifier")
            .expect("row")
            .id,
        "id-2"
    );
    assert_eq!(
        issues::get_by_identifier(&db, "NOPE-1")
            .await
            .expect("by identifier"),
        None
    );

    let list = issues::list(&db).await.expect("list");
    assert_eq!(
        list.iter()
            .map(|row| row.identifier.as_str())
            .collect::<Vec<_>>(),
        vec!["KFF-1", "KFF-2"]
    );
}

#[tokio::test]
async fn upsert_many_is_atomic() {
    let db = memory_db().await;
    // Two rows with the same identifier: the batch must fail and write
    // nothing at all.
    let rows = vec![issue("id-1", "KFF-1"), issue("id-2", "KFF-1")];
    assert!(issues::upsert_many(&db, &rows).await.is_err());
    assert_eq!(issues::count(&db).await.expect("count"), 0);
}

#[tokio::test]
async fn delete_removes_one_issue() {
    let db = memory_db().await;
    issues::upsert(&db, &issue("id-1", "KFF-1"))
        .await
        .expect("insert");

    assert!(issues::delete(&db, "id-1").await.expect("delete"));
    assert!(!issues::delete(&db, "id-1").await.expect("delete again"));
    assert_eq!(issues::count(&db).await.expect("count"), 0);
}

#[tokio::test]
async fn load_graph_data_returns_issues_and_relations() {
    let db = memory_db().await;

    let mut parent = issue("id-1", "KFF-1");
    parent.parent_id = None;
    let mut child = issue("id-2", "KFF-2");
    child.parent_id = Some("id-1".to_owned());
    let mut blocker = issue("id-3", "KFF-3");
    blocker.state_type = "started".to_owned();
    issues::upsert_many(&db, &[parent, child, blocker])
        .await
        .expect("issues");

    relations::upsert(&db, &blocks("rel-1", "id-3", "id-2"))
        .await
        .expect("relation");

    let data = issues::load_graph_data(&db).await.expect("graph data");
    assert_eq!(data.issues.len(), 3);
    assert_eq!(data.relations.len(), 1);
    assert_eq!(data.relations[0].relation_type, "blocks");
    assert!(
        data.issues
            .iter()
            .any(|row| row.id == "id-2" && row.parent_id.as_deref() == Some("id-1"))
    );
}

#[tokio::test]
async fn relations_upsert_query_and_delete() {
    let db = memory_db().await;
    issues::upsert_many(&db, &[issue("id-1", "KFF-1"), issue("id-2", "KFF-2")])
        .await
        .expect("issues");

    let relation = blocks("rel-1", "id-1", "id-2");
    relations::upsert(&db, &relation).await.expect("insert");
    relations::upsert(&db, &relation)
        .await
        .expect("upsert again");
    assert_eq!(relations::list(&db).await.expect("list").len(), 1);

    assert_eq!(
        relations::outgoing(&db, "id-1")
            .await
            .expect("outgoing")
            .len(),
        1
    );
    assert_eq!(
        relations::outgoing(&db, "id-2")
            .await
            .expect("outgoing")
            .len(),
        0
    );
    assert_eq!(
        relations::incoming(&db, "id-2")
            .await
            .expect("incoming")
            .len(),
        1
    );
    assert_eq!(
        relations::blockers_of(&db, "id-2")
            .await
            .expect("blockers")
            .len(),
        1
    );
    assert_eq!(
        relations::blockers_of(&db, "id-1")
            .await
            .expect("blockers")
            .len(),
        0
    );

    // A `related` relation is not a blocker.
    relations::upsert(
        &db,
        &autosched_db::row::IssueRelationRow {
            id: "rel-2".to_owned(),
            issue_id: "id-1".to_owned(),
            related_issue_id: "id-2".to_owned(),
            relation_type: "related".to_owned(),
        },
    )
    .await
    .expect("insert related");
    assert_eq!(
        relations::blockers_of(&db, "id-2")
            .await
            .expect("blockers")
            .len(),
        1
    );

    assert_eq!(
        relations::delete_for_issue(&db, "id-2")
            .await
            .expect("delete for issue"),
        2
    );
    assert!(relations::list(&db).await.expect("list").is_empty());
    assert!(
        !relations::delete(&db, "rel-1")
            .await
            .expect("delete missing")
    );
}

#[tokio::test]
async fn more_relations_than_one_insert_batch() {
    let db = memory_db().await;
    let rows: Vec<_> = (0..150)
        .map(|i| {
            let mut row = blocks(&format!("rel-{i}"), "id-1", &format!("id-{i}"));
            row.related_issue_id = format!("id-{i}");
            row
        })
        .collect();
    assert_eq!(
        relations::upsert_many(&db, &rows).await.expect("batch"),
        150
    );
    assert_eq!(relations::list(&db).await.expect("list").len(), 150);
}
