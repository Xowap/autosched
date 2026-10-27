//! `estimate`, `estimate_aspect`, `embedding` and `model_artifact`
//! repositories.

mod common;

use autosched_db::repo::estimates;
use autosched_db::testing::memory_db;
use autosched_db::vector;
use common::{artifact, aspect, embedding, estimate, now};

#[tokio::test]
async fn estimate_crud() {
    let db = memory_db().await;

    assert_eq!(
        estimates::get_estimate(&db, "issue-1").await.expect("get"),
        None
    );
    estimates::upsert_estimate(&db, &estimate("issue-1", 4.0))
        .await
        .expect("insert");
    let stored = estimates::get_estimate(&db, "issue-1")
        .await
        .expect("get")
        .expect("row");
    assert_eq!(stored.hours, 4.0);
    assert_eq!(stored.p10, 2.0);
    assert_eq!(stored.p90, 8.0);
    assert_eq!(stored.method, "prior");

    // Upsert replaces the prediction.
    estimates::upsert_estimate(&db, &estimate("issue-1", 12.0))
        .await
        .expect("update");
    assert_eq!(
        estimates::get_estimate(&db, "issue-1")
            .await
            .expect("get")
            .expect("row")
            .hours,
        12.0
    );
    assert_eq!(estimates::estimates(&db).await.expect("all").len(), 1);

    let rows = vec![estimate("issue-2", 1.0), estimate("issue-3", 2.0)];
    assert_eq!(
        estimates::upsert_estimates(&db, &rows)
            .await
            .expect("batch"),
        2
    );
    assert_eq!(
        estimates::estimates(&db)
            .await
            .expect("all")
            .iter()
            .map(|row| row.issue_id.as_str())
            .collect::<Vec<_>>(),
        vec!["issue-1", "issue-2", "issue-3"]
    );

    assert!(
        estimates::delete_estimate(&db, "issue-3")
            .await
            .expect("delete")
    );
    assert!(
        !estimates::delete_estimate(&db, "issue-3")
            .await
            .expect("delete again")
    );
    assert_eq!(estimates::estimates(&db).await.expect("all").len(), 2);
}

#[tokio::test]
async fn aspect_crud() {
    let db = memory_db().await;

    let rows = vec![
        aspect("issue-1", "title", "Fix the thing"),
        aspect("issue-1", "description", "Longer text"),
        aspect("issue-2", "title", "Other"),
    ];
    assert_eq!(
        estimates::upsert_aspects(&db, &rows).await.expect("batch"),
        3
    );
    // Re-extraction replaces in place (composite primary key).
    assert_eq!(
        estimates::upsert_aspects(&db, &rows).await.expect("again"),
        3
    );
    assert_eq!(estimates::aspects(&db).await.expect("all").len(), 3);

    let mine = estimates::aspects_for_issue(&db, "issue-1")
        .await
        .expect("for issue");
    assert_eq!(
        mine.iter()
            .map(|row| row.aspect.as_str())
            .collect::<Vec<_>>(),
        vec!["description", "title"]
    );
    assert_eq!(mine[1].text, "Fix the thing");
    assert_eq!(mine[1].content_hash, "hash-1");

    assert_eq!(
        estimates::delete_aspects_for_issue(&db, "issue-1")
            .await
            .expect("delete"),
        2
    );
    assert_eq!(estimates::aspects(&db).await.expect("all").len(), 1);
}

#[tokio::test]
async fn embeddings_round_trip_little_endian_f32() {
    let db = memory_db().await;

    let vector_values = vec![0.5, -1.25, 32.0, 0.0];
    let row = embedding("issue-1", "title", &vector_values);
    assert_eq!(row.dim, 4);
    assert_eq!(row.vector.len(), 16);
    estimates::upsert_embedding(&db, &row)
        .await
        .expect("insert");

    let stored = estimates::embedding(&db, "issue-1", "title", "qwen/qwen3-embedding-8b")
        .await
        .expect("get")
        .expect("row");
    assert_eq!(stored.dim, 4);
    assert_eq!(stored.vector, vector::encode_f32_le(&vector_values));
    assert_eq!(stored.decode().expect("decode"), vector_values);
    assert_eq!(stored.content_hash, "hash-1");

    assert_eq!(estimates::embeddings(&db).await.expect("all").len(), 1);
    assert_eq!(
        estimates::embeddings_for_issue(&db, "issue-1")
            .await
            .expect("for issue")
            .len(),
        1
    );
    assert_eq!(
        estimates::embedding(&db, "issue-1", "title", "other-model")
            .await
            .expect("get"),
        None
    );

    assert_eq!(
        estimates::delete_embeddings_for_issue(&db, "issue-1")
            .await
            .expect("delete"),
        1
    );
    assert!(estimates::embeddings(&db).await.expect("all").is_empty());
}

#[tokio::test]
async fn embeddings_are_looked_up_by_text_hash() {
    let db = memory_db().await;

    let mut first = embedding("issue-1", "title", &[1.0, 0.0]);
    first.text_hash = "text-1".to_owned();
    let mut second = embedding("issue-2", "outcome", &[1.0, 0.0]);
    second.text_hash = "text-1".to_owned();
    let mut other = embedding("issue-3", "title", &[0.0, 1.0]);
    other.text_hash = "text-2".to_owned();
    let mut other_model = embedding("issue-4", "title", &[1.0, 0.0]);
    other_model.text_hash = "text-1".to_owned();
    other_model.model = "another/embedder".to_owned();
    estimates::upsert_embeddings(&db, &[first, second, other, other_model])
        .await
        .expect("embeddings");

    // The same text, whichever issue holds it; the first by issue id wins.
    let found = estimates::embedding_by_text(&db, "text-1", "qwen/qwen3-embedding-8b")
        .await
        .expect("lookup")
        .expect("a vector");
    assert_eq!(found.issue_id, "issue-1");
    assert_eq!(found.text_hash, "text-1");

    // The model is part of the key (spec 06 §0).
    let found = estimates::embedding_by_text(&db, "text-1", "another/embedder")
        .await
        .expect("lookup")
        .expect("a vector");
    assert_eq!(found.issue_id, "issue-4");

    assert_eq!(
        estimates::embedding_by_text(&db, "text-1", "unknown-model")
            .await
            .expect("lookup"),
        None
    );
    assert_eq!(
        estimates::embedding_by_text(&db, "text-9", "qwen/qwen3-embedding-8b")
            .await
            .expect("lookup"),
        None
    );
}

#[tokio::test]
async fn estimate_rows_carry_the_prediction_cache_key() {
    let db = memory_db().await;

    let mut row = estimate("issue-1", 4.0);
    assert_eq!(row.content_hash, "hash-1");
    row.content_hash = "content-and-model".to_owned();
    estimates::upsert_estimate(&db, &row).await.expect("insert");

    let stored = estimates::get_estimate(&db, "issue-1")
        .await
        .expect("get")
        .expect("row");
    assert_eq!(stored.content_hash, "content-and-model");
    assert_eq!(stored.model_version, "v1");
}

#[tokio::test]
async fn artifact_crud_and_active_switch() {
    let db = memory_db().await;

    estimates::save_artifact(&db, &artifact("v1", false))
        .await
        .expect("save v1");
    estimates::save_artifact(&db, &artifact("v2", true))
        .await
        .expect("save v2");
    assert_eq!(estimates::artifacts(&db).await.expect("all").len(), 2);
    assert_eq!(
        estimates::active_artifact(&db)
            .await
            .expect("active")
            .expect("row")
            .version,
        "v2"
    );

    let stored = estimates::artifact(&db, "v1")
        .await
        .expect("get")
        .expect("row");
    assert_eq!(stored.blob, vec![1, 2, 3]);
    assert_eq!(stored.metrics_json, r#"{"mae":1.2}"#);
    assert_eq!(stored.n_samples, 42);
    assert_eq!(stored.trained_at, now());
    assert_eq!(estimates::artifact(&db, "nope").await.expect("get"), None);

    // Switching the active artifact clears the flag on the others.
    estimates::set_active_artifact(&db, "v1")
        .await
        .expect("switch");
    assert_eq!(
        estimates::active_artifact(&db)
            .await
            .expect("active")
            .expect("row")
            .version,
        "v1"
    );
    assert_eq!(
        estimates::artifacts(&db)
            .await
            .expect("all")
            .iter()
            .filter(|row| row.is_active)
            .count(),
        1
    );

    // An unknown version is refused and nothing is deactivated.
    assert!(estimates::set_active_artifact(&db, "v9").await.is_err());
    assert_eq!(
        estimates::active_artifact(&db)
            .await
            .expect("active")
            .expect("row")
            .version,
        "v1"
    );

    // Saving again replaces the blob.
    let mut updated = artifact("v1", true);
    updated.blob = vec![9];
    updated.n_samples = 100;
    estimates::save_artifact(&db, &updated)
        .await
        .expect("update");
    let stored = estimates::artifact(&db, "v1")
        .await
        .expect("get")
        .expect("row");
    assert_eq!(stored.blob, vec![9]);
    assert_eq!(stored.n_samples, 100);
    assert_eq!(estimates::artifacts(&db).await.expect("all").len(), 2);
}

#[tokio::test]
async fn large_batches_are_upserted_in_one_transaction() {
    let db = memory_db().await;
    estimates::upsert_estimates(
        &db,
        &(0..140)
            .map(|i| estimate(&format!("issue-{i}"), i as f64))
            .collect::<Vec<_>>(),
    )
    .await
    .expect("batch");
    assert_eq!(estimates::estimates(&db).await.expect("all").len(), 140);
}
