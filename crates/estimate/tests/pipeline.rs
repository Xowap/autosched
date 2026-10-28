//! The whole pipeline over a seeded database (docs/spec/06-estimation.md
//! §0–§6): the caches and the budget of §0, the synthetic corpus where the
//! text of an issue determines its size, the cross-validation that picks a
//! model, the artefact, `eval` and `show`.

mod common;

use autosched_core::worklog::WorkInterval;
use autosched_db::repo;
use autosched_estimate::{
    ASPECT_KEYS, AspectExtractor, Embedder, Error, EvalReport, FOLDS, FakeEmbedder, FakeExtractor,
    Method, RunOptions, SizeHint, TEXT_ASPECTS, eval, plan_calls, run, show, text_hash,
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

    assert_eq!(report.chat_calls, CORPUS, "one chat per issue to extract");
    assert_eq!(report.chat_calls_cached, 0, "nothing was cached yet");
    assert!(report.chat_input_tokens > 0);
    assert!(report.extraction_failures.is_empty());
    // Every aspect vector is written; identical texts share one request and a
    // request carries at most 64 of them (spec 06 §0, §2).
    assert_eq!(report.embedded, CORPUS * 5);
    assert_eq!(report.embeddings_cached, 0, "the cache started empty");
    assert!(report.embedding_calls >= 1);
    assert!(
        report.embedding_calls <= report.embedded.div_ceil(64),
        "one request per 64 texts at most: {}",
        report.embedding_calls
    );
    assert!(report.embedding_input_tokens > 0);
    assert_eq!(report.training_examples, CORPUS);
    assert!(report.trained, "the first run trains");
    assert_eq!(report.predicted, CORPUS);
    assert_eq!(report.predictions_cached, 0);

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

    // The artefact is stored under its `model_version` and is active.
    let artifact = repo::estimates::active_artifact(&db)
        .await
        .expect("active")
        .expect("an artefact");
    assert_eq!(artifact.version, report.model_version);
    assert_eq!(artifact.kind, "estimate-model-v1");
    assert_eq!(artifact.n_samples as usize, CORPUS);
    let metrics: EvalReport = serde_json::from_str(&artifact.metrics_json).expect("metrics json");
    assert_eq!(metrics.methods.len(), 3);
    assert_eq!(metrics.selected, selected);
    assert!(!artifact.blob.is_empty());
    let active = autosched_estimate::active(&db)
        .await
        .expect("active")
        .expect("an artefact");
    assert_eq!(active.version, artifact.version);
    assert_eq!(active.model.method(), selected);
    assert_eq!(active.metrics, metrics);

    // Every issue got an estimate, and the estimates are in the right range.
    let estimates = repo::estimates::estimates(&db).await.expect("estimates");
    assert_eq!(estimates.len(), CORPUS);
    for estimate in &estimates {
        assert_eq!(estimate.method, selected.name());
        assert_eq!(estimate.model_version, artifact.version);
        assert_eq!(estimate.created_at, now());
        assert!(!estimate.content_hash.is_empty(), "the cache key is stored");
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
async fn a_second_run_makes_no_paid_call() {
    let db = db().await;
    let corpus = synthetic(40, 31);
    seed_synthetic(&db, &corpus).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    let first = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("first run");
    assert_eq!(extractor.calls(), 40);
    assert!(first.trained);
    assert!(first.embedding_calls > 0);

    // Nothing changed: no extraction, no embedding, no training, no
    // prediction — every layer of spec 06 §0 hits its cache.
    let second = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("second run");
    assert_eq!(extractor.calls(), 40, "no new extraction");
    assert_eq!(second.chat_calls, 0);
    assert_eq!(second.chat_calls_cached, 40);
    assert_eq!(second.chat_input_tokens, 0);
    assert_eq!(embedder.calls(), first.embedding_calls, "no new embedding");
    assert_eq!(second.embedding_calls, 0);
    assert_eq!(second.embeddings_cached, 40 * 5, "every vector is cached");
    assert_eq!(second.embedded, 0, "nothing was written");
    assert_eq!(second.training_examples, 40);
    assert!(!second.trained, "the artefact already carries this version");
    assert_eq!(second.model_version, first.model_version);
    assert_eq!(second.metrics, first.metrics);
    assert_eq!(second.predicted, 0);
    assert_eq!(second.predictions_cached, 40);
    assert_eq!(
        repo::estimates::aspects(&db).await.expect("aspects").len(),
        40 * ASPECT_KEYS.len(),
        "nothing was rewritten"
    );
    assert_eq!(
        repo::estimates::artifacts(&db)
            .await
            .expect("artefacts")
            .len(),
        1,
        "no second artefact"
    );
}

#[tokio::test]
async fn editing_a_description_re_embeds_only_the_changed_texts() {
    let db = db().await;
    let corpus = synthetic(12, 5);
    seed_synthetic(&db, &corpus).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("first run");
    let calls = embedder.calls();

    // Only the description changes: the aspects derived from the title and
    // the project stay identical, so their vectors are reused, and only the
    // texts that really changed are embedded again. Which those are depends
    // on the cluster of the issue, so the fake extractor says it: it is the
    // ground truth of what the texts are.
    let mut edited = corpus.issues[4].clone();
    edited.description = Some(
        "the export table column filter must reload without a round trip \
         and keep the previous selection"
            .to_owned(),
    );
    let before = fake_aspects(&content_of(&corpus.issues[4])).await.texts();
    let after = fake_aspects(&content_of(&edited)).await.texts();
    let changed: Vec<&str> = TEXT_ASPECTS
        .into_iter()
        .zip(before.iter().zip(after.iter()))
        .filter(|(_, (before, after))| before != after)
        .map(|(aspect, _)| aspect)
        .collect();
    assert!(
        !changed.is_empty() && changed.len() < TEXT_ASPECTS.len(),
        "the edit changes some texts but not all: {changed:?}"
    );
    seed_issues(&db, &[edited]).await;

    let report = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("run after the edit");
    assert_eq!(report.chat_calls, 1, "one issue to extract");
    assert_eq!(report.chat_calls_cached, 11);
    assert_eq!(
        report.embedded,
        changed.len(),
        "only {changed:?} were re-embedded"
    );
    assert_eq!(
        report.embedding_calls, 1,
        "the changed texts in one request"
    );
    assert_eq!(embedder.calls(), calls + 1, "one more request");
    assert_eq!(
        report.embeddings_cached,
        12 * 5 - changed.len(),
        "the other vectors, including the unchanged ones of the edited issue"
    );
    assert_eq!(
        repo::estimates::embeddings(&db)
            .await
            .expect("embeddings")
            .len(),
        12 * 5,
        "rows are replaced, never duplicated"
    );
}

#[tokio::test]
async fn one_changed_aspect_text_re_embeds_only_that_text() {
    let db = db().await;
    let corpus = synthetic(12, 41);
    seed_synthetic(&db, &corpus).await;

    // One more issue, not completed, so its aspect change cannot move the
    // training set.
    let mut open = issue("open", "KFF-900");
    open.title = "Revisit the export wording".to_owned();
    open.description = Some("The export labels read oddly in the table.".to_owned());
    open.state_type = "started".to_owned();
    open.completed_at = None;
    seed_issues(&db, &[open.clone()]).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    let first = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("first run");
    let calls = embedder.calls();

    // Only the stored text of one aspect changes — as if the model had
    // answered differently for it alone.
    let mut rows = repo::estimates::aspects_for_issue(&db, &open.id)
        .await
        .expect("aspects");
    let outcome = rows
        .iter_mut()
        .find(|row| row.aspect == "outcome")
        .expect("the outcome aspect");
    outcome.text = "the export button reads its label from the column header".to_owned();
    repo::estimates::upsert_aspects(&db, &rows)
        .await
        .expect("write");

    let report = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("run after the aspect edit");
    assert_eq!(report.chat_calls, 0, "the extraction key did not change");
    assert_eq!(report.chat_calls_cached, 13);
    assert_eq!(report.embedded, 1, "only the edited text");
    assert_eq!(report.embedding_calls, 1, "one request");
    assert_eq!(embedder.calls(), calls + 1);
    // The prediction key of spec 06 §0 is (content_hash, model_version):
    // neither moved (the issue is not a training example and its extraction
    // key is untouched), so the stored prediction is left alone.
    assert!(!report.trained, "the labels are unchanged");
    assert_eq!(report.model_version, first.model_version);
    assert_eq!(report.predicted, 0);
    assert_eq!(report.predictions_cached, 13);
    assert_eq!(first.predicted, 13);
}

#[tokio::test]
async fn another_embedding_model_retrains_and_re_predicts() {
    let db = db().await;
    let corpus = synthetic(14, 43);
    seed_synthetic(&db, &corpus).await;

    let extractor = FakeExtractor::new();
    let small = FakeEmbedder::with_dim(64);
    let first = run(&db, &extractor, &small, RunOptions::new(), now())
        .await
        .expect("first run");
    assert!(first.trained);

    // Same texts, other vectors: the features differ, so the model must be
    // trained again and every prediction recomputed (spec 06 §0).
    let large = FakeEmbedder::with_dim(128);
    let second = run(&db, &extractor, &large, RunOptions::new(), now())
        .await
        .expect("run with another embedding model");
    assert_eq!(second.chat_calls, 0, "the aspects are still cached");
    assert!(second.embedding_calls > 0, "the new model embeds again");
    assert_eq!(second.embedded, 14 * 5);
    assert!(second.trained, "another vector space is another model");
    assert_ne!(second.model_version, first.model_version);
    assert_eq!(second.predicted, 14);
    assert_eq!(second.predictions_cached, 0);
}

#[tokio::test]
async fn identical_texts_are_embedded_once() {
    let db = db().await;

    // Fourteen tickets with exactly the same title and description (duplicates
    // of one another). Their seventy aspect texts are five distinct texts
    // (spec 06 §0), which is what makes the request count tell them apart:
    // seventy texts would need two requests, five need one.
    let mut template = issue("dup-0", "KFF-10");
    template.state_type = "unstarted".to_owned();
    template.title = "Fix the export".to_owned();
    template.description = Some("The CSV export is broken for large tenants.".to_owned());
    let twins: Vec<_> = (0..14)
        .map(|index| {
            let mut twin = template.clone();
            twin.id = format!("dup-{index}");
            twin.identifier = format!("KFF-{}", 10 + index);
            twin
        })
        .collect();
    seed_issues(&db, &twins).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    let report = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("first run");

    assert_eq!(report.chat_calls, 14, "the chat cache is per issue content");
    assert_eq!(
        report.embedding_calls, 1,
        "the fourteen issues share all five aspect texts"
    );
    assert_eq!(report.embedded, 14 * 5, "but every row is written");
    assert_eq!(report.embeddings_cached, 0, "the cache started empty");
    assert_eq!(embedder.calls(), 1, "one request for all of them");

    // A fifteenth duplicate, after the fact: no request at all (spec 06 §0).
    let mut fifteenth = template.clone();
    fifteenth.id = "dup-14".to_owned();
    fifteenth.identifier = "KFF-24".to_owned();
    seed_issues(&db, &[fifteenth]).await;
    let report = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("run after the fifteenth duplicate");
    assert_eq!(report.embedding_calls, 0);
    assert_eq!(report.embedded, 5, "copied from the cached vector");
    assert_eq!(report.embeddings_cached, 14 * 5, "the twins are current");
    assert_eq!(embedder.calls(), 1, "still the single request");
}

#[tokio::test]
async fn a_new_label_retrains_the_model() {
    let db = db().await;
    let corpus = synthetic(14, 3);
    seed_synthetic(&db, &corpus).await;

    let extractor = FakeExtractor::new();
    let embedder = FakeEmbedder::with_dim(DIM);
    let first = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("first run");
    assert!(first.trained);

    // A longer working session on one issue: the training set changed, so the
    // `model_version` does too and the model is trained again (spec 06 §0).
    let mut intervals = corpus.intervals.clone();
    intervals[0] = interval(&corpus.intervals[0].ticket, 0, 9.0);
    seed_intervals(&db, &intervals).await;

    // Within the day the model trained, it stands in for the new set (spec 06
    // §0.1: at most one refit a day).
    let same_day = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("same-day run");
    assert!(!same_day.trained, "a model less than a day old is kept");
    assert_eq!(same_day.model_version, first.model_version);

    let next_day = now() + chrono::TimeDelta::hours(25);
    let second = run(&db, &extractor, &embedder, RunOptions::new(), next_day)
        .await
        .expect("second run");
    assert_eq!(second.chat_calls, 0, "the aspects are still cached");
    assert_eq!(second.embedding_calls, 0, "the texts did not change");
    assert!(second.trained, "a new label retrains the next day");
    assert_ne!(second.model_version, first.model_version);
    assert_eq!(
        repo::estimates::artifacts(&db)
            .await
            .expect("artefacts")
            .len(),
        2
    );
    assert_eq!(
        repo::estimates::active_artifact(&db)
            .await
            .expect("active")
            .expect("an artefact")
            .version,
        second.model_version
    );
    assert_eq!(
        second.predicted, 14,
        "the model changed: every estimate too"
    );
}

/// Hours of an interval of the corpus.
fn hours_of(interval: &WorkInterval) -> f64 {
    (interval.end - interval.start).num_milliseconds() as f64 / 3_600_000.0
}

/// A label that moved by seconds — what a re-derived work interval does — is
/// the same label, so the artefact is reused and nothing is recomputed
/// (spec 06 §0).
#[tokio::test]
async fn a_label_jitter_does_not_retrain() {
    let db = db().await;
    let corpus = synthetic(40, 29);
    seed_synthetic(&db, &corpus).await;

    let extractor = FakeExtractor::new();
    let embedder = FakeEmbedder::with_dim(DIM);
    let first = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("first run");
    assert!(first.trained);

    // The ingestion recomputes the intervals: one of them ends 36 s later than
    // it did, which moves one label by a hundredth of an hour.
    let mut intervals = corpus.intervals.clone();
    let moved = &corpus.intervals[0];
    intervals[0] = interval(&moved.ticket, 0, hours_of(moved) + 36.0 / 3600.0);
    seed_intervals(&db, &intervals).await;

    let second = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("second run");
    assert!(!second.trained, "a jittered label is the same label");
    assert_eq!(second.model_version, first.model_version);
    assert_eq!(second.predicted, 0);
    assert_eq!(second.predictions_cached, 40);
    assert_eq!(
        repo::estimates::artifacts(&db)
            .await
            .expect("artefacts")
            .len(),
        1,
        "no second artefact"
    );

    // A real edit — hours moved between tickets — is a new version.
    intervals[0] = interval(&moved.ticket, 0, hours_of(moved) + 2.0);
    seed_intervals(&db, &intervals).await;
    let third = run(
        &db,
        &extractor,
        &embedder,
        RunOptions::new(),
        now() + chrono::TimeDelta::hours(25),
    )
    .await
    .expect("third run");
    assert!(
        third.trained,
        "two hours more is a meaningful change, a day later"
    );
    assert_ne!(third.model_version, first.model_version);
}

/// One ticket edited (a Linear label added to it, its title rewritten): one
/// extraction, one embedding request, one prediction — and no retraining,
/// because the training set itself did not change (spec 06 §0).
#[tokio::test]
async fn one_edited_ticket_is_one_extraction_and_one_prediction() {
    let db = db().await;
    let corpus = synthetic(40, 31);
    seed_synthetic(&db, &corpus).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    let first = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("first run");
    assert!(first.trained);
    let calls = embedder.calls();

    // One label added to one ticket that is a training example.
    let mut edited = corpus.issues[3].clone();
    edited.labels_json = r#"["Hard Deadline"]"#.to_owned();
    seed_issues(&db, &[edited]).await;

    let second = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("run after the edit");
    assert_eq!(second.chat_calls, 1, "one issue to extract");
    assert_eq!(second.chat_calls_cached, 39);
    assert_eq!(second.embedding_calls, 1, "the edited texts in one request");
    assert_eq!(embedder.calls(), calls + 1);
    assert_eq!(
        second.training_examples, 40,
        "the training set itself is unchanged"
    );
    assert!(
        !second.trained,
        "one edited ticket is not a reason to refit"
    );
    assert_eq!(second.model_version, first.model_version);
    assert_eq!(second.predicted, 1, "the edited ticket only");
    assert_eq!(second.predictions_cached, 39);
    assert_eq!(
        repo::estimates::artifacts(&db)
            .await
            .expect("artefacts")
            .len(),
        1
    );
}

#[tokio::test]
async fn closed_issues_without_reported_work_are_never_paid_for() {
    let db = db().await;
    let mut open = issue("open", "KFF-1");
    open.state_type = "started".to_owned();
    let labelled = issue("labelled", "KFF-2");
    let unlabelled = issue("unlabelled", "KFF-3");
    let mut canceled = issue("canceled", "KFF-4");
    canceled.state_type = "canceled".to_owned();
    seed_issues(&db, &[open, labelled, unlabelled, canceled]).await;
    seed_intervals(&db, &[interval("KFF-2", 0, 2.0), interval("KFF-4", 3, 2.0)]).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    let report = run(&db, &extractor, &embedder, RunOptions::new(), now())
        .await
        .expect("run");

    assert_eq!(
        report.chat_calls, 2,
        "the open issue and the label only, not the unlabelled or canceled ones"
    );
}

#[tokio::test]
async fn the_hard_cap_stops_the_run_before_any_call() {
    let db = db().await;
    let corpus = synthetic(30, 7);
    seed_synthetic(&db, &corpus).await;

    let extractor = CountingExtractor::new();
    let embedder = CountingEmbedder::new(DIM);
    let error = run(
        &db,
        &extractor,
        &embedder,
        RunOptions::new().with_max_calls(3),
        now(),
    )
    .await
    .expect_err("30 chats do not fit in a budget of 3");
    match error {
        Error::Budget { planned, max } => {
            assert_eq!(max, 3);
            assert!(planned >= 30, "planned was {planned}");
            let message = Error::Budget { planned, max }.to_string();
            assert!(message.contains("max_calls_per_run"), "{message}");
        }
        other => panic!("expected a budget error, got {other}"),
    }

    // Nothing was spent and nothing was written.
    assert_eq!(extractor.calls(), 0);
    assert_eq!(embedder.calls(), 0);
    assert_eq!(
        repo::estimates::aspects(&db).await.expect("aspects").len(),
        0
    );
    assert_eq!(
        repo::estimates::estimates(&db)
            .await
            .expect("estimates")
            .len(),
        0
    );
    assert!(
        repo::estimates::active_artifact(&db)
            .await
            .expect("active")
            .is_none()
    );

    // A cap that covers the plan lets it through.
    let report = run(
        &db,
        &extractor,
        &embedder,
        RunOptions::new().with_max_calls(40),
        now(),
    )
    .await
    .expect("30 chats fit in a budget of 40");
    assert_eq!(report.chat_calls, 30);
}

#[tokio::test]
async fn the_call_plan_is_what_a_run_would_pay_for() {
    let db = db().await;
    let corpus = synthetic(70, 11);
    seed_synthetic(&db, &corpus).await;

    let chat = FakeExtractor::new().model().to_owned();
    let embedding = FakeEmbedder::with_dim(DIM).model().to_owned();

    // Nothing is cached yet: the plan is the whole corpus.
    let plan = plan_calls(&db, &chat, &embedding, 500)
        .await
        .expect("a plan reads the caches only");
    assert_eq!(plan.chat_calls, 70, "one chat per issue to extract");
    assert_eq!(plan.chat_calls_cached, 0);
    assert_eq!(
        plan.embedding_calls,
        (70 * TEXT_ASPECTS.len()).div_ceil(64),
        "one request per 64 texts"
    );
    assert_eq!(plan.embeddings_cached, 0);
    assert_eq!(plan.planned_calls, plan.chat_calls + plan.embedding_calls);
    assert_eq!(plan.max_calls, 500);
    assert!(!plan.budget_exceeded);
    assert_eq!(
        repo::estimates::aspects(&db).await.expect("aspects").len(),
        0,
        "a plan writes nothing"
    );

    // A budget below the plan is reported, not hidden: the caller shows the
    // number before the run (spec 06 §7).
    let capped = plan_calls(&db, &chat, &embedding, 10)
        .await
        .expect("a plan is not limited by the budget");
    assert!(capped.budget_exceeded);
    assert_eq!(capped.planned_calls, plan.planned_calls);
    assert_eq!(capped.max_calls, 10);

    // After a run the same plan is all cache.
    run(
        &db,
        &CountingExtractor::new(),
        &CountingEmbedder::new(DIM),
        RunOptions::new(),
        now(),
    )
    .await
    .expect("run");
    let plan = plan_calls(&db, &chat, &embedding, 500).await.expect("plan");
    assert_eq!(plan.chat_calls, 0);
    assert_eq!(plan.embedding_calls, 0);
    assert_eq!(plan.chat_calls_cached, 70);
    assert_eq!(plan.planned_calls, 0);
    assert!(!plan.budget_exceeded);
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

    assert_eq!(report.chat_calls, 6);
    assert_eq!(report.extraction_failures.len(), 6);
    assert_eq!(report.extraction_failures[0].identifier, "KFF-100");
    assert_eq!(report.chat_calls_cached, 0);
    assert!(
        report.extraction_failures[0]
            .message
            .contains("no JSON today"),
        "{}",
        report.extraction_failures[0].message
    );
    assert_eq!(report.embedded, 0);
    assert_eq!(report.predicted, 0);
    assert_eq!(report.training_examples, 0);
    // The run still produced an artefact, so the next run has a model.
    assert!(report.trained);
    assert!(
        repo::estimates::estimates(&db)
            .await
            .expect("estimates")
            .is_empty()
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
    assert_eq!(report.aspects.len(), ASPECT_KEYS.len());
    assert_eq!(report.aspects[0].0, "outcome");
    assert_eq!(report.aspects[5].0, "size_hint");
    let estimate = report.estimate.expect("the run estimated it");
    assert!(estimate.hours > 0.0);
    assert_eq!(estimate.issue_id, "issue-004");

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
    assert!(error.to_string().contains("estimation job"), "{error}");
}

#[test]
fn the_text_hash_is_the_embedding_cache_key() {
    // Identical texts share their cache key; the issue they belong to is not
    // part of it (spec 06 §0).
    assert_eq!(text_hash("same text"), text_hash("same text"));
    assert_ne!(text_hash("same text"), text_hash("same text "));
    assert_eq!(text_hash("").len(), 64);
}
