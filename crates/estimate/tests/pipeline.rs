//! The whole pipeline over a seeded database (docs/spec/06-estimation.md
//! §3–§6): the synthetic corpus where the text of an issue determines its
//! size, the cross-validation that picks a model, the artefact, `eval` and
//! `show`.

mod common;

use autosched_db::repo;
use autosched_estimate::{
    ASPECT_KEYS, Embedder, EvalReport, FOLDS, FakeEmbedder, FakeExtractor, Method, RunOptions,
    SizeHint, eval, run, show,
};
use common::*;

/// Dimension of the fake embeddings: large enough that the five clusters of
/// the corpus stay apart under feature hashing.
const DIM: usize = 256;

/// The corpus size: well past the `gbm` threshold of spec 06 §5.
const CORPUS: usize = 80;

#[tokio::test]
async fn run_learns_the_sizes_from_the_text_of_the_synthetic_corpus() {
    let db = db().await;
    let corpus = synthetic(CORPUS, 20_261_027);
    seed_synthetic(&db, &corpus).await;

    let extractor = FakeExtractor::new();
    let embedder = FakeEmbedder::with_dim(DIM);
    let report = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("run");

    assert!(!report.dry_run);
    assert_eq!(report.issues, CORPUS);
    assert_eq!(report.extracted, CORPUS);
    assert!(report.extraction_failures.is_empty());
    // Five aspect vectors per issue, in batches of 64 (spec 06 §2).
    assert_eq!(report.embedded, CORPUS * 5);
    assert_eq!(report.embedding_calls, (CORPUS * 5usize).div_ceil(64));
    assert_eq!(report.training_examples, CORPUS);
    assert_eq!(report.predicted, CORPUS);
    assert_eq!(report.llm_calls, CORPUS);

    // Every method of spec 06 §5 was measured, and the text beats the
    // size-hint prior on data the text alone explains.
    print_metrics(&report.metrics);
    let prior = report
        .metrics
        .metrics(Method::Prior)
        .expect("prior measured");
    let knn = report.metrics.metrics(Method::Knn).expect("knn measured");
    let gbm = report.metrics.metrics(Method::Gbm).expect("gbm measured");
    assert!(
        knn.mae_ln < prior.mae_ln,
        "knn {:.3} should beat prior {:.3}",
        knn.mae_ln,
        prior.mae_ln
    );
    assert!(
        gbm.mae_ln < prior.mae_ln,
        "gbm {:.3} should beat prior {:.3}",
        gbm.mae_ln,
        prior.mae_ln
    );
    let selected = report.method.expect("a method was picked");
    assert!(
        matches!(selected, Method::Knn | Method::Gbm),
        "the text-based methods win here, got {selected:?}"
    );
    assert_eq!(report.metrics.selected, selected);
    assert_eq!(report.metrics.n, CORPUS);
    assert_eq!(report.metrics.folds, FOLDS);

    // The artefact is stored and active, with its metrics (spec 06 §5).
    let active = autosched_estimate::active(&db)
        .await
        .expect("active")
        .expect("an artefact");
    let artifact = repo::estimates::active_artifact(&db)
        .await
        .expect("active")
        .expect("an artefact");
    assert_eq!(active.version, artifact.version);
    assert_eq!(active.model.method(), selected);
    assert_eq!(
        artifact.version,
        report.model_version.clone().expect("version")
    );
    assert_eq!(artifact.kind, "estimate-model-v1");
    assert_eq!(artifact.n_samples as usize, CORPUS);
    let metrics: EvalReport = serde_json::from_str(&artifact.metrics_json).expect("metrics json");
    assert_eq!(metrics.methods.len(), 3);
    assert_eq!(metrics.selected, selected);
    assert!(!artifact.blob.is_empty());

    // Every issue got an estimate, and the estimates are in the right range.
    let estimates = repo::estimates::estimates(&db).await.expect("estimates");
    assert_eq!(estimates.len(), CORPUS);
    for estimate in &estimates {
        assert_eq!(estimate.method, selected.name());
        assert_eq!(estimate.model_version, artifact.version);
        assert_eq!(estimate.created_at, now());
        assert!(estimate.hours > 0.0 && estimate.hours < 100.0);
        assert!(estimate.p10 <= estimate.hours);
        assert!(estimate.hours <= estimate.p90);
    }

    // The estimates follow the clusters: the small ones stay small.
    let by_issue: std::collections::HashMap<&str, f64> = estimates
        .iter()
        .map(|row| (row.issue_id.as_str(), row.hours))
        .collect();
    let cluster_hours = Synthetic::cluster_hours();
    for (index, issue) in corpus.issues.iter().enumerate() {
        let hours = by_issue[issue.id.as_str()];
        let nominal = cluster_hours[corpus.cluster_of(index)];
        assert!(
            hours <= nominal * 2.5 && hours >= nominal / 2.5,
            "{} (cluster {}) estimated at {hours:.2}h, nominal {nominal}h",
            issue.identifier,
            corpus.cluster_of(index)
        );
    }
}

fn print_metrics(report: &EvalReport) {
    println!(
        "CV over {} examples in {} folds (spec 06 §5):",
        report.n, report.folds
    );
    for metrics in &report.methods {
        println!(
            "  {:<6} MAE(ln hours) = {:.4}   median APE = {:.1}%",
            metrics.method.name(),
            metrics.mae_ln,
            metrics.median_ape * 100.0
        );
    }
    println!("  selected: {}", report.selected.name());
}

#[tokio::test]
async fn dry_run_counts_the_requests_without_making_them() {
    let db = db().await;
    let corpus = synthetic(70, 7);
    seed_synthetic(&db, &corpus).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    let report = run(
        &db,
        &extractor,
        &embedder,
        RunOptions::new().dry_run(),
        now(),
    )
    .await
    .expect("dry run");

    assert!(report.dry_run);
    assert_eq!(report.issues, 70);
    assert_eq!(report.llm_calls, 70, "one chat per issue to extract");
    assert_eq!(
        report.embedding_calls,
        (70 * 5usize).div_ceil(64),
        "five vectors per issue, 64 per request"
    );
    assert_eq!(extractor.calls(), 0, "a dry run calls nothing");
    assert_eq!(embedder.calls(), 0, "a dry run calls nothing");
    assert_eq!(report.extracted, 0);
    assert_eq!(report.predicted, 0);
    assert!(report.method.is_none());
    assert_eq!(
        repo::estimates::aspects(&db).await.expect("aspects").len(),
        0
    );
    assert!(
        repo::estimates::active_artifact(&db)
            .await
            .expect("active")
            .is_none()
    );
}

#[tokio::test]
async fn the_limit_caps_how_many_issues_are_extracted() {
    let db = db().await;
    let corpus = synthetic(30, 11);
    seed_synthetic(&db, &corpus).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    let report = run(
        &db,
        &extractor,
        &embedder,
        RunOptions::new().with_limit(9),
        now(),
    )
    .await
    .expect("run");

    assert_eq!(report.extracted, 9, "--limit caps the chat calls");
    assert_eq!(extractor.calls(), 9);
    assert_eq!(
        report.training_examples, 9,
        "the extracted issues are labelled"
    );
    assert_eq!(
        report.predicted, 9,
        "the nine extracted issues are estimated"
    );
    assert!(
        report.metrics.metrics(Method::Knn).is_none(),
        "fewer than ten labels: the prior is the only eligible method"
    );
    assert_eq!(report.method, Some(Method::Prior));
}

#[tokio::test]
async fn a_failed_extraction_is_reported_and_the_issue_is_skipped() {
    let db = db().await;
    let corpus = synthetic(6, 3);
    seed_synthetic(&db, &corpus).await;

    let extractor = FailingExtractor;
    let embedder = FakeEmbedder::with_dim(DIM);
    let report = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("a failed extraction is not fatal (spec 06 §1)");

    assert_eq!(report.extracted, 0);
    assert_eq!(report.extraction_failures.len(), 6);
    assert_eq!(report.extraction_failures[0].identifier, "KFF-100");
    assert!(
        report.extraction_failures[0]
            .message
            .contains("no JSON today"),
        "{}",
        report.extraction_failures[0].message
    );
    assert_eq!(report.predicted, 0);
    assert_eq!(report.training_examples, 0);
    // The run still produced an artefact, so the next run has a model.
    assert!(report.model_version.is_some());
    assert!(
        repo::estimates::estimates(&db)
            .await
            .expect("estimates")
            .is_empty()
    );
}

#[tokio::test]
async fn a_second_run_only_re_extracts_what_changed() {
    let db = db().await;
    let corpus = synthetic(12, 5);
    seed_synthetic(&db, &corpus).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("first run");
    assert_eq!(extractor.calls(), 12);

    // Nothing changed: the content hash and the model are the same, so
    // nothing is re-extracted or re-embedded (spec 06 §1, §2).
    let report = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("second run");
    assert_eq!(report.extracted, 0);
    assert_eq!(extractor.calls(), 12, "no new extraction");
    assert_eq!(report.embedded, 0, "no new embedding");
    assert_eq!(report.training_examples, 12, "the labels are unchanged");
    assert_eq!(
        repo::estimates::aspects(&db).await.expect("aspects").len(),
        12 * ASPECT_KEYS.len(),
        "upserts replace in place"
    );

    // A changed description changes the content hash: that issue is
    // re-extracted and re-embedded.
    let mut changed = corpus.issues[4].clone();
    changed.description = Some("completely different words about a tiny fix".to_owned());
    seed_issues(&db, &[changed]).await;
    let report = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("third run");
    assert_eq!(report.extracted, 1);
    assert_eq!(extractor.calls(), 13);
    assert_eq!(report.embedded, 5, "the five aspects of the changed issue");
    assert_eq!(
        repo::estimates::embeddings(&db)
            .await
            .expect("embeddings")
            .len(),
        12 * 5,
        "the vectors are replaced, not duplicated"
    );
}

#[tokio::test]
async fn below_ten_labels_the_prior_and_the_linear_points_rule() {
    let db = db().await;

    let mut with_points = issue("a", "KFF-1");
    with_points.description = Some("small thing".to_owned());
    with_points.linear_estimate = Some(3.0);
    let mut without_points = issue("b", "KFF-2");
    without_points.description = Some("small thing".to_owned());
    without_points.linear_estimate = None;
    seed_issues(&db, &[with_points, without_points]).await;
    seed_intervals(&db, &[interval("KFF-1", 0, 1.0), interval("KFF-2", 1, 1.0)]).await;

    let report = run(
        &db,
        &FakeExtractor::new(),
        &FakeEmbedder::with_dim(DIM),
        RunOptions::new(),
        now(),
    )
    .await
    .expect("run");

    assert_eq!(report.method, Some(Method::Prior), "n = 2 < 10");
    assert_eq!(report.metrics.selected, Method::Prior);
    assert_eq!(report.metrics.n, 2);
    assert_eq!(
        report.metrics.methods.len(),
        1,
        "only the prior is eligible below ten labels"
    );
    assert_eq!(report.metrics.methods[0].method, Method::Prior);

    let first = repo::estimates::get_estimate(&db, "a")
        .await
        .expect("estimate")
        .expect("row");
    // Spec 06 §5: the points mapping replaces the size hint with the prior.
    assert!((first.hours - 4.0).abs() < 1e-9, "{first:?}");
    assert_eq!(first.method, "prior");
    assert!((first.p10 - 4.0 / 2.5).abs() < 1e-9);
    assert!((first.p90 - 4.0 * 2.5).abs() < 1e-9);

    let second = repo::estimates::get_estimate(&db, "b")
        .await
        .expect("estimate")
        .expect("row");
    assert_eq!(second.hours, SizeHint::Xs.hours(), "XS without points");
}

#[tokio::test]
async fn eval_measures_every_eligible_method() {
    let db = db().await;
    let corpus = synthetic(45, 13);
    seed_synthetic(&db, &corpus).await;

    // Nothing is extracted yet: the evaluation has nothing to measure.
    let empty = eval(&db, FakeEmbedder::with_dim(DIM).model())
        .await
        .expect("eval");
    assert_eq!(empty, EvalReport::empty());

    let embedder = FakeEmbedder::with_dim(DIM);
    run(
        &db,
        &FakeExtractor::new(),
        &embedder,
        RunOptions::new(),
        now(),
    )
    .await
    .expect("run");

    let report = eval(&db, embedder.model()).await.expect("eval");
    print_metrics(&report);
    assert_eq!(report.n, 45);
    assert_eq!(report.folds, FOLDS);
    assert_eq!(report.methods.len(), 3, "45 examples: every method");
    let best = report
        .methods
        .iter()
        .map(|metrics| metrics.mae_ln)
        .fold(f64::INFINITY, f64::min);
    let selected = report
        .metrics(report.selected)
        .expect("the selected method");
    assert!(
        (selected.mae_ln - best).abs() < 1e-9,
        "the best method is selected"
    );
    // `eval` measures the same data `run` trained on.
    let active = repo::estimates::active_artifact(&db)
        .await
        .expect("active")
        .expect("artefact");
    let stored: EvalReport = serde_json::from_str(&active.metrics_json).expect("metrics");
    assert_eq!(stored, report);
}

#[tokio::test]
async fn show_explains_one_issue() {
    let db = db().await;
    let corpus = synthetic(60, 17);
    seed_synthetic(&db, &corpus).await;
    let embedder = FakeEmbedder::with_dim(DIM);
    run(
        &db,
        &FakeExtractor::new(),
        &embedder,
        RunOptions::new(),
        now(),
    )
    .await
    .expect("run");

    let report = show(&db, "KFF-104", embedder.model()).await.expect("show");
    assert_eq!(report.identifier, "KFF-104");
    assert!(report.aspects_current);
    assert_eq!(report.aspects.len(), ASPECT_KEYS.len());
    assert_eq!(report.aspects[0].0, "outcome");
    assert_eq!(report.aspects[5].0, "size_hint");
    assert!(report.estimate.is_some(), "the run estimated it");

    assert_eq!(report.neighbours.len(), 10, "capped at NEIGHBOURS");
    for pair in report.neighbours.windows(2) {
        assert!(
            pair[0].similarity >= pair[1].similarity,
            "neighbours are ordered by similarity"
        );
    }

    // The issue at index 4 is in one of the five clusters: the closest
    // neighbours must be the other issues of that cluster, because the text
    // of the issue is what the embeddings carry.
    let cluster = corpus.cluster_of(4);
    assert_eq!(cluster, corpus.cluster_of(4));
    let mut mates = 0;
    for neighbour in &report.neighbours {
        let index = corpus
            .issues
            .iter()
            .position(|issue| issue.identifier == neighbour.identifier)
            .expect("a cached issue");
        if corpus.cluster_of(index) == cluster {
            mates += 1;
        }
    }
    let first_index = corpus
        .issues
        .iter()
        .position(|issue| issue.identifier == report.neighbours[0].identifier)
        .expect("a cached issue");
    assert_eq!(
        corpus.cluster_of(first_index),
        cluster,
        "the closest issue belongs to the same cluster"
    );
    println!(
        "cluster sizes {:?}, mates among the ten neighbours: {mates}",
        corpus.cluster_sizes()
    );
    assert!(
        mates >= 8,
        "{mates} of the ten neighbours belong to the cluster"
    );

    let mate = &report.neighbours[0];
    assert!(mate.similarity > 0.8, "cluster mates are close: {mate:?}");
    let hours = mate.worked_hours.expect("the label is reported");
    let nominal = Synthetic::cluster_hours()[cluster];
    assert!(
        hours > nominal / 3.0 && hours < nominal * 3.0,
        "a cluster mate works {hours}h, the cluster is worth {nominal}h"
    );
    assert!(mate.estimated_hours.is_some(), "the estimate is reported");

    let unknown = show(&db, "KFF-999", embedder.model()).await;
    assert!(unknown.is_err(), "an unknown identifier is reported");
}

#[tokio::test]
async fn show_requires_current_embeddings() {
    let db = db().await;
    let corpus = synthetic(4, 19);
    seed_synthetic(&db, &corpus).await;

    let error = show(&db, "KFF-100", "fake/hash-bow-256")
        .await
        .expect_err("nothing extracted yet");
    assert!(
        error.to_string().contains("autosched estimate run"),
        "{error}"
    );
}
