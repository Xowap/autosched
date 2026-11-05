//! `issue` / `issue_relation` repositories.

mod common;

use autosched_core::issue::{GraphConfig, StateType};
use autosched_db::repo::{issues, relations};
use autosched_db::testing::memory_db;
use autosched_db::{Error, row::IssueRelationRow};
use common::{at, blocks, issue};

fn config() -> GraphConfig {
    GraphConfig {
        me: vec!["user-me".to_owned()],
        review_state_names: vec!["In Review".to_owned()],
        hard_deadline_label: "Hard Deadline".to_owned(),
    }
}

#[tokio::test]
async fn upsert_inserts_then_updates() {
    let db = memory_db().await;

    let row = issue("id-1", "KFF-1");
    issues::upsert(&db, &row).await.expect("insert");
    assert_eq!(issues::list(&db).await.expect("list").len(), 1);
    assert_eq!(
        issues::get(&db, "id-1").await.expect("get"),
        Some(row.clone())
    );

    let mut updated = row.clone();
    updated.title = "Renamed".to_owned();
    updated.state_type = "started".to_owned();
    updated.synced_at = at(60);
    issues::upsert(&db, &updated).await.expect("update");

    let stored = issues::get(&db, "id-1").await.expect("get").expect("row");
    assert_eq!(stored.title, "Renamed");
    assert_eq!(stored.state_type, "started");
    assert_eq!(stored.synced_at, at(60));
    assert_eq!(
        issues::list(&db).await.expect("list").len(),
        1,
        "upsert must not duplicate"
    );
}

#[tokio::test]
async fn upsert_many_and_lookups() {
    let db = memory_db().await;
    let rows = vec![issue("id-1", "KFF-1"), issue("id-2", "KFF-2")];
    assert_eq!(issues::upsert_many(&db, &rows).await.expect("batch"), 2);

    // Re-running the batch updates in place.
    assert_eq!(
        issues::upsert_many(&db, &rows).await.expect("batch again"),
        2
    );
    assert_eq!(issues::list(&db).await.expect("list").len(), 2);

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
    assert!(issues::list(&db).await.expect("list").is_empty());
}

#[tokio::test]
async fn relations_upsert_and_list() {
    let db = memory_db().await;
    let relation = blocks("rel-1", "id-1", "id-2");
    relations::upsert(&db, &relation).await.expect("insert");
    relations::upsert(&db, &relation)
        .await
        .expect("upsert again");
    assert_eq!(relations::list(&db).await.expect("list").len(), 1);

    relations::upsert_many(
        &db,
        &[
            blocks("rel-2", "id-1", "id-3"),
            blocks("rel-3", "id-3", "id-1"),
        ],
    )
    .await
    .expect("batch");
    assert_eq!(relations::list(&db).await.expect("list").len(), 3);
}

#[tokio::test]
async fn more_relations_than_one_insert_batch() {
    let db = memory_db().await;
    let rows: Vec<_> = (0..150)
        .map(|i| blocks(&format!("rel-{i}"), "id-1", &format!("id-{i}")))
        .collect();
    assert_eq!(
        relations::upsert_many(&db, &rows).await.expect("batch"),
        150
    );
    assert_eq!(relations::list(&db).await.expect("list").len(), 150);
}

#[tokio::test]
async fn load_issue_graph_converts_the_cache_to_core_types() {
    let db = memory_db().await;

    let mut parent = issue("id-1", "KFF-1");
    parent.state_type = "started".to_owned();
    parent.labels_json = r#"["Hard Deadline","backend"]"#.to_owned();
    parent.priority = 1;
    parent.archived_at = Some(at(5));
    let mut child = issue("id-2", "KFF-2");
    child.parent_id = Some("id-1".to_owned());
    let mut blocker = issue("id-3", "KFF-3");
    blocker.state_type = "completed".to_owned();
    blocker.completed_at = Some(at(9));
    let mut canceled = issue("id-4", "KFF-4");
    canceled.state_type = "canceled".to_owned();
    canceled.canceled_at = Some(at(8));
    issues::upsert_many(&db, &[parent, child, blocker, canceled])
        .await
        .expect("issues");

    // `blocks`: id-3 blocks id-2; a `related` relation is not a blocker.
    relations::upsert(&db, &blocks("rel-1", "id-3", "id-2"))
        .await
        .expect("relation");
    relations::upsert(
        &db,
        &IssueRelationRow {
            relation_type: "related".to_owned(),
            ..blocks("rel-2", "id-1", "id-2")
        },
    )
    .await
    .expect("relation");

    let graph = issues::load_issue_graph(&db, &config())
        .await
        .expect("graph");

    assert_eq!(graph.nodes().count(), 4);
    assert_eq!(graph.config(), &config());
    assert_eq!(
        graph.children_of("id-1"),
        vec!["id-2".to_owned()],
        "the cached parent/child link survives"
    );

    let node = graph.node("id-1").expect("node");
    assert_eq!(node.state_type, StateType::Started);
    assert_eq!(node.priority, 1);
    assert_eq!(node.labels, vec!["Hard Deadline", "backend"]);
    assert_eq!(node.sub_issue_sort_order, None);
    assert_eq!(node.sort_order, 1.0);
    assert!(node.is_mine);
    assert!(
        node.archived,
        "archived_at becomes the core `archived` flag"
    );
    assert_eq!(node.created_at, at(0));

    assert_eq!(graph.blockers_of("id-2"), vec!["id-3".to_owned()]);
    assert!(
        !graph.has_active_blocker("id-2"),
        "the blocker is completed"
    );
    assert!(graph.blockers_of("id-1").is_empty());

    // The close timestamp the buckets tree reads comes from the closed state's
    // own column (spec 08 §Work buckets).
    assert_eq!(graph.node("id-3").expect("node").closed_at, Some(at(9)));
    assert_eq!(graph.node("id-4").expect("node").closed_at, Some(at(8)));
    assert_eq!(
        graph.node("id-1").expect("node").closed_at,
        None,
        "an open row has no close timestamp"
    );
}

#[tokio::test]
async fn load_issue_graph_fails_on_rows_the_sync_should_never_write() {
    let db = memory_db().await;

    let mut broken = issue("id-1", "KFF-1");
    broken.state_type = "done".to_owned();
    issues::upsert(&db, &broken).await.expect("insert");
    assert!(matches!(
        issues::load_issue_graph(&db, &config()).await,
        Err(Error::UnknownStateType { id, state_type }) if id == "id-1" && state_type == "done"
    ));

    broken.state_type = "started".to_owned();
    broken.priority = -1;
    issues::upsert(&db, &broken).await.expect("update");
    assert!(matches!(
        issues::load_issue_graph(&db, &config()).await,
        Err(Error::InvalidPriority { id, priority }) if id == "id-1" && priority == -1
    ));

    broken.priority = 3;
    broken.labels_json = "{not an array".to_owned();
    issues::upsert(&db, &broken).await.expect("update");
    assert!(matches!(
        issues::load_issue_graph(&db, &config()).await,
        Err(Error::Json(_))
    ));
}
