//! Shared helpers for the `autosched-estimate` integration tests.
//!
//! Everything here is deterministic: the database is the in-memory SQLite of
//! `autosched-db`, the models are the fakes of the crate, and the synthetic
//! corpus is generated from a fixed seed.

#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};

use autosched_core::worklog::WorkInterval;
use autosched_db::repo;
use autosched_db::row::IssueRow;
use autosched_db::testing::memory_db;
use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::DatabaseConnection;

use autosched_estimate::{
    AspectExtractor, Aspects, EmbedFuture, Embedder, ExtractFuture, FakeExtractor, IssueContent,
};

/// `now` of every test: 2027-01-15T08:00:00Z.
pub fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).expect("valid timestamp")
}

/// A migrated in-memory database.
pub async fn db() -> DatabaseConnection {
    memory_db().await
}

/// A cached issue with sensible defaults; override the fields you care about.
pub fn issue(id: &str, identifier: &str) -> IssueRow {
    IssueRow {
        id: id.to_owned(),
        identifier: identifier.to_owned(),
        title: format!("Issue {identifier}"),
        description: Some("A description".to_owned()),
        url: format!("https://linear.app/acme/issue/{identifier}"),
        team_key: identifier.split('-').next().unwrap_or("KFF").to_owned(),
        project_name: None,
        state_name: "Done".to_owned(),
        state_type: "completed".to_owned(),
        priority: 3,
        linear_estimate: None,
        due_date: None,
        labels_json: "[]".to_owned(),
        parent_id: None,
        sort_order: 1.0,
        sub_issue_sort_order: None,
        creator_id: Some("user-me".to_owned()),
        assignee_id: Some("user-me".to_owned()),
        created_at: now() - TimeDelta::days(30),
        updated_at: now() - TimeDelta::days(2),
        started_at: None,
        completed_at: Some(now() - TimeDelta::days(1)),
        canceled_at: None,
        archived_at: None,
        is_mine: true,
        raw_json: "{}".to_owned(),
        synced_at: now(),
    }
}

/// Store issues in the cache.
pub async fn seed_issues(db: &DatabaseConnection, issues: &[IssueRow]) {
    repo::issues::upsert_many(db, issues)
        .await
        .expect("issues written");
}

/// Store worked intervals (the `work_interval` table is recomputed, not
/// appended: one call replaces it).
pub async fn seed_intervals(db: &DatabaseConnection, intervals: &[WorkInterval]) {
    repo::worklog::replace_intervals(db, intervals, now())
        .await
        .expect("intervals written");
}

/// One interval of `hours` for `ticket`, at `offset` days from the epoch.
pub fn interval(ticket: &str, offset: i64, hours: f64) -> WorkInterval {
    let start = DateTime::from_timestamp(1_700_000_000 + offset * 86_400, 0).expect("start");
    WorkInterval {
        ticket: ticket.to_owned(),
        start,
        end: start + TimeDelta::milliseconds((hours * 3_600_000.0) as i64),
        session_id: format!("session-{offset}"),
        machine: "test".to_owned(),
    }
}

/// A 64-bit xorshift generator: the corpus must be the same on every run.
pub struct Rng(u64);

impl Rng {
    /// A generator of the given seed.
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    /// The next 64-bit value.
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// A value in `0..bound`.
    pub fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    /// A value in `0.0..1.0`.
    pub fn ratio(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Vocabulary of the five clusters of the synthetic corpus.
const CLUSTERS: [[&str; 8]; 5] = [
    [
        "typo", "tooltip", "wording", "spacing", "padding", "label", "align", "icon",
    ],
    [
        "form",
        "validation",
        "button",
        "input",
        "table",
        "column",
        "filter",
        "export",
    ],
    [
        "django",
        "endpoint",
        "postgres",
        "migration",
        "serializer",
        "celery",
        "redis",
        "cache",
    ],
    [
        "kubernetes",
        "terraform",
        "pipeline",
        "deployment",
        "secrets",
        "monitoring",
        "alerting",
        "failover",
    ],
    [
        "platform",
        "architecture",
        "rewrite",
        "multitenant",
        "billing",
        "authorization",
        "identity",
        "scalability",
    ],
];

/// Nominal hours of each cluster.
const CLUSTER_HOURS: [f64; 5] = [0.7, 2.0, 5.0, 12.0, 26.0];

/// Words of one description: every cluster writes the same amount of text, so
/// only the *vocabulary* tells the sizes apart.
const WORDS: usize = 35;

/// A synthetic corpus of `count` completed issues whose hours follow the
/// vocabulary of their description: a bag-of-words model can predict them, a
/// size-hint prior cannot.
pub struct Synthetic {
    /// The issues, ready to be cached.
    pub issues: Vec<IssueRow>,
    /// The intervals that make each issue's worked hours its label.
    pub intervals: Vec<WorkInterval>,
    /// The worked hours of every identifier.
    pub hours: Vec<(String, f64)>,
    /// The cluster each issue was drawn from, in issue order.
    ///
    /// The clusters are drawn at random — *not* `index % 5`, which would line
    /// every cluster up with a cross-validation fold (`eval::fold_of` is
    /// `index % folds`) and make each fold hold out a whole cluster.
    pub clusters: Vec<usize>,
}

impl Synthetic {
    /// The nominal hours of every cluster, for the assertions.
    pub fn cluster_hours() -> [f64; 5] {
        CLUSTER_HOURS
    }

    /// The true cluster of an issue index.
    pub fn cluster_of(&self, index: usize) -> usize {
        self.clusters[index]
    }

    /// How many issues every cluster holds.
    pub fn cluster_sizes(&self) -> [usize; 5] {
        let mut sizes = [0usize; 5];
        for cluster in &self.clusters {
            sizes[*cluster] += 1;
        }
        sizes
    }
}

/// Generate `count` issues of the synthetic corpus (spec 06 §3 labels: every
/// issue is completed and has real worked hours).
pub fn synthetic(count: usize, seed: u64) -> Synthetic {
    let mut rng = Rng::new(seed);
    let mut issues = Vec::with_capacity(count);
    let mut intervals = Vec::with_capacity(count);
    let mut hours = Vec::with_capacity(count);
    let mut clusters = Vec::with_capacity(count);

    for index in 0..count {
        let cluster = rng.below(CLUSTERS.len());
        let vocabulary = CLUSTERS[cluster];
        let words: Vec<&str> = (0..WORDS)
            .map(|_| vocabulary[rng.below(vocabulary.len())])
            .collect();
        let worked =
            (CLUSTER_HOURS[cluster] * (0.85 + 0.3 * rng.ratio()) * 1000.0).round() / 1000.0;

        let mut row = issue(
            &format!("issue-{index:03}"),
            &format!("KFF-{:03}", 100 + index),
        );
        let title_words: Vec<&str> = (0..3)
            .map(|_| vocabulary[rng.below(vocabulary.len())])
            .collect();
        row.title = format!(
            "Handle {} {} {} for item {index}",
            title_words[0], title_words[1], title_words[2]
        );
        row.description = Some(words.join(" "));
        row.priority = (1 + rng.below(4)) as i32;
        row.project_name = Some("Portal".to_owned());
        row.linear_estimate = None;
        issues.push(row);
        intervals.push(interval(
            &format!("KFF-{:03}", 100 + index),
            index as i64,
            worked,
        ));
        hours.push((format!("KFF-{:03}", 100 + index), worked));
        clusters.push(cluster);
    }

    Synthetic {
        issues,
        intervals,
        hours,
        clusters,
    }
}

/// Seed a database with the synthetic corpus.
pub async fn seed_synthetic(db: &DatabaseConnection, corpus: &Synthetic) {
    seed_issues(db, &corpus.issues).await;
    seed_intervals(db, &corpus.intervals).await;
}

/// The [`FakeExtractor`] behind a counter, so a test can prove a dry run made
/// no request.
pub struct CountingExtractor {
    /// The extractor doing the work.
    pub inner: FakeExtractor,
    /// Calls made so far.
    pub calls: AtomicUsize,
}

impl CountingExtractor {
    /// A counting fake extractor.
    pub fn new() -> Self {
        Self {
            inner: FakeExtractor::new(),
            calls: AtomicUsize::new(0),
        }
    }

    /// How many extractions were asked for.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Default for CountingExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl AspectExtractor for CountingExtractor {
    fn model(&self) -> &str {
        self.inner.model()
    }

    fn extract<'a>(&'a self, content: &'a IssueContent) -> ExtractFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.extract(content)
    }
}

/// An extractor whose calls always fail, for the skip-and-report path of
/// spec 06 §1.
pub struct FailingExtractor;

impl AspectExtractor for FailingExtractor {
    fn model(&self) -> &str {
        "fake/failing"
    }

    fn extract<'a>(&'a self, content: &'a IssueContent) -> ExtractFuture<'a> {
        Box::pin(async move {
            Err(autosched_estimate::Error::Aspects {
                identifier: content.identifier.clone(),
                message: "no JSON today".to_owned(),
            })
        })
    }
}

/// The [`FakeEmbedder`](autosched_estimate::FakeEmbedder) behind a counter.
pub struct CountingEmbedder {
    /// The embedder doing the work.
    pub inner: autosched_estimate::FakeEmbedder,
    /// Requests made so far.
    pub calls: AtomicUsize,
}

impl CountingEmbedder {
    /// A counting fake embedder of `dim` dimensions.
    pub fn new(dim: usize) -> Self {
        Self {
            inner: autosched_estimate::FakeEmbedder::with_dim(dim),
            calls: AtomicUsize::new(0),
        }
    }

    /// How many embeddings requests were made.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Embedder for CountingEmbedder {
    fn model(&self) -> &str {
        self.inner.model()
    }

    fn embed<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.embed(inputs)
    }
}

/// The aspects of `content` as the fake extractor builds them.
pub async fn fake_aspects(content: &IssueContent) -> Aspects {
    let extractor = FakeExtractor::new();
    extractor
        .extract(content)
        .await
        .expect("the fake extractor never fails")
}

/// The content of a cached issue row as the pipeline reads it.
///
/// The corpus has no parents and no sub-issues, so the resolved titles of the
/// pipeline do not add anything.
pub fn content_of(row: &IssueRow) -> IssueContent {
    IssueContent {
        issue_id: row.id.clone(),
        identifier: row.identifier.clone(),
        title: row.title.clone(),
        description: row.description.clone(),
        labels: serde_json::from_str(&row.labels_json).expect("labels"),
        team_key: row.team_key.clone(),
        project_name: row.project_name.clone(),
        parent_title: None,
        children_titles: Vec::new(),
        linear_estimate: row.linear_estimate,
    }
}

/// The stored hours of the synthetic corpus, by identifier.
pub fn hours_map(corpus: &Synthetic) -> std::collections::HashMap<String, f64> {
    corpus.hours.iter().cloned().collect()
}
