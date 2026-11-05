//! The issue graph: a pure, IO-free view of the cached Linear issues.
//!
//! Everything in `autosched-core` works on an [`IssueGraph`] built from cached
//! issues plus their `blocks` relations (see `docs/spec/03-work-sequences.md`).
//! `autosched-db` is responsible for loading one (`load_issue_graph(conn)`);
//! this module only defines the types and the graph arithmetic.

use std::cmp::Ordering;
use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

/// How long a closed ticket keeps its row in the Work buckets tree
/// (`docs/spec/08-ui.md` §Work buckets). Fixed by the spec, not a setting.
pub const CLOSED_BUCKETS_VISIBLE_DAYS: i64 = 7;

/// The kind of a Linear workflow state (Linear's `state.type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StateType {
    /// Triage.
    Triage,
    /// Backlog.
    Backlog,
    /// Unstarted (e.g. "Todo").
    Unstarted,
    /// Started (e.g. "In Progress").
    Started,
    /// Completed (done).
    Completed,
    /// Canceled (wontfix).
    Canceled,
    /// Marked as a duplicate of another issue; treated like
    /// [`StateType::Canceled`].
    Duplicate,
}

impl StateType {
    /// `true` for [`StateType::Completed`], [`StateType::Canceled`] and
    /// [`StateType::Duplicate`].
    pub fn is_closed(self) -> bool {
        matches!(
            self,
            StateType::Completed | StateType::Canceled | StateType::Duplicate
        )
    }

    /// `true` for [`StateType::Canceled`] and [`StateType::Duplicate`]: the
    /// issue will not be worked on.
    pub fn is_canceled(self) -> bool {
        matches!(self, StateType::Canceled | StateType::Duplicate)
    }
}

/// The name of a Linear priority (`0` none, `1` urgent … `4` low), or `None`
/// for "no priority".
///
/// The label the UI shows next to a ticket; the sort rank is
/// [`priority_rank`].
pub fn priority_label(priority: u8) -> Option<&'static str> {
    match priority {
        1 => Some("Urgent"),
        2 => Some("High"),
        3 => Some("Medium"),
        4 => Some("Low"),
        _ => None,
    }
}

/// Maps a Linear priority (`0` none, `1` urgent, `2` high, `3` medium,
/// `4` low) to its rank for sorting: Urgent = 0 … None = 4.
pub fn priority_rank(priority: u8) -> u8 {
    match priority {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        _ => 4,
    }
}

/// One cached Linear issue, as needed by the graph algorithms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IssueNode {
    /// Linear UUID.
    pub id: String,
    /// Human readable identifier, e.g. `KFF-129`.
    pub identifier: String,
    /// Title.
    pub title: String,
    /// Linear URL of the issue, for the pages that link back to it.
    pub url: String,
    /// State kind.
    pub state_type: StateType,
    /// State name as configured in Linear, e.g. `In Review`.
    pub state_name: String,
    /// Linear priority: `0` none … `4` low.
    pub priority: u8,
    /// Deadline, when the issue has one.
    pub due_date: Option<NaiveDate>,
    /// Label names.
    pub labels: Vec<String>,
    /// Linear UUID of the parent issue (may be absent from the cache).
    pub parent_id: Option<String>,
    /// Order among sub-issues, when set.
    pub sub_issue_sort_order: Option<f64>,
    /// Linear `sortOrder`.
    pub sort_order: f64,
    /// Assignee's Linear UUID.
    pub assignee_id: Option<String>,
    /// Creator's Linear UUID.
    pub creator_id: Option<String>,
    /// Creator or assignee is the configured user (computed at sync time).
    pub is_mine: bool,
    /// Archived in Linear.
    pub archived: bool,
    /// When the issue was closed (`completed_at`, else `canceled_at`),
    /// `None` for an open or never-closed one.
    pub closed_at: Option<DateTime<Utc>>,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
}

impl IssueNode {
    /// Closed = `state_type ∈ {Completed, Canceled}` or archived.
    pub fn is_closed(&self) -> bool {
        self.archived || self.state_type.is_closed()
    }

    /// Canceled (and not via `archived`).
    pub fn is_canceled(&self) -> bool {
        self.state_type.is_canceled()
    }

    /// `true` when the ticket was closed — state type `Completed` or `Canceled`
    /// — more than [`CLOSED_BUCKETS_VISIBLE_DAYS`] before `now`: the Work
    /// buckets tree hides it and its subtree (spec 08 §Work buckets).
    ///
    /// A closed row without a `closed_at` stays visible: it was cached before
    /// the column existed, and the next sync fills it.
    pub fn hidden_from_buckets(&self, now: DateTime<Utc>) -> bool {
        self.state_type.is_closed()
            && self.closed_at.is_some_and(|closed_at| {
                now.signed_duration_since(closed_at) > TimeDelta::days(CLOSED_BUCKETS_VISIBLE_DAYS)
            })
    }

    /// The sort key used to order this issue among its siblings.
    pub fn child_sort_key(&self) -> f64 {
        self.sub_issue_sort_order.unwrap_or(self.sort_order)
    }
}

/// Configuration that is not part of the cached issue rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphConfig {
    /// The Linear user ids that are "me" — one per connected Linear account
    /// (`docs/spec/13-multi-account.md`: "Mine" is per account).
    pub me: Vec<String>,
    /// State names counted as "in review" (case-insensitive).
    pub review_state_names: Vec<String>,
    /// Label name marking a hard deadline (case-insensitive).
    pub hard_deadline_label: String,
}

impl Default for GraphConfig {
    fn default() -> Self {
        Self {
            me: Vec::new(),
            review_state_names: vec![
                "In Review".to_string(),
                "Review".to_string(),
                "To be tested".to_string(),
                "QA".to_string(),
            ],
            hard_deadline_label: "Hard Deadline".to_string(),
        }
    }
}

impl GraphConfig {
    /// `true` if `user_id` is one of the connected accounts' viewers
    /// (`docs/spec/13-multi-account.md`).
    pub fn is_me(&self, user_id: &str) -> bool {
        self.me.iter().any(|me| me == user_id)
    }

    /// `true` if `state_name` is one of [`GraphConfig::review_state_names`]
    /// (case-insensitive).
    pub fn is_review_state(&self, state_name: &str) -> bool {
        self.review_state_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(state_name))
    }

    /// `true` if `label` is the configured hard-deadline label
    /// (case-insensitive).
    pub fn is_hard_deadline_label(&self, label: &str) -> bool {
        label.eq_ignore_ascii_case(&self.hard_deadline_label)
    }
}

/// An immutable issue graph: nodes by id, sorted children, blockers by blocked
/// id, plus the [`GraphConfig`] used by the derived predicates.
///
/// * `children`: for every node present in the graph, its **non-canceled**
///   children sorted by `(sub_issue_sort_order ?? sort_order, created_at, id)`.
/// * `blockers`: for every blocked issue, the ids of the issues that block it
///   (a `blocks` relation `blocker → blocked`).
#[derive(Debug, Clone, Default)]
pub struct IssueGraph {
    config: GraphConfig,
    nodes: HashMap<String, IssueNode>,
    children: HashMap<String, Vec<String>>,
    blockers: HashMap<String, Vec<String>>,
}

impl IssueGraph {
    /// Builds a graph from `nodes`, with a default [`GraphConfig`].
    pub fn new(nodes: impl IntoIterator<Item = IssueNode>) -> Self {
        let mut graph = Self::default();
        for node in nodes {
            graph.nodes.insert(node.id.clone(), node);
        }
        graph.rebuild_children();
        graph
    }

    /// Replaces the configuration. Children do not depend on it, so nothing
    /// needs recomputing.
    pub fn set_config(&mut self, config: GraphConfig) {
        self.config = config;
    }

    /// The configuration used by `is_in_review` / `is_done_ish` /
    /// `hard_deadline_label`.
    pub fn config(&self) -> &GraphConfig {
        &self.config
    }

    /// Records a `blocks` relation: `blocker_id` blocks `blocked_id`.
    pub fn add_blocker(&mut self, blocker_id: impl Into<String>, blocked_id: impl Into<String>) {
        let blocked_id = blocked_id.into();
        let blocker_id = blocker_id.into();
        let entry = self.blockers.entry(blocked_id).or_default();
        if !entry.contains(&blocker_id) {
            entry.push(blocker_id);
        }
    }

    /// The node with this id, if cached.
    pub fn node(&self, id: &str) -> Option<&IssueNode> {
        self.nodes.get(id)
    }

    /// All cached nodes, in no particular order.
    pub fn nodes(&self) -> impl Iterator<Item = &IssueNode> {
        self.nodes.values()
    }

    /// The non-canceled children of `id`, sorted. Empty for unknown ids.
    pub fn children_of(&self, id: &str) -> &[String] {
        self.children.get(id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// The ids blocking `id`. Empty when it has no active relation.
    pub fn blockers_of(&self, id: &str) -> &[String] {
        self.blockers.get(id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// `true` if any issue blocking `id` counts as active (see
    /// [`IssueGraph::is_active_blocker`]).
    pub fn has_active_blocker(&self, id: &str) -> bool {
        self.blockers_of(id)
            .iter()
            .any(|blocker| self.is_active_blocker(blocker))
    }

    /// `true` unless the blocker is known **and** closed. Unknown blockers
    /// (not cached) count as active — we cannot prove they are done.
    pub fn is_active_blocker(&self, blocker_id: &str) -> bool {
        match self.nodes.get(blocker_id) {
            Some(node) => !node.is_closed(),
            None => true,
        }
    }

    /// `true` if the issue is known and closed (completed, canceled or
    /// archived). Unknown ids are not closed.
    pub fn is_closed(&self, id: &str) -> bool {
        self.nodes.get(id).is_some_and(IssueNode::is_closed)
    }

    /// `true` if the issue is not closed and its state name is one of the
    /// configured review state names.
    pub fn is_in_review(&self, id: &str) -> bool {
        match self.nodes.get(id) {
            Some(node) => !node.is_closed() && self.config.is_review_state(&node.state_name),
            None => false,
        }
    }

    /// Done-ish = closed or in review.
    pub fn is_done_ish(&self, id: &str) -> bool {
        self.is_closed(id) || self.is_in_review(id)
    }

    /// `true` if `id` is the topmost mine ancestor of itself, i.e. its parent
    /// is absent from the graph or is not mine.
    pub fn is_sequence_root(&self, id: &str) -> bool {
        match self
            .nodes
            .get(id)
            .and_then(|node| node.parent_id.as_deref())
            .and_then(|parent_id| self.nodes.get(parent_id))
        {
            Some(parent) => !parent.is_mine,
            None => true,
        }
    }

    /// Recomputes the sorted children index. Called whenever the node set
    /// changes.
    fn rebuild_children(&mut self) {
        self.children.clear();
        let nodes = &self.nodes;
        let children = &mut self.children;
        for node in nodes.values() {
            if node.is_canceled() {
                continue;
            }
            if let Some(parent_id) = node.parent_id.as_ref()
                && nodes.contains_key(parent_id)
            {
                children
                    .entry(parent_id.clone())
                    .or_default()
                    .push(node.id.clone());
            }
        }
        for ids in children.values_mut() {
            ids.sort_by(|a, b| compare_children(nodes.get(a), nodes.get(b)));
        }
    }
}

/// Ordering of two siblings by `(sub_issue_sort_order ?? sort_order,
/// created_at, id)`.
fn compare_children(a: Option<&IssueNode>, b: Option<&IssueNode>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a
            .child_sort_key()
            .partial_cmp(&b.child_sort_key())
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id)),
        (None, _) => Ordering::Greater,
        (_, None) => Ordering::Less,
    }
}

/// Test helpers for building [`IssueGraph`]s. Available in unit tests of this
/// crate and, with the `testing` feature, from any other crate's tests.
#[cfg(any(test, feature = "testing"))]
mod testing {
    use super::{GraphConfig, IssueGraph, IssueNode, StateType};
    use chrono::{DateTime, NaiveDate, TimeDelta, Utc};

    /// Fluent builder for an [`IssueGraph`].
    ///
    /// ```ignore
    /// let graph = GraphBuilder::new()
    ///     .me("u-me")
    ///     .node("A", "KFF-1", |n| n.title("Root").mine().state(StateType::Started))
    ///     .node("B", "KFF-2", |n| n.parent("A").creator("u-me").due(2026, 10, 30))
    ///     .blocker("B", "A")
    ///     .build();
    /// ```
    #[derive(Debug, Clone, Default)]
    pub struct GraphBuilder {
        config: GraphConfig,
        nodes: Vec<NodeBuilder>,
        blockers: Vec<(String, String)>,
    }

    impl GraphBuilder {
        /// An empty builder with a default [`GraphConfig`].
        pub fn new() -> Self {
            Self::default()
        }

        /// Sets the configured user ("me"). Nodes that do not explicitly say
        /// otherwise become `is_mine` when their assignee or creator is `me`
        /// (the same rule the sync uses).
        pub fn me(mut self, me: impl Into<String>) -> Self {
            self.config.me = vec![me.into()];
            self
        }

        /// Sets the viewers of every connected account: a node that does not
        /// explicitly say otherwise is mine when its assignee or creator is one
        /// of them (spec 13).
        pub fn viewers<I, S>(mut self, me: I) -> Self
        where
            I: IntoIterator<Item = S>,
            S: Into<String>,
        {
            self.config.me = me.into_iter().map(Into::into).collect();
            self
        }

        /// Replaces the whole configuration, including `me`.
        pub fn config(mut self, config: GraphConfig) -> Self {
            self.config = config;
            self
        }

        /// Sets the review state names.
        pub fn review_state_names<I, S>(mut self, names: I) -> Self
        where
            I: IntoIterator<Item = S>,
            S: Into<String>,
        {
            self.config.review_state_names = names.into_iter().map(Into::into).collect();
            self
        }

        /// Sets the hard-deadline label.
        pub fn hard_deadline_label(mut self, label: impl Into<String>) -> Self {
            self.config.hard_deadline_label = label.into();
            self
        }

        /// Adds an issue with the given id and identifier; `f` tweaks it.
        pub fn node<F>(mut self, id: impl Into<String>, identifier: impl Into<String>, f: F) -> Self
        where
            F: FnOnce(NodeBuilder) -> NodeBuilder,
        {
            let node = f(NodeBuilder::new(id, identifier));
            self.nodes.push(node);
            self
        }

        /// Adds a `blocks` relation: `blocker_id` blocks `blocked_id`.
        pub fn blocker(
            mut self,
            blocker_id: impl Into<String>,
            blocked_id: impl Into<String>,
        ) -> Self {
            self.blockers.push((blocker_id.into(), blocked_id.into()));
            self
        }

        /// Builds the graph.
        pub fn build(self) -> IssueGraph {
            let config = self.config.clone();
            let nodes: Vec<IssueNode> = self
                .nodes
                .into_iter()
                .map(|builder| {
                    let computed_mine = builder
                        .assignee_id
                        .as_deref()
                        .is_some_and(|id| config.is_me(id))
                        || builder
                            .creator_id
                            .as_deref()
                            .is_some_and(|id| config.is_me(id));
                    let is_mine = builder.mine.unwrap_or(computed_mine);
                    IssueNode {
                        id: builder.id,
                        identifier: builder.identifier,
                        title: builder.title,
                        url: builder.url,
                        state_type: builder.state_type,
                        state_name: builder.state_name,
                        priority: builder.priority,
                        due_date: builder.due_date,
                        labels: builder.labels,
                        parent_id: builder.parent_id,
                        sub_issue_sort_order: builder.sub_issue_sort_order,
                        sort_order: builder.sort_order,
                        assignee_id: builder.assignee_id,
                        creator_id: builder.creator_id,
                        is_mine,
                        archived: builder.archived,
                        closed_at: builder.closed_at,
                        created_at: builder.created_at,
                    }
                })
                .collect();
            let mut graph = IssueGraph::new(nodes);
            graph.set_config(self.config);
            for (blocker, blocked) in self.blockers {
                graph.add_blocker(blocker, blocked);
            }
            graph
        }
    }

    /// Per-issue builder used by [`GraphBuilder::node`].
    #[derive(Debug, Clone)]
    pub struct NodeBuilder {
        id: String,
        identifier: String,
        title: String,
        url: String,
        state_type: StateType,
        state_name: String,
        priority: u8,
        due_date: Option<NaiveDate>,
        labels: Vec<String>,
        parent_id: Option<String>,
        sub_issue_sort_order: Option<f64>,
        sort_order: f64,
        assignee_id: Option<String>,
        creator_id: Option<String>,
        mine: Option<bool>,
        archived: bool,
        closed_at: Option<DateTime<Utc>>,
        created_at: DateTime<Utc>,
    }

    impl Default for NodeBuilder {
        fn default() -> Self {
            Self::new(String::new(), String::new())
        }
    }

    impl NodeBuilder {
        /// A node with defaults: unstarted, priority none, no parent, no
        /// labels, no due date, created at the Unix epoch.
        pub fn new(id: impl Into<String>, identifier: impl Into<String>) -> Self {
            let identifier = identifier.into();
            Self {
                title: identifier.clone(),
                id: id.into(),
                identifier,
                url: String::new(),
                state_type: StateType::Unstarted,
                state_name: "Todo".to_string(),
                priority: 0,
                due_date: None,
                labels: Vec::new(),
                parent_id: None,
                sub_issue_sort_order: None,
                sort_order: 0.0,
                assignee_id: None,
                creator_id: None,
                mine: None,
                archived: false,
                closed_at: None,
                created_at: DateTime::UNIX_EPOCH,
            }
        }

        /// Title (defaults to the identifier).
        pub fn title(mut self, title: impl Into<String>) -> Self {
            self.title = title.into();
            self
        }

        /// Linear URL (defaults to empty).
        pub fn url(mut self, url: impl Into<String>) -> Self {
            self.url = url.into();
            self
        }

        /// State type; the state name is left untouched unless
        /// [`NodeBuilder::state_name`] is called.
        pub fn state(mut self, state_type: StateType) -> Self {
            self.state_type = state_type;
            self
        }

        /// State name.
        pub fn state_name(mut self, name: impl Into<String>) -> Self {
            self.state_name = name.into();
            self
        }

        /// Convenience: a started issue named `In Progress`.
        pub fn started(self) -> Self {
            self.state(StateType::Started).state_name("In Progress")
        }

        /// Convenience: `state_type = Completed`, `state_name = Done`.
        pub fn completed(self) -> Self {
            self.state(StateType::Completed).state_name("Done")
        }

        /// Convenience: `state_type = Canceled`.
        pub fn canceled(self) -> Self {
            self.state(StateType::Canceled).state_name("Canceled")
        }

        /// Convenience: a started issue in the default review state.
        pub fn in_review(self) -> Self {
            self.state(StateType::Started).state_name("In Review")
        }

        /// Linear priority (`0` … `4`).
        pub fn priority(mut self, priority: u8) -> Self {
            self.priority = priority;
            self
        }

        /// Due date.
        pub fn due(mut self, date: NaiveDate) -> Self {
            self.due_date = Some(date);
            self
        }

        /// Convenience for [`NodeBuilder::due`] with a `YYYY-MM-DD` triple.
        pub fn due_on(self, year: i32, month: u32, day: u32) -> Self {
            self.due(NaiveDate::from_ymd_opt(year, month, day).expect("valid due date"))
        }

        /// Adds one label.
        pub fn label(mut self, label: impl Into<String>) -> Self {
            self.labels.push(label.into());
            self
        }

        /// Replaces the label list.
        pub fn labels<I, S>(mut self, labels: I) -> Self
        where
            I: IntoIterator<Item = S>,
            S: Into<String>,
        {
            self.labels = labels.into_iter().map(Into::into).collect();
            self
        }

        /// Parent issue id.
        pub fn parent(mut self, parent_id: impl Into<String>) -> Self {
            self.parent_id = Some(parent_id.into());
            self
        }

        /// `sub_issue_sort_order`.
        pub fn sub_issue_sort_order(mut self, order: f64) -> Self {
            self.sub_issue_sort_order = Some(order);
            self
        }

        /// `sort_order`.
        pub fn sort_order(mut self, order: f64) -> Self {
            self.sort_order = order;
            self
        }

        /// Assignee id.
        pub fn assignee(mut self, assignee_id: impl Into<String>) -> Self {
            self.assignee_id = Some(assignee_id.into());
            self
        }

        /// Creator id.
        pub fn creator(mut self, creator_id: impl Into<String>) -> Self {
            self.creator_id = Some(creator_id.into());
            self
        }

        /// Forces `is_mine = true`.
        pub fn mine(mut self) -> Self {
            self.mine = Some(true);
            self
        }

        /// Forces `is_mine = false`.
        pub fn not_mine(mut self) -> Self {
            self.mine = Some(false);
            self
        }

        /// Marks the issue as archived.
        pub fn archived(mut self) -> Self {
            self.archived = true;
            self
        }

        /// The instant the issue was closed (`completed_at` / `canceled_at`).
        pub fn closed_at(mut self, closed_at: DateTime<Utc>) -> Self {
            self.closed_at = Some(closed_at);
            self
        }

        /// Closes the issue `days` before `now`: the timestamp
        /// [`IssueNode::hidden_from_buckets`] reads.
        pub fn closed_days_ago(self, now: DateTime<Utc>, days: i64) -> Self {
            self.closed_at(now - TimeDelta::days(days))
        }

        /// Creation timestamp.
        pub fn created_at(mut self, created_at: DateTime<Utc>) -> Self {
            self.created_at = created_at;
            self
        }
    }
}

#[cfg(any(test, feature = "testing"))]
pub use testing::{GraphBuilder, NodeBuilder};

#[cfg(test)]
mod tests {
    use super::*;

    /// The instant the closed-at cases are measured against.
    fn now() -> DateTime<Utc> {
        NaiveDate::from_ymd_opt(2026, 11, 5)
            .expect("a valid date")
            .and_hms_opt(10, 0, 0)
            .expect("a valid time")
            .and_utc()
    }

    /// Table-driven: state × how long ago it closed × whether `closed_at` is
    /// set (`docs/spec/08-ui.md` §Work buckets).
    #[test]
    fn a_closed_ticket_leaves_the_buckets_after_a_week() {
        let cases: &[(StateType, Option<i64>, bool, &str)] = &[
            (
                StateType::Completed,
                Some(6),
                false,
                "six days: still shown",
            ),
            (
                StateType::Completed,
                Some(7),
                false,
                "exactly a week: still shown",
            ),
            (StateType::Completed, Some(8), true, "over a week: hidden"),
            (
                StateType::Canceled,
                Some(8),
                true,
                "canceled counts like done",
            ),
            (
                StateType::Canceled,
                Some(6),
                false,
                "a recent cancel is shown",
            ),
            (
                StateType::Duplicate,
                Some(8),
                true,
                "a duplicate is a cancellation",
            ),
            (
                StateType::Started,
                Some(8),
                false,
                "an open ticket is never hidden",
            ),
            (
                StateType::Completed,
                None,
                false,
                "closed without a timestamp stays",
            ),
            (
                StateType::Canceled,
                None,
                false,
                "and so does a cancel without one",
            ),
        ];
        for (state, days, hidden, why) in cases {
            let mut builder = NodeBuilder::new("A", "KFF-1").state(*state);
            if let Some(days) = days {
                builder = builder.closed_days_ago(now(), *days);
            }
            let node = GraphBuilder::new().node("A", "KFF-1", |_| builder).build();
            let node = node.node("A").expect("the node is cached");
            assert_eq!(node.hidden_from_buckets(now()), *hidden, "{why}");
        }
    }

    #[test]
    fn state_type_closed() {
        assert!(StateType::Completed.is_closed());
        assert!(StateType::Canceled.is_closed());
        let duplicate: StateType =
            serde_json::from_str("\"duplicate\"").expect("Linear's duplicate state");
        assert!(duplicate.is_closed() && duplicate.is_canceled());
        assert!(!StateType::Started.is_closed());
        assert!(!StateType::Triage.is_closed());
    }

    #[test]
    fn priority_labels_are_the_linear_names() {
        assert_eq!(priority_label(1), Some("Urgent"));
        assert_eq!(priority_label(2), Some("High"));
        assert_eq!(priority_label(3), Some("Medium"));
        assert_eq!(priority_label(4), Some("Low"));
        assert_eq!(priority_label(0), None);
        assert_eq!(priority_label(7), None);
    }

    #[test]
    fn priority_ranks_encode_linear_semantics() {
        assert_eq!(priority_rank(1), 0);
        assert_eq!(priority_rank(2), 1);
        assert_eq!(priority_rank(3), 2);
        assert_eq!(priority_rank(4), 3);
        assert_eq!(priority_rank(0), 4);
        assert_eq!(priority_rank(9), 4);
    }

    #[test]
    fn archived_counts_as_closed() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine().archived())
            .build();
        assert!(graph.is_closed("A"));
    }

    #[test]
    fn review_state_is_case_insensitive_and_ignores_closed() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine().in_review())
            .node("B", "KFF-2", |n| n.mine().state_name("in review"))
            .node("C", "KFF-3", |n| {
                n.mine().state(StateType::Completed).state_name("In Review")
            })
            .build();
        assert!(graph.is_in_review("A"));
        assert!(graph.is_in_review("B"));
        // Completed wins over the review-ish name.
        assert!(!graph.is_in_review("C"));
        assert!(graph.is_done_ish("C"));
        assert!(graph.is_done_ish("A"));
    }

    #[test]
    fn children_are_sorted_and_canceled_ones_dropped() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine())
            .node("c", "KFF-4", |n| {
                n.parent("root").mine().sub_issue_sort_order(4.0)
            })
            .node("a", "KFF-2", |n| {
                n.parent("root").mine().sub_issue_sort_order(1.0)
            })
            .node("gone", "KFF-3", |n| {
                n.parent("root").mine().canceled().sub_issue_sort_order(0.0)
            })
            .build();
        assert_eq!(
            graph.children_of("root"),
            ["a".to_string(), "c".to_string()]
        );
        assert_eq!(graph.children_of("unknown"), Vec::<String>::new());
    }

    #[test]
    fn children_fall_back_to_sort_order_then_created_at_then_id() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine())
            .node("b", "KFF-2", |n| n.parent("root").mine().sort_order(2.0))
            .node("a", "KFF-3", |n| n.parent("root").mine().sort_order(2.0))
            .node("first", "KFF-4", |n| {
                n.parent("root").mine().sort_order(1.0).created_at(
                    NaiveDate::from_ymd_opt(2030, 1, 1)
                        .expect("date")
                        .and_hms_opt(0, 0, 0)
                        .expect("time")
                        .and_utc(),
                )
            })
            .build();
        assert_eq!(
            graph.children_of("root"),
            ["first".to_string(), "a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn blockers_unknown_ones_are_active() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine())
            .node("B", "KFF-2", |n| n.parent("A").mine().completed())
            .blocker("B", "A")
            .blocker("missing", "A")
            .build();
        assert!(graph.is_active_blocker("missing"));
        assert!(!graph.is_active_blocker("B"));
        assert!(graph.has_active_blocker("A"));
        assert!(!graph.has_active_blocker("B"));
        assert_eq!(graph.blockers_of("A").len(), 2);
    }
}
