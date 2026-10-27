//! Loading what the CLI and the views render.
//!
//! This is the app's *Assembler* (GoF): `autosched-db` returns rows and core
//! types, `autosched-core` holds the algorithms, and this module turns the two
//! into the data the UI and the CLI work on — the issue graph of the
//! configured user (`docs/spec/03`), the working week of the configuration
//! (`docs/spec/04` §Work hours) and the scheduling tree of
//! `docs/spec/04` §Inputs.
//!
//! It lives in the app because it mixes several repositories with the
//! algorithms and the clock: `autosched-db` stays a persistence layer and
//! nothing else consumes the tree.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result, bail};
use autosched_core::issue::{GraphConfig, IssueGraph};
use autosched_core::schedule::{
    HeadInfo, SchedNode, SeqInfo, StrategyParams, served_hours_decayed,
};
use autosched_core::sequence::{self, WorkSequence};
use autosched_core::workhours::WorkSchedule;
use autosched_core::worklog::{Attribution, WorkInterval, worked_hours};
use autosched_db::row::{BucketRow, PlacementRow};
use autosched_db::{Config, repo};
use chrono::{DateTime, NaiveTime, Utc, Weekday};
use chrono_tz::Tz;
use sea_orm::DatabaseConnection;

/// Bucket id of the implicit root of the scheduling tree (spec 04: weight 1,
/// no name; database bucket ids start at 1).
const ROOT_BUCKET_ID: i64 = 0;

/// Weight of the implicit root bucket (spec 04).
const ROOT_BUCKET_WEIGHT: u32 = 1;

/// The Linear user id used as "me" (`docs/spec/03` "Mine").
///
/// `[user] linear_user_id` wins; when it is still empty — the sync fills it
/// from the Linear `viewer` query (`docs/spec/02-linear-sync.md`) — the
/// [`repo::settings::VIEWER`] setting is used. A configuration without a user
/// cannot say what is mine, so it is an error instead of an empty answer.
pub async fn user(db: &DatabaseConnection, config: &Config) -> Result<String> {
    if !config.user.linear_user_id.is_empty() {
        return Ok(config.user.linear_user_id.clone());
    }

    let viewer = repo::settings::get::<String>(db, repo::settings::VIEWER)
        .await
        .with_context(|| {
            format!(
                "setting {} must hold the viewer id as a JSON string",
                repo::settings::VIEWER
            )
        })?;
    match viewer.filter(|viewer| !viewer.is_empty()) {
        Some(viewer) => Ok(viewer),
        None => bail!(
            "no Linear user configured: set [user] linear_user_id in config.toml \
             or run `autosched sync`"
        ),
    }
}

/// The issue-graph configuration of `docs/spec/03` for the configured user.
pub async fn graph_config(db: &DatabaseConnection, config: &Config) -> Result<GraphConfig> {
    let mut graph_config = config.graph_config();
    graph_config.me = user(db, config).await?;
    Ok(graph_config)
}

/// The cached issues and their `blocks` relations, as an [`IssueGraph`].
pub async fn load_issue_graph(db: &DatabaseConnection, config: &Config) -> Result<IssueGraph> {
    let graph_config = graph_config(db, config).await?;
    Ok(repo::issues::load_issue_graph(db, &graph_config).await?)
}

/// The working week of `[work_hours]` (`docs/spec/00-overview.md`
/// §Configuration), as the core [`WorkSchedule`].
///
/// Every value is validated: a configuration that cannot describe a working
/// week is an error, not a silently empty schedule.
pub fn work_schedule(config: &Config) -> Result<WorkSchedule> {
    let work_hours = &config.work_hours;

    let tz: Tz = config.user.timezone.parse().with_context(|| {
        format!(
            "[user] timezone {:?} is not an IANA time zone",
            config.user.timezone
        )
    })?;
    let days: Vec<Weekday> = work_hours
        .days
        .iter()
        .map(|day| weekday(day))
        .collect::<Result<_>>()?;
    let start = clock_time(&work_hours.start)?;
    let end = clock_time(&work_hours.end)?;

    if days.is_empty() {
        bail!("[work_hours] days is empty: no working week");
    }
    if end <= start {
        bail!(
            "[work_hours] end ({}) must be after start ({})",
            work_hours.end,
            work_hours.start
        );
    }
    if !(0.0..=1.0).contains(&work_hours.meeting_fraction) {
        bail!(
            "[work_hours] meeting_fraction must be within 0.0..=1.0, got {}",
            work_hours.meeting_fraction
        );
    }

    Ok(WorkSchedule {
        tz,
        days,
        start,
        end,
        meeting_fraction: work_hours.meeting_fraction,
    })
}

/// A `[work_hours] days` entry (`mon`, `tue`, …).
fn weekday(day: &str) -> Result<Weekday> {
    match day.to_ascii_lowercase().as_str() {
        "mon" => Ok(Weekday::Mon),
        "tue" => Ok(Weekday::Tue),
        "wed" => Ok(Weekday::Wed),
        "thu" => Ok(Weekday::Thu),
        "fri" => Ok(Weekday::Fri),
        "sat" => Ok(Weekday::Sat),
        "sun" => Ok(Weekday::Sun),
        _ => bail!("[work_hours] days: {day:?} is not a three-letter weekday name"),
    }
}

/// A `HH:MM` configuration value.
fn clock_time(value: &str) -> Result<NaiveTime> {
    NaiveTime::parse_from_str(value, "%H:%M")
        .with_context(|| format!("[work_hours] {value:?} is not a HH:MM time"))
}

/// The data the triage and scheduling commands work on.
pub struct Dataset {
    /// The cached issues of the configured user.
    pub graph: IssueGraph,
    /// Estimated hours per issue id (spec 06); leaves that are missing fall
    /// back to the core default.
    pub estimates: HashMap<String, f64>,
    /// Worked hours per ticket identifier (spec 05).
    pub worked: HashMap<String, f64>,
    /// Root issue ids placed in a bucket.
    pub placed: HashSet<String>,
    /// Root issue ids discarded from triage.
    pub discarded: HashSet<String>,
}

impl Dataset {
    /// Load the whole dataset from the database and the configuration.
    pub async fn load(db: &DatabaseConnection, config: &Config) -> Result<Self> {
        let graph = load_issue_graph(db, config).await?;
        Ok(Self {
            graph,
            estimates: estimates(db).await?,
            worked: worked(db).await?,
            placed: repo::placements::placed_issue_ids(db)
                .await?
                .into_iter()
                .collect(),
            discarded: repo::discards::discarded_issue_ids(db)
                .await?
                .into_iter()
                .collect(),
        })
    }
}

/// Estimated hours per issue id.
pub async fn estimates(db: &DatabaseConnection) -> Result<HashMap<String, f64>> {
    Ok(repo::estimates::estimates(db)
        .await?
        .into_iter()
        .map(|estimate| (estimate.issue_id, estimate.hours))
        .collect())
}

/// Worked hours per ticket identifier (spec 05: the union of the work
/// intervals of a ticket).
pub async fn worked(db: &DatabaseConnection) -> Result<HashMap<String, f64>> {
    let intervals = repo::worklog::intervals(db).await?;
    Ok(worked_hours(&intervals, Attribution::Full))
}

/// Build the scheduling tree of `docs/spec/04` §Inputs from the database.
///
/// The tree mirrors the bucket tree, with the placed sequences as leaves; the
/// implicit root bucket (weight 1, no name) holds the top-level buckets and
/// the placements in the root. Sequences without an actionable head are
/// dropped, like idle sequences are excluded from scheduling (spec 03).
///
/// `now` is the instant the history decay is measured from; the caller reads
/// it from the injected [`Clock`](autosched_core::clock::Clock).
pub async fn load_sched_tree(
    db: &DatabaseConnection,
    graph: &IssueGraph,
    params: &StrategyParams,
    now: DateTime<Utc>,
) -> Result<SchedNode> {
    let buckets = repo::buckets::list(db).await?;
    let placements = repo::placements::list(db).await?;
    let intervals = repo::worklog::intervals(db).await?;

    let assembly = Assembly {
        graph,
        params,
        now,
        estimates: estimates(db).await?,
        worked: worked_hours(&intervals, Attribution::Full),
        intervals,
        buckets: &buckets,
        placements: &placements,
        children: children_by_parent(&buckets, &placements),
    };

    Ok(SchedNode::Bucket {
        id: ROOT_BUCKET_ID,
        name: String::new(),
        weight: ROOT_BUCKET_WEIGHT,
        children: assembly.build(None)?,
    })
}

/// One child of a bucket: an index into the bucket or the placement list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Child {
    /// A sub-bucket.
    Bucket(usize),
    /// A sequence placed in the bucket.
    Sequence(usize),
}

/// The children of every bucket (and of the implicit root), in position order.
///
/// Buckets and placements have independent position spaces (they are two
/// tables), so ties are broken by kind — buckets first — and then by the bucket
/// name / root issue id, which keeps the tree deterministic.
fn children_by_parent(
    buckets: &[BucketRow],
    placements: &[PlacementRow],
) -> HashMap<Option<i32>, Vec<Child>> {
    let mut children: HashMap<Option<i32>, Vec<Child>> = HashMap::new();
    for (index, bucket) in buckets.iter().enumerate() {
        children
            .entry(bucket.parent_id)
            .or_default()
            .push(Child::Bucket(index));
    }
    for (index, placement) in placements.iter().enumerate() {
        children
            .entry(placement.bucket_id)
            .or_default()
            .push(Child::Sequence(index));
    }
    for siblings in children.values_mut() {
        siblings.sort_by(|left, right| {
            let (left_position, left_rank, left_id) = sort_key(buckets, placements, *left);
            let (right_position, right_rank, right_id) = sort_key(buckets, placements, *right);
            left_position
                .partial_cmp(&right_position)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left_rank.cmp(&right_rank))
                .then_with(|| left_id.cmp(&right_id))
        });
    }
    children
}

/// `(position, kind, id)` of a child, the sort key of its sibling list.
fn sort_key(buckets: &[BucketRow], placements: &[PlacementRow], child: Child) -> (f64, u8, String) {
    match child {
        Child::Bucket(index) => {
            let bucket = &buckets[index];
            (bucket.position, 0, bucket.name.clone())
        }
        Child::Sequence(index) => {
            let placement = &placements[index];
            (placement.position, 1, placement.issue_id.clone())
        }
    }
}

/// Everything the tree assembly reads, resolved once.
struct Assembly<'a> {
    graph: &'a IssueGraph,
    params: &'a StrategyParams,
    now: DateTime<Utc>,
    estimates: HashMap<String, f64>,
    worked: HashMap<String, f64>,
    intervals: Vec<WorkInterval>,
    buckets: &'a [BucketRow],
    placements: &'a [PlacementRow],
    children: HashMap<Option<i32>, Vec<Child>>,
}

impl Assembly<'_> {
    /// The children of `parent` (`None` = implicit root).
    fn build(&self, parent: Option<i32>) -> Result<Vec<SchedNode>> {
        let Some(children) = self.children.get(&parent) else {
            return Ok(Vec::new());
        };

        let mut nodes = Vec::with_capacity(children.len());
        for child in children {
            match *child {
                Child::Bucket(index) => {
                    let bucket = &self.buckets[index];
                    let weight = u32::try_from(bucket.weight).with_context(|| {
                        format!("bucket {} has weight {}", bucket.id, bucket.weight)
                    })?;
                    nodes.push(SchedNode::Bucket {
                        id: i64::from(bucket.id),
                        name: bucket.name.clone(),
                        weight,
                        children: self.build(Some(bucket.id))?,
                    });
                }
                Child::Sequence(index) => {
                    let placement = &self.placements[index];
                    if let Some(node) = self.sequence(&placement.issue_id) {
                        nodes.push(node);
                    }
                }
            }
        }
        Ok(nodes)
    }

    /// One placed sequence, or `None` when it must not appear in the tree.
    ///
    /// A placement whose root is not cached (or whose root was canceled in
    /// Linear) has no sequence anymore: spec 03 gives a canceled root no
    /// sequence at all, so the placement is skipped with a warning. A sequence
    /// without an actionable head is idle and never schedulable (spec 03), so
    /// it is skipped as well — the bucket tree of the UI keeps showing it,
    /// which is why the tree built here is the *schedulable* tree.
    fn sequence(&self, root_id: &str) -> Option<SchedNode> {
        let Some(seq) = sequence::sequence_for_root(self.graph, root_id) else {
            tracing::warn!(
                issue = root_id,
                "placement of an unknown or canceled sequence is ignored"
            );
            return None;
        };

        let heads = self.heads(&seq);
        if heads.is_empty() {
            return None;
        }

        Some(SchedNode::Sequence(SeqInfo {
            root_id: seq.root_id.clone(),
            heads,
            priority: sequence::sequence_priority(self.graph, &seq),
            deadlines: sequence::sequence_deadlines(self.graph, &seq),
            remaining_hours: sequence::remaining_hours(
                self.graph,
                &seq,
                &self.estimates,
                &self.worked,
            ),
            served_hours_decayed: self.served_hours(&seq),
        }))
    }

    /// The actionable heads of `seq`, in the order the scheduler would consume
    /// them (spec 04 `SeqInfo::heads`).
    fn heads(&self, seq: &WorkSequence) -> Vec<HeadInfo> {
        sequence::heads_in_order(self.graph, seq, &HashSet::new())
            .into_iter()
            .map(|issue_id| {
                let node = self
                    .graph
                    .node(&issue_id)
                    .expect("heads_in_order only returns cached leaves");
                HeadInfo {
                    issue_id,
                    identifier: node.identifier.clone(),
                    title: node.title.clone(),
                    remaining_hours: sequence::leaf_remaining_hours(
                        node,
                        &self.estimates,
                        &self.worked,
                    ),
                }
            })
            .collect()
    }

    /// Served hours of `seq`, decayed (spec 04 §History).
    fn served_hours(&self, seq: &WorkSequence) -> f64 {
        let tickets: HashSet<&str> = seq
            .members
            .iter()
            .filter_map(|member_id| self.graph.node(member_id))
            .map(|member| member.identifier.as_str())
            .collect();
        let intervals: Vec<(DateTime<Utc>, DateTime<Utc>)> = self
            .intervals
            .iter()
            .filter(|interval| tickets.contains(interval.ticket.as_str()))
            .map(|interval| (interval.start, interval.end))
            .collect();

        served_hours_decayed(&intervals, self.now, self.params)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::demo;
    use chrono::Duration;
    use serde_json::json;

    /// A database seeded with the demo dataset.
    async fn demo_db() -> DatabaseConnection {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");
        db
    }

    /// The demo configuration with an *empty* user, like a fresh
    /// `config.toml`: the user then comes from the viewer setting.
    fn fresh_config() -> Config {
        let mut config = demo::config();
        config.user.linear_user_id = String::new();
        config
    }

    /// The identifier of a tree node (buckets by name, sequences by root id).
    fn node_name<'a>(graph: &'a IssueGraph, node: &'a SchedNode) -> &'a str {
        match node {
            SchedNode::Bucket { name, .. } => name.as_str(),
            SchedNode::Sequence(info) => graph
                .node(&info.root_id)
                .expect("a seeded sequence root is cached")
                .identifier
                .as_str(),
        }
    }

    fn children_of<'a>(tree: &'a SchedNode, name: &str) -> &'a [SchedNode] {
        match tree {
            SchedNode::Bucket { children, .. } if name.is_empty() => children,
            SchedNode::Bucket { children, .. } => children
                .iter()
                .find(|child| matches!(child, SchedNode::Bucket { name: child_name, .. } if child_name == name))
                .and_then(|child| match child {
                    SchedNode::Bucket { children, .. } => Some(children.as_slice()),
                    SchedNode::Sequence(_) => None,
                })
                .expect("the bucket exists"),
            SchedNode::Sequence(_) => panic!("the root of the tree is a bucket"),
        }
    }

    /// Asserts that two hour figures are within `tolerance`.
    fn assert_close(left: f64, right: f64, tolerance: f64) {
        assert!(
            (left - right).abs() < tolerance,
            "expected {left} to be within {tolerance} of {right}"
        );
    }

    fn sequence<'a>(tree: &'a SchedNode, root: &str) -> &'a SeqInfo {
        fn find<'a>(nodes: &'a [SchedNode], root: &str) -> Option<&'a SeqInfo> {
            for node in nodes {
                match node {
                    SchedNode::Bucket { children, .. } => {
                        if let Some(found) = find(children, root) {
                            return Some(found);
                        }
                    }
                    SchedNode::Sequence(info) if info.root_id == demo::issue_id(root) => {
                        return Some(info);
                    }
                    SchedNode::Sequence(_) => {}
                }
            }
            None
        }

        find(
            match tree {
                SchedNode::Bucket { children, .. } => children,
                SchedNode::Sequence(_) => std::slice::from_ref(tree),
            },
            root,
        )
        .unwrap_or_else(|| panic!("sequence {root} is in the tree"))
    }

    async fn demo_tree(params: &StrategyParams) -> (DatabaseConnection, IssueGraph, SchedNode) {
        let db = demo_db().await;
        let graph = load_issue_graph(&db, &fresh_config()).await.expect("graph");
        let tree = load_sched_tree(&db, &graph, params, demo::now())
            .await
            .expect("tree");
        (db, graph, tree)
    }

    #[tokio::test]
    async fn the_user_falls_back_to_the_viewer_setting() {
        let db = demo_db().await;
        assert_eq!(user(&db, &fresh_config()).await.expect("user"), demo::USER);

        let mut config = fresh_config();
        config.user.linear_user_id = "user-configured".to_owned();
        assert_eq!(user(&db, &config).await.expect("user"), "user-configured");
    }

    #[tokio::test]
    async fn a_database_without_a_user_is_an_error() {
        let db = autosched_db::testing::memory_db().await;
        let error = user(&db, &fresh_config()).await.expect_err("no user");
        assert!(
            error.to_string().contains("linear_user_id"),
            "error was {error}"
        );
    }

    #[tokio::test]
    async fn the_graph_config_uses_the_resolved_user() {
        let db = demo_db().await;
        let config = fresh_config();
        assert_eq!(
            graph_config(&db, &config).await.expect("config").me,
            demo::USER
        );
        assert_eq!(
            graph_config(&db, &config)
                .await
                .expect("config")
                .hard_deadline_label,
            config.linear.hard_deadline_label
        );
    }

    #[test]
    fn the_default_working_week_parses() {
        assert_eq!(
            work_schedule(&Config::default()).expect("the defaults are valid"),
            WorkSchedule::default()
        );
    }

    #[test]
    fn an_invalid_working_week_is_an_error() {
        let mut config = Config::default();
        config.work_hours.days = vec!["monday".to_owned()];
        let error = work_schedule(&config).expect_err("not a weekday");
        assert!(error.to_string().contains("monday"), "error was {error}");

        let mut config = Config::default();
        config.work_hours.start = "9h".to_owned();
        assert!(work_schedule(&config).is_err());

        let mut config = Config::default();
        config.work_hours.days = Vec::new();
        assert!(work_schedule(&config).is_err());

        let mut config = Config::default();
        config.work_hours.end = "08:00".to_owned();
        assert!(work_schedule(&config).is_err());

        let mut config = Config::default();
        config.work_hours.meeting_fraction = 1.5;
        assert!(work_schedule(&config).is_err());

        let mut config = Config::default();
        config.user.timezone = "Mars/Olympus".to_owned();
        assert!(work_schedule(&config).is_err());
    }

    #[tokio::test]
    async fn the_tree_mirrors_the_buckets_and_the_placements() {
        let params = StrategyParams::default();
        let (_, graph, tree) = demo_tree(&params).await;

        let SchedNode::Bucket {
            id, name, weight, ..
        } = &tree
        else {
            panic!("the root of the tree is a bucket")
        };
        assert_eq!((*id, name.as_str(), *weight), (0, "", 1));

        // Top level: the three top-level buckets interleaved with the root
        // placements by position. REMY-20 is idle, so it is not schedulable.
        assert_eq!(
            children_of(&tree, "")
                .iter()
                .map(|node| node_name(&graph, node))
                .collect::<Vec<_>>(),
            [
                "Clients", "LOG-20", "Internal", "LOG-32", "Someday", "REMY-5"
            ]
        );

        // `Clients` holds its two buckets, in position order.
        assert_eq!(
            children_of(&tree, "Clients")
                .iter()
                .map(|node| node_name(&graph, node))
                .collect::<Vec<_>>(),
            ["Primagaz", "Food@Home"]
        );
        let weights: Vec<u32> = children_of(&tree, "Clients")
            .iter()
            .map(|node| match node {
                SchedNode::Bucket { weight, .. } => *weight,
                SchedNode::Sequence(_) => panic!("Primagaz and Food@Home are buckets"),
            })
            .collect();
        assert_eq!(weights, [10, 10]);

        // A bucket with weight 0 stays in the tree (the UI shows it killed);
        // the scheduler drops it.
        let someday = children_of(&tree, "Someday");
        assert_eq!(someday.len(), 1);
        assert!(matches!(someday[0], SchedNode::Sequence(_)));
        assert!(!matches!(
            children_of(&tree, "Someday")[0],
            SchedNode::Bucket { .. }
        ));
    }

    #[tokio::test]
    async fn a_sequence_carries_heads_priority_deadlines_and_history() {
        let params = StrategyParams::default();
        let (_, _, tree) = demo_tree(&params).await;

        // Primagaz: the head skips the blocked GAZ-102 and the leaf assigned
        // to somebody else; remaining hours come from the estimates and the
        // worked intervals.
        let primagaz = sequence(&tree, "GAZ-100");
        assert_eq!(
            primagaz
                .heads
                .iter()
                .map(|head| head.identifier.as_str())
                .collect::<Vec<_>>(),
            ["GAZ-103"],
            "only GAZ-103 is actionable"
        );
        // GAZ-103 is estimated at 4 h and has ~1 h of derived work intervals
        // (the trailing pad of the interval derivation adds a few minutes).
        assert_close(primagaz.heads[0].remaining_hours, 3.0, 0.2);
        assert_eq!(primagaz.priority, 2);
        assert_eq!(
            primagaz.deadlines,
            vec![sequence::Deadline {
                date: demo::date() + Duration::days(14),
                hard: false
            }],
            "the soft deadline of GAZ-103"
        );
        // GAZ-102 5.0 + GAZ-103 (4.0 − its worked hours) ≈ 7.9. GAZ-100 and
        // GAZ-101 are not leaves.
        assert_close(primagaz.remaining_hours, 7.9, 0.2);
        assert!(
            primagaz.served_hours_decayed > 0.0,
            "GAZ-100, GAZ-101 and GAZ-103 have work intervals"
        );

        // Food@Home: the hard deadline of FAH-52 is the sequence deadline.
        let food = sequence(&tree, "FAH-50");
        assert_eq!(food.heads[0].identifier, "FAH-52");
        assert_eq!(
            food.heads[0].remaining_hours, 6.0,
            "FAH-52 has no work history, so its estimate is its remaining work"
        );
        assert_eq!(
            food.deadlines,
            vec![sequence::Deadline {
                date: demo::date() + Duration::days(3),
                hard: true
            }]
        );

        // Logistics: an overdue soft deadline and a resolved blocker.
        let logistics = sequence(&tree, "LOG-20");
        assert_eq!(logistics.heads[0].identifier, "LOG-22");
        assert_eq!(
            logistics.deadlines,
            vec![sequence::Deadline {
                date: demo::date() - Duration::days(3),
                hard: false
            }]
        );

        // Kerfufoo: a canceled spike is not part of the sequence, and the
        // head follows the review state of KFF-302.
        let kerfufoo = sequence(&tree, "KFF-300");
        assert_eq!(
            kerfufoo
                .heads
                .iter()
                .map(|head| head.identifier.as_str())
                .collect::<Vec<_>>(),
            ["KFF-301", "KFF-303"],
            "KFF-302 is in review, KFF-303 follows once KFF-301 is done"
        );
    }

    #[tokio::test]
    async fn a_sequence_without_work_history_has_no_served_hours() {
        let params = StrategyParams::default();
        let (_, _, tree) = demo_tree(&params).await;
        assert_eq!(sequence(&tree, "FAH-61").served_hours_decayed, 0.0);
    }

    #[tokio::test]
    async fn the_scheduler_never_suggests_a_killed_bucket() {
        let params = StrategyParams::default();
        let (_, _, tree) = demo_tree(&params).await;
        let work_schedule = WorkSchedule::default();
        let focus = autosched_core::schedule::ScheduleFocusHours::new(demo::now(), &work_schedule);

        let suggestions = autosched_core::schedule::schedule(&tree, &params, &focus);
        assert!(!suggestions.is_empty());
        for suggestion in &suggestions {
            assert!(
                !suggestion.bucket_path.iter().any(|name| name == "Someday"),
                "{} came from a killed bucket",
                suggestion.identifier
            );
            assert_ne!(suggestion.identifier, "FAH-61");
        }
        assert!(
            suggestions
                .iter()
                .any(|suggestion| suggestion.identifier == "GAZ-103"),
            "the placed sequences are schedulable"
        );
    }

    #[tokio::test]
    async fn a_placement_of_an_unknown_sequence_is_ignored() {
        let params = StrategyParams::default();
        let (db, _, tree) = demo_tree(&params).await;

        repo::placements::append(&db, "some-issue-that-is-not-cached", None, demo::now())
            .await
            .expect("place");
        let graph = load_issue_graph(&db, &fresh_config()).await.expect("graph");
        let with_stray = load_sched_tree(&db, &graph, &params, demo::now())
            .await
            .expect("tree");

        assert_eq!(
            children_of(&with_stray, "").len(),
            children_of(&tree, "").len(),
            "the stray placement adds no node"
        );
    }

    #[tokio::test]
    async fn the_dataset_maps_discards_and_placements() {
        let db = demo_db().await;
        let dataset = Dataset::load(&db, &fresh_config()).await.expect("dataset");
        assert_eq!(dataset.placed.len(), 8);
        assert_eq!(dataset.discarded.len(), 2);
        assert_eq!(dataset.estimates.len(), 28);
        assert!(dataset.worked["GAZ-100"] > 0.0);
        assert_eq!(dataset.graph.config().me, demo::USER);

        let triage = sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded);
        assert_eq!(triage.len(), 8);
    }

    #[tokio::test]
    async fn a_viewer_setting_that_is_not_a_string_is_an_error() {
        let db = autosched_db::testing::memory_db().await;
        autosched_db::repo::settings::set(&db, autosched_db::repo::settings::VIEWER, &json!(7))
            .await
            .expect("set");
        let error = user(&db, &fresh_config()).await.expect_err("not a string");
        assert!(
            error
                .to_string()
                .contains(autosched_db::repo::settings::VIEWER),
            "error was {error:#}"
        );
    }
}
