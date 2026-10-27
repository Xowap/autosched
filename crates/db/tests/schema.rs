//! The initial migration creates every table of docs/spec/01-data-model.md
//! with its indexes, unique keys, foreign keys and CHECK constraints, and
//! `connect` applies the pragmas of the spec.

mod common;

use autosched_db::entity;
use autosched_db::migration::MigratorTrait;
use autosched_db::testing::memory_db;
use common::{at, column_names, now, raw, raw_exec, table_names, work_event};
use sea_orm::entity::prelude::*;
use sea_orm::{DatabaseConnection, Set, TransactionTrait};

const TABLES: &[&str] = &[
    "bucket",
    "discard",
    "embedding",
    "estimate",
    "estimate_aspect",
    "ingest_cursor",
    "issue",
    "issue_relation",
    "model_artifact",
    "placement",
    "setting",
    "work_event",
    "work_interval",
];

#[tokio::test]
async fn creates_every_table_of_the_data_model() {
    let db = memory_db().await;
    assert_eq!(table_names(&db).await, TABLES.to_vec());
}

#[tokio::test]
async fn issue_columns_match_the_spec() {
    let db = memory_db().await;
    assert_eq!(
        column_names(&db, "issue").await,
        vec![
            "id",
            "identifier",
            "title",
            "description",
            "url",
            "team_key",
            "project_name",
            "state_name",
            "state_type",
            "priority",
            "linear_estimate",
            "due_date",
            "labels_json",
            "parent_id",
            "sort_order",
            "sub_issue_sort_order",
            "creator_id",
            "assignee_id",
            "created_at",
            "updated_at",
            "started_at",
            "completed_at",
            "canceled_at",
            "archived_at",
            "is_mine",
            "raw_json",
            "synced_at",
        ]
    );
    assert_eq!(
        column_names(&db, "bucket").await,
        vec![
            "id",
            "parent_id",
            "name",
            "weight",
            "position",
            "created_at",
            "updated_at"
        ]
    );
    assert_eq!(
        column_names(&db, "work_event").await,
        vec![
            "id",
            "machine",
            "kind",
            "ts",
            "session_id",
            "parent_session_id",
            "ticket",
            "role",
            "source",
            "confidence",
            "payload_json"
        ]
    );
    assert_eq!(
        column_names(&db, "work_interval").await,
        vec![
            "id",
            "ticket",
            "start",
            "end",
            "machine",
            "session_id",
            "computed_at"
        ]
    );
    assert_eq!(
        column_names(&db, "estimate_aspect").await,
        vec![
            "issue_id",
            "aspect",
            "text",
            "content_hash",
            "model",
            "created_at"
        ]
    );
    assert_eq!(
        column_names(&db, "embedding").await,
        vec![
            "issue_id",
            "aspect",
            "model",
            "dim",
            "vector",
            "content_hash"
        ]
    );
    assert_eq!(
        column_names(&db, "estimate").await,
        vec![
            "issue_id",
            "hours",
            "p10",
            "p90",
            "model_version",
            "method",
            "created_at"
        ]
    );
    assert_eq!(
        column_names(&db, "model_artifact").await,
        vec![
            "version",
            "kind",
            "blob",
            "metrics_json",
            "trained_at",
            "n_samples",
            "is_active"
        ]
    );
    assert_eq!(
        column_names(&db, "setting").await,
        vec!["key", "value_json"]
    );
    assert_eq!(
        column_names(&db, "issue_relation").await,
        vec!["id", "issue_id", "related_issue_id", "type"]
    );
    assert_eq!(
        column_names(&db, "placement").await,
        vec!["issue_id", "bucket_id", "position", "placed_at"]
    );
    assert_eq!(
        column_names(&db, "discard").await,
        vec!["issue_id", "discarded_at", "reason"]
    );
    assert_eq!(
        column_names(&db, "ingest_cursor").await,
        vec!["source", "position", "updated_at"]
    );
}

#[tokio::test]
async fn creates_the_indexes_of_the_spec() {
    let db = memory_db().await;
    let indexes: Vec<String> = raw(
        &db,
        "SELECT name FROM sqlite_master WHERE type = 'index' \
         AND name LIKE 'idx_%' ORDER BY name",
    )
    .await
    .iter()
    .map(|row| row.try_get::<String>("", "name").expect("index name"))
    .collect();

    assert_eq!(
        indexes,
        vec![
            "idx_bucket_parent_id",
            "idx_issue_parent_id",
            "idx_issue_relation_related_issue_id",
            "idx_placement_bucket_id",
            "idx_work_event_session_id_ts",
            "idx_work_event_ticket",
            "idx_work_interval_ticket_start",
        ]
    );
}

#[tokio::test]
async fn bucket_weight_check_and_default() {
    let db = memory_db().await;

    // Default weight is 10 (spec 01: `weight` int CHECK 0..=1000 default 10).
    raw_exec(
        &db,
        "INSERT INTO bucket (name, position, created_at, updated_at) \
         VALUES ('no weight', 1.0, '2027-01-01T00:00:00Z', '2027-01-01T00:00:00Z')",
    )
    .await
    .expect("insert with default weight");
    let bucket = entity::bucket::Entity::find()
        .one(&db)
        .await
        .expect("query")
        .expect("row");
    assert_eq!(bucket.weight, 10);

    // The CHECK constraint accepts the bounds...
    for weight in [0, 1000] {
        raw_exec(
            &db,
            &format!(
                "INSERT INTO bucket (name, weight, position, created_at, updated_at) \
                 VALUES ('w{weight}', {weight}, 1.0, '2027-01-01T00:00:00Z', '2027-01-01T00:00:00Z')"
            ),
        )
        .await
        .expect("weight at the bound is allowed");
    }

    // ...and rejects everything outside them.
    for weight in [-1, 1001] {
        let result = raw_exec(
            &db,
            &format!(
                "INSERT INTO bucket (name, weight, position, created_at, updated_at) \
                 VALUES ('w{weight}', {weight}, 1.0, '2027-01-01T00:00:00Z', '2027-01-01T00:00:00Z')"
            ),
        )
        .await;
        assert!(result.is_err(), "weight {weight} must be rejected");
    }
}

#[tokio::test]
async fn issue_identifier_is_unique() {
    let db = memory_db().await;
    let first = common::issue("id-1", "KFF-1");
    let mut second = common::issue("id-2", "KFF-1");
    second.title = "other".to_owned();

    entity::issue::Entity::insert::<entity::issue::ActiveModel>((&first).into())
        .exec(&db)
        .await
        .expect("first insert");
    let result = entity::issue::Entity::insert::<entity::issue::ActiveModel>((&second).into())
        .exec(&db)
        .await;
    assert!(result.is_err(), "identifier must be unique");
}

#[tokio::test]
async fn composite_primary_keys_are_enforced() {
    let db = memory_db().await;

    let aspect = common::aspect("issue-1", "title", "Fix the thing");
    entity::estimate_aspect::Entity::insert::<entity::estimate_aspect::ActiveModel>(
        (&aspect).into(),
    )
    .exec(&db)
    .await
    .expect("first aspect");
    let duplicate =
        entity::estimate_aspect::Entity::insert::<entity::estimate_aspect::ActiveModel>(
            (&aspect).into(),
        )
        .exec(&db)
        .await;
    assert!(duplicate.is_err(), "(issue_id, aspect) is a primary key");

    let vector = common::embedding("issue-1", "title", &[1.0, 2.0]);
    entity::embedding::Entity::insert::<entity::embedding::ActiveModel>((&vector).into())
        .exec(&db)
        .await
        .expect("first embedding");
    let mut other_model = vector.clone();
    other_model.model = "another-model".to_owned();
    entity::embedding::Entity::insert::<entity::embedding::ActiveModel>((&other_model).into())
        .exec(&db)
        .await
        .expect("same issue/aspect with another model is a different row");
}

#[tokio::test]
async fn bucket_parent_foreign_key_forbids_cascades_and_dangling_parents() {
    let db = memory_db().await;
    let parent = entity::bucket::Entity::insert(entity::bucket::ActiveModel {
        name: Set("parent".to_owned()),
        position: Set(1.0),
        created_at: Set(now()),
        updated_at: Set(now()),
        ..Default::default()
    })
    .exec(&db)
    .await
    .expect("insert parent")
    .last_insert_id;

    entity::bucket::Entity::insert(entity::bucket::ActiveModel {
        parent_id: Set(Some(parent)),
        name: Set("child".to_owned()),
        position: Set(1.0),
        created_at: Set(now()),
        updated_at: Set(now()),
        ..Default::default()
    })
    .exec(&db)
    .await
    .expect("insert child");

    // SQLite turns DROP/DELETE of a referenced parent into a constraint
    // violation: cascades are forbidden, the repository re-parents first.
    let refused = entity::bucket::Entity::delete_by_id(parent).exec(&db).await;
    assert!(
        refused.is_err(),
        "deleting a bucket with children must fail"
    );

    // A parent that does not exist is refused too.
    let dangling = entity::bucket::Entity::insert(entity::bucket::ActiveModel {
        parent_id: Set(Some(4242)),
        name: Set("dangling".to_owned()),
        position: Set(1.0),
        created_at: Set(now()),
        updated_at: Set(now()),
        ..Default::default()
    })
    .exec(&db)
    .await;
    assert!(dangling.is_err(), "unknown parent_id must be refused");
}

#[tokio::test]
async fn placement_bucket_foreign_key_is_enforced() {
    let db = memory_db().await;
    let dangling = entity::placement::Entity::insert(entity::placement::ActiveModel {
        issue_id: Set("issue-1".to_owned()),
        bucket_id: Set(Some(4242)),
        position: Set(1.0),
        placed_at: Set(now()),
    })
    .exec(&db)
    .await;
    assert!(dangling.is_err(), "unknown bucket_id must be refused");

    // NULL is the implicit root bucket and is always allowed.
    entity::placement::Entity::insert(entity::placement::ActiveModel {
        issue_id: Set("issue-1".to_owned()),
        bucket_id: Set(None),
        position: Set(1.0),
        placed_at: Set(now()),
    })
    .exec(&db)
    .await
    .expect("root placement");
}

#[tokio::test]
async fn work_event_primary_key_is_machine_and_event_id() {
    let db = memory_db().await;
    let event = work_event("zbook:abc", "marker", at(10));
    entity::work_event::Entity::insert::<entity::work_event::ActiveModel>((&event).into())
        .exec(&db)
        .await
        .expect("first insert");
    let duplicate =
        entity::work_event::Entity::insert::<entity::work_event::ActiveModel>((&event).into())
            .exec(&db)
            .await;
    assert!(duplicate.is_err(), "id is the primary key");
}

#[tokio::test]
async fn timestamps_are_stored_as_rfc3339_text() {
    let db = memory_db().await;
    let event = work_event("zbook:abc", "marker", at(1_800_000_000));
    entity::work_event::Entity::insert::<entity::work_event::ActiveModel>((&event).into())
        .exec(&db)
        .await
        .expect("insert");
    let stored: String = raw(&db, "SELECT ts FROM work_event")
        .await
        .first()
        .expect("one row")
        .try_get("", "ts")
        .expect("ts");
    assert_eq!(stored, "2027-01-15T08:00:00+00:00");
}

#[tokio::test]
async fn migrations_are_idempotent() {
    let db = memory_db().await;
    autosched_db::migration::Migrator::up(&db, None)
        .await
        .expect("running the migrations again is a no-op");
    assert_eq!(table_names(&db).await, TABLES.to_vec());
}

#[tokio::test]
async fn connect_creates_the_file_applies_pragmas_and_migrates() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("nested/autosched.db");
    let db = autosched_db::connect(&path).await.expect("connect");

    assert!(path.exists(), "the database file is created (mode=rwc)");
    assert_eq!(table_names(&db).await, TABLES.to_vec());

    // Pragmas of docs/spec/01-data-model.md.
    assert_eq!(
        autosched_db::pragma(&db, "journal_mode")
            .await
            .expect("pragma")
            .as_deref(),
        Some("wal")
    );
    assert_eq!(
        autosched_db::pragma(&db, "synchronous")
            .await
            .expect("pragma")
            .as_deref(),
        Some("1")
    );
    assert_eq!(
        autosched_db::pragma(&db, "foreign_keys")
            .await
            .expect("pragma")
            .as_deref(),
        Some("1")
    );
    assert_eq!(
        autosched_db::pragma(&db, "busy_timeout")
            .await
            .expect("pragma")
            .as_deref(),
        Some("5000")
    );
    assert_eq!(
        autosched_db::pragma(&db, "wal_autocheckpoint")
            .await
            .expect("pragma")
            .as_deref(),
        Some("0")
    );

    // Re-opening the same file keeps working (migrations already applied).
    drop(db);
    let db = autosched_db::connect(&path).await.expect("reconnect");
    assert_eq!(table_names(&db).await, TABLES.to_vec());
}

#[tokio::test]
async fn checkpoint_truncate_is_available_to_the_replicator() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db: DatabaseConnection = autosched_db::connect(dir.path().join("autosched.db"))
        .await
        .expect("connect");

    db.transaction::<_, _, sea_orm::DbErr>(|txn| {
        Box::pin(async move {
            let event = work_event("zbook:checkpoint", "marker", at(10));
            entity::work_event::Entity::insert::<entity::work_event::ActiveModel>((&event).into())
                .exec(txn)
                .await?;
            Ok(())
        })
    })
    .await
    .expect("commit");

    autosched_db::checkpoint_truncate(&db)
        .await
        .expect("PRAGMA wal_checkpoint(TRUNCATE)");
    let count = entity::work_event::Entity::find()
        .count(&db)
        .await
        .expect("count");
    assert_eq!(count, 1);
}

#[test]
fn the_error_type_is_usable_with_anyhow() {
    fn assert_send_sync_static<T: Send + Sync + 'static>() {}
    assert_send_sync_static::<autosched_db::Error>();
}

#[tokio::test]
async fn memory_db_is_isolated_per_call() {
    let first = memory_db().await;
    let second = memory_db().await;
    entity::setting::Entity::insert(entity::setting::ActiveModel {
        key: Set("ui.last_tab".to_owned()),
        value_json: Set("\"triage\"".to_owned()),
    })
    .exec(&first)
    .await
    .expect("insert");

    assert_eq!(
        entity::setting::Entity::find()
            .count(&first)
            .await
            .expect("count"),
        1
    );
    assert_eq!(
        entity::setting::Entity::find()
            .count(&second)
            .await
            .expect("count"),
        0
    );
}
