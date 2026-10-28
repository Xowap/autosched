//! Work sequences, their heads and triage (`docs/spec/03-work-sequences.md`).
//!
//! A **work sequence** is a *root* issue (the topmost ancestor that is mine)
//! plus all its descendants, flattened depth-first. It is the unit that gets
//! placed into buckets, triaged and scheduled.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::issue::{GraphConfig, IssueGraph, IssueNode, priority_rank};

/// Estimate used for leaves without one (`docs/spec/03`, remaining work).
pub const DEFAULT_ESTIMATE_HOURS: f64 = 2.0;
/// A leaf never counts as less work than this, whatever its estimate.
pub const REMAINING_FLOOR_HOURS: f64 = 0.25;
/// Fraction of the estimate that always counts as remaining.
pub const REMAINING_ESTIMATE_FRACTION: f64 = 0.25;

/// A deadline of a sequence (`docs/spec/04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Deadline {
    /// Date of the deadline, as a naive date in the configured timezone.
    pub date: NaiveDate,
    /// Whether the issue(s) carrying this date have the hard-deadline label.
    pub hard: bool,
}

/// What one hard deadline of a sequence requires
/// (`docs/spec/04` §Hard deadlines are guarantees).
///
/// A deadline sits on a member of the sequence, and satisfying it means
/// finishing every unfinished member that must be done for it: for a member
/// with members below it (a parent), all those sub-issues; for anything else,
/// the members before it in sequence order plus itself. Their `p90` remaining
/// hours are what the scheduler compares against the focus hours the deadline
/// leaves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeadlineWork {
    /// Date of the hard deadline (one of the sequence's [`Deadline`]s).
    pub date: NaiveDate,
    /// Remaining hours of the members that must be done for it, at the mean
    /// estimates: how much of the sequence the super bucket serves first (the
    /// plan's slices are built on the mean).
    pub hours: f64,
    /// The same at the `p90` estimates: what the deadline is measured against
    /// (spec 04 §Hard deadlines are guarantees).
    pub hours_p90: f64,
    /// How many unfinished members that work covers (the "n sub-issues" of the
    /// explanation).
    pub members: usize,
}

/// A decomposed work sequence: pre-order members (non-canceled only) and the
/// leaves among them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkSequence {
    /// The root issue (topmost mine ancestor).
    pub root_id: String,
    /// All non-canceled members, depth first from the root (root first).
    pub members: Vec<String>,
    /// Members without non-canceled children, in the same order.
    pub leaves: Vec<String>,
}

/// The root of `issue_id`: walk up `parent_id` while the parent exists in the
/// graph and is mine; return the highest mine ancestor (or `issue_id` itself).
///
/// Returns `None` if the issue is not cached. Linear cannot produce a parent
/// cycle, but the cache could: the walk stops at the first ancestor it has
/// already seen instead of looping forever.
pub fn root_of(graph: &IssueGraph, issue_id: &str) -> Option<String> {
    let mut current = graph.node(issue_id)?.id.clone();
    let mut seen: HashSet<String> = HashSet::from([current.clone()]);
    while let Some(parent_id) = graph.node(&current).and_then(|node| node.parent_id.clone()) {
        match graph.node(&parent_id) {
            Some(parent) if parent.is_mine => {}
            _ => break,
        }
        if !seen.insert(parent_id.clone()) {
            break;
        }
        current = parent_id;
    }
    Some(current)
}

/// The sequence `issue_id` belongs to: `sequence_of(i) = root(i)`.
///
/// `None` if the issue is not cached or if its root is canceled.
pub fn sequence_of(graph: &IssueGraph, issue_id: &str) -> Option<WorkSequence> {
    let root_id = root_of(graph, issue_id)?;
    sequence_for_root(graph, &root_id)
}

/// The sequence rooted at `root_id`. `None` if the root is unknown or
/// canceled.
pub fn sequence_for_root(graph: &IssueGraph, root_id: &str) -> Option<WorkSequence> {
    let root = graph.node(root_id)?;
    if root.is_canceled() {
        return None;
    }
    let mut members = Vec::new();
    let mut stack = vec![root_id.to_string()];
    while let Some(id) = stack.pop() {
        let Some(node) = graph.node(&id) else {
            continue;
        };
        if node.is_canceled() {
            continue;
        }
        members.push(id.clone());
        for child in graph.children_of(&id).iter().rev() {
            stack.push(child.clone());
        }
    }
    let leaves = members
        .iter()
        .filter(|id| graph.children_of(id).is_empty())
        .cloned()
        .collect();
    Some(WorkSequence {
        root_id: root_id.to_string(),
        members,
        leaves,
    })
}

/// The next actionable leaf of `seq`, or `None` when the sequence is idle.
pub fn head(graph: &IssueGraph, seq: &WorkSequence) -> Option<String> {
    head_excluding(graph, seq, &HashSet::new())
}

/// `heads_in_order(seq, simulated_done)`: the head first, then every following
/// actionable leaf the sequence would move to after finishing the previous
/// ones. The scheduler uses this to advance a sequence without mutating it.
pub fn heads_in_order(
    graph: &IssueGraph,
    seq: &WorkSequence,
    simulated_done: &HashSet<String>,
) -> Vec<String> {
    let mut done = simulated_done.clone();
    let mut heads = Vec::new();
    while let Some(next) = head_excluding(graph, seq, &done) {
        done.insert(next.clone());
        heads.push(next);
    }
    heads
}

/// A sequence with no head is idle: greyed in the buckets view and excluded
/// from scheduling.
pub fn is_idle(graph: &IssueGraph, seq: &WorkSequence) -> bool {
    head(graph, seq).is_none()
}

/// The head rule of `docs/spec/03`, with a set of leaves treated as done.
fn head_excluding(
    graph: &IssueGraph,
    seq: &WorkSequence,
    simulated_done: &HashSet<String>,
) -> Option<String> {
    let config = graph.config();
    seq.leaves
        .iter()
        .find(|leaf_id| is_actionable(graph, seq, leaf_id, simulated_done, config))
        .cloned()
}

fn is_actionable(
    graph: &IssueGraph,
    seq: &WorkSequence,
    leaf_id: &str,
    simulated_done: &HashSet<String>,
    config: &GraphConfig,
) -> bool {
    if simulated_done.contains(leaf_id) {
        return false;
    }
    let Some(leaf) = graph.node(leaf_id) else {
        return false;
    };
    // 1. not done-ish.
    if graph.is_done_ish(leaf_id) {
        return false;
    }
    // 2. assigned to me, or unassigned but created by me. "Me" is the viewer of
    //    the connected accounts (spec 13).
    let mine = |user_id: Option<&str>| user_id.is_some_and(|id| config.is_me(id));
    let assigned_to_me = mine(leaf.assignee_id.as_deref());
    let unassigned_mine = leaf.assignee_id.is_none() && mine(leaf.creator_id.as_deref());
    if !(assigned_to_me || unassigned_mine) {
        return false;
    }
    // 3. no active blocker on the leaf or on any ancestor up to the root.
    no_active_blocker_up_to_root(graph, seq, leaf_id)
}

fn no_active_blocker_up_to_root(graph: &IssueGraph, seq: &WorkSequence, leaf_id: &str) -> bool {
    let mut current = Some(leaf_id.to_string());
    while let Some(id) = current {
        if graph.has_active_blocker(&id) {
            return false;
        }
        if id == seq.root_id {
            break;
        }
        current = graph.node(&id).and_then(|node| node.parent_id.clone());
    }
    true
}

/// The work each hard deadline of a sequence requires
/// (`docs/spec/04` §Hard deadlines are guarantees).
///
/// A hard deadline sits on a member of the sequence, and satisfying it means
/// finishing every unfinished member that must be done for it: for a member
/// with members below it (a parent), all those sub-issues; for anything else,
/// the members before it in sequence order plus itself. Several members sharing
/// the same hard date require the union of their work.
///
/// `estimates` is the mean estimate of spec 06 and `estimates_p90` its `p90`:
/// the work a promise is *measured* against is the worst case, and the work the
/// super bucket *serves* is the plan's own (mean) hours.
pub fn hard_deadline_work(
    graph: &IssueGraph,
    seq: &WorkSequence,
    estimates: &HashMap<String, f64>,
    estimates_p90: &HashMap<String, f64>,
    worked: &HashMap<String, f64>,
) -> Vec<DeadlineWork> {
    let positions: HashMap<&str, usize> = seq
        .members
        .iter()
        .enumerate()
        .map(|(position, member)| (member.as_str(), position))
        .collect();

    sequence_deadlines(graph, seq)
        .into_iter()
        .filter(|deadline| deadline.hard)
        .filter_map(|deadline| {
            // The last member of the sequence the deadline requires: the end of
            // the subtree of every unfinished member carrying it.
            let end = seq
                .members
                .iter()
                .filter(|member_id| {
                    let member = graph.node(member_id);
                    member.is_some_and(|member| member.due_date == Some(deadline.date))
                        && !graph.is_done_ish(member_id)
                })
                .filter_map(|member_id| positions.get(member_id.as_str()).copied())
                .map(|position| subtree_end(graph, seq, position))
                .max()?;

            let required: Vec<&IssueNode> = seq
                .leaves
                .iter()
                .filter_map(|leaf_id| positions.get(leaf_id.as_str()).map(|p| (*p, leaf_id)))
                .take_while(|(position, _)| *position <= end)
                .filter_map(|(_, leaf_id)| graph.node(leaf_id))
                .filter(|leaf| leaf.is_mine && !graph.is_done_ish(&leaf.id))
                .collect();
            let mean: f64 = required
                .iter()
                .map(|leaf| leaf_remaining_hours(leaf, estimates, worked))
                .sum();
            let hours_p90: f64 = required
                .iter()
                .map(|leaf| leaf_remaining_hours(leaf, estimates_p90, worked))
                .sum();
            Some(DeadlineWork {
                date: deadline.date,
                hours: mean,
                hours_p90,
                members: required.len(),
            })
        })
        .collect()
}

/// The position in `seq.members` of the last member of the subtree of the
/// member at `position` (pre-order: the subtree is a contiguous run).
fn subtree_end(graph: &IssueGraph, seq: &WorkSequence, position: usize) -> usize {
    let Some(member_id) = seq.members.get(position) else {
        return position;
    };
    let mut end = position;
    for (after, id) in seq.members.iter().enumerate().skip(position + 1) {
        if !descends_from(graph, &seq.root_id, id, member_id) {
            break;
        }
        end = after;
    }
    end
}

/// Whether `id` is `ancestor` or a descendant of it inside the sequence rooted
/// at `root_id`.
fn descends_from(graph: &IssueGraph, root_id: &str, id: &str, ancestor: &str) -> bool {
    let mut current = Some(id.to_owned());
    while let Some(node_id) = current {
        if node_id == ancestor {
            return true;
        }
        if node_id == root_id {
            return false;
        }
        current = graph.node(&node_id).and_then(|node| node.parent_id.clone());
    }
    false
}

/// Remaining work of a sequence, in hours (`docs/spec/03`).
///
/// Sums, over the leaves that are mine and not done-ish,
/// [`leaf_remaining_hours`].
///
/// `estimates` and `worked` may be keyed either by issue id or by identifier
/// (`KFF-129`), which is what the DB and the work-log produce respectively;
/// the issue id wins when both are present.
pub fn remaining_hours(
    graph: &IssueGraph,
    seq: &WorkSequence,
    estimates: &HashMap<String, f64>,
    worked: &HashMap<String, f64>,
) -> f64 {
    seq.leaves
        .iter()
        .filter_map(|leaf_id| graph.node(leaf_id))
        .filter(|leaf| leaf.is_mine && !graph.is_done_ish(&leaf.id))
        .map(|leaf| leaf_remaining_hours(leaf, estimates, worked))
        .sum()
}

/// Remaining work of one leaf, in hours (`docs/spec/03`): the term
/// [`remaining_hours`] sums, and the remaining hours of a head
/// (`docs/spec/04` `HeadInfo`).
///
/// `max(estimate − worked, 0.25 × estimate, 0.25)`, using
/// [`DEFAULT_ESTIMATE_HOURS`] when the leaf has no estimate. `estimates` and
/// `worked` may be keyed by issue id or by identifier; the issue id wins. The
/// mine / done-ish filter of [`remaining_hours`] is the caller's business.
pub fn leaf_remaining_hours(
    leaf: &IssueNode,
    estimates: &HashMap<String, f64>,
    worked: &HashMap<String, f64>,
) -> f64 {
    let estimate = lookup(estimates, leaf).unwrap_or(DEFAULT_ESTIMATE_HOURS);
    let worked = lookup(worked, leaf).unwrap_or(0.0);
    (estimate - worked)
        .max(REMAINING_ESTIMATE_FRACTION * estimate)
        .max(REMAINING_FLOOR_HOURS)
}

/// The Linear priority of a sequence (`docs/spec/04` `SeqInfo::priority`): the
/// smallest non-zero priority among its members (`1` = urgent), or `0` when no
/// member has one.
pub fn sequence_priority(graph: &IssueGraph, seq: &WorkSequence) -> u8 {
    seq.members
        .iter()
        .filter_map(|member_id| graph.node(member_id))
        .map(|member| member.priority)
        .filter(|priority| *priority != 0)
        .min()
        .unwrap_or(0)
}

/// Looks a leaf up by id, then by identifier.
fn lookup(map: &HashMap<String, f64>, node: &IssueNode) -> Option<f64> {
    map.get(&node.id)
        .or_else(|| map.get(&node.identifier))
        .copied()
}

/// The deadlines of a sequence (`docs/spec/03`).
///
/// The first entry is the earliest due date among the non-done-ish members
/// (root included); it is `hard` when any member sharing that date carries the
/// hard-deadline label. When the earliest hard deadline falls on a different
/// date, it is appended too, because a later hard deadline can still be the
/// more urgent one. Later *soft* deadlines are omitted: urgency decreases as
/// more focus hours are available, so the earliest soft deadline always
/// dominates them.
pub fn sequence_deadlines(graph: &IssueGraph, seq: &WorkSequence) -> Vec<Deadline> {
    let mut earliest: Option<NaiveDate> = None;
    let mut earliest_is_hard = false;
    let mut earliest_hard: Option<NaiveDate> = None;

    for member_id in &seq.members {
        let Some(member) = graph.node(member_id) else {
            continue;
        };
        if graph.is_done_ish(member_id) {
            continue;
        }
        let Some(date) = member.due_date else {
            continue;
        };
        let hard = member
            .labels
            .iter()
            .any(|label| graph.config().is_hard_deadline_label(label));
        match earliest {
            Some(current) if date > current => {}
            Some(current) if date == current => earliest_is_hard |= hard,
            _ => {
                earliest = Some(date);
                earliest_is_hard = hard;
            }
        }
        if hard && earliest_hard.is_none_or(|current| date < current) {
            earliest_hard = Some(date);
        }
    }

    let Some(earliest) = earliest else {
        return Vec::new();
    };
    let mut deadlines = vec![Deadline {
        date: earliest,
        hard: earliest_is_hard,
    }];
    if let Some(hard_date) = earliest_hard
        && hard_date != earliest
    {
        deadlines.push(Deadline {
            date: hard_date,
            hard: true,
        });
    }
    deadlines
}

/// The triage set (`docs/spec/03`): sequences whose root is mine, not closed,
/// not placed and not discarded, sorted by `(priority rank, due date asc nulls
/// last, created_at desc)`.
///
/// `placements` holds the root ids placed in a bucket; `discards` the
/// discarded ones.
///
/// Edge case (re-parenting in Linear): a placed root that later gains a mine
/// ancestor surfaces as the new root, whose sequence still contains the placed
/// sub-sequence — callers can render the "contains placed sub-sequence" hint
/// by intersecting [`WorkSequence::members`] with `placements`.
pub fn triage(
    graph: &IssueGraph,
    placements: &HashSet<String>,
    discards: &HashSet<String>,
) -> Vec<WorkSequence> {
    let mut roots: Vec<&IssueNode> = graph
        .nodes()
        .filter(|node| {
            node.is_mine
                && !node.is_closed()
                && graph.is_sequence_root(&node.id)
                && !placements.contains(&node.id)
                && !discards.contains(&node.id)
        })
        .collect();
    roots.sort_by(|a, b| compare_triage(a, b));
    roots
        .into_iter()
        .filter_map(|root| sequence_for_root(graph, &root.id))
        .collect()
}

fn compare_triage(a: &IssueNode, b: &IssueNode) -> Ordering {
    priority_rank(a.priority)
        .cmp(&priority_rank(b.priority))
        .then_with(|| compare_due_dates(a.due_date, b.due_date))
        // Most recently created first.
        .then_with(|| b.created_at.cmp(&a.created_at))
        // Stable, deterministic tie-break; node iteration order is not.
        .then_with(|| a.id.cmp(&b.id))
}

/// Ascending, `None` last.
fn compare_due_dates(a: Option<NaiveDate>, b: Option<NaiveDate>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::issue::{GraphBuilder, NodeBuilder, StateType};
    use chrono::{DateTime, NaiveDate, Utc};

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
    }

    fn ts(year: i32, month: u32, day: u32) -> DateTime<Utc> {
        date(year, month, day)
            .and_hms_opt(9, 0, 0)
            .expect("valid time")
            .and_utc()
    }

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| (*id).to_string()).collect()
    }

    #[test]
    fn single_ticket_sequence_is_its_own_leaf() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine().assignee("me"))
            .build();
        let seq = sequence_of(&graph, "A").expect("sequence");
        assert_eq!(seq.root_id, "A");
        assert_eq!(seq.members, ["A"]);
        assert_eq!(seq.leaves, ["A"]);
        assert_eq!(head(&graph, &seq), Some("A".to_string()));
    }

    #[test]
    fn nested_tree_flattens_depth_first() {
        // root ─┬─ a ── a1
        //       └─ b
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine())
            .node("a", "KFF-2", |n| {
                n.parent("root").mine().sub_issue_sort_order(1.0)
            })
            .node("b", "KFF-3", |n| {
                n.parent("root").mine().sub_issue_sort_order(2.0)
            })
            .node("a1", "KFF-4", |n| n.parent("a").mine())
            .build();
        let seq = sequence_of(&graph, "a1").expect("sequence");
        assert_eq!(seq.root_id, "root");
        assert_eq!(seq.members, ["root", "a", "a1", "b"]);
        assert_eq!(seq.leaves, ["a1", "b"]);
    }

    #[test]
    fn head_skips_in_review_and_done() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine())
            .node("done", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .assignee("me")
                    .completed()
                    .sub_issue_sort_order(1.0)
            })
            .node("review", "KFF-3", |n| {
                n.parent("root")
                    .mine()
                    .assignee("me")
                    .in_review()
                    .sub_issue_sort_order(2.0)
            })
            .node("next", "KFF-4", |n| {
                n.parent("root")
                    .mine()
                    .assignee("me")
                    .started()
                    .sub_issue_sort_order(3.0)
            })
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(seq.leaves, ["done", "review", "next"]);
        assert_eq!(head(&graph, &seq), Some("next".to_string()));
    }

    #[test]
    fn head_skips_leaf_assigned_to_someone_else() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("other", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .assignee("someone")
                    .sub_issue_sort_order(1.0)
            })
            .node("mine", "KFF-3", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .assignee("me")
                    .sub_issue_sort_order(2.0)
            })
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(head(&graph, &seq), Some("mine".to_string()));
    }

    #[test]
    fn head_accepts_unassigned_leaf_created_by_me() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine().creator("me"))
            .build();
        let seq = sequence_of(&graph, "A").expect("sequence");
        assert_eq!(head(&graph, &seq), Some("A".to_string()));
    }

    #[test]
    fn head_rejects_unassigned_leaf_created_by_someone_else() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine().creator("other"))
            .build();
        let seq = sequence_of(&graph, "A").expect("sequence");
        assert_eq!(head(&graph, &seq), None);
        assert!(is_idle(&graph, &seq));
    }

    #[test]
    fn blocker_on_leaf_makes_it_unactionable() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("leaf", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .node("blocker", "KFF-3", |n| n.mine().started())
            .blocker("blocker", "leaf")
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(head(&graph, &seq), None);
    }

    #[test]
    fn blocker_on_ancestor_blocks_the_whole_sequence() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("mid", "KFF-2", |n| n.parent("root").mine())
            .node("leaf", "KFF-3", |n| n.parent("mid").mine().creator("me"))
            .node("blocker", "KFF-4", |n| n.mine().started())
            .blocker("blocker", "mid")
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(head(&graph, &seq), None);
    }

    #[test]
    fn completed_blocker_is_not_active() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("leaf", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .node("blocker", "KFF-3", |n| n.mine().completed())
            .blocker("blocker", "leaf")
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(head(&graph, &seq), Some("leaf".to_string()));
    }

    #[test]
    fn unknown_blocker_is_active() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("leaf", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .blocker("not-cached", "leaf")
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(head(&graph, &seq), None);
    }

    #[test]
    fn root_stops_at_non_mine_parent() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("company", "KFF-0", |n| n.not_mine())
            .node("root", "KFF-1", |n| n.parent("company").mine())
            .node("leaf", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .build();
        assert_eq!(root_of(&graph, "leaf"), Some("root".to_string()));
        let seq = sequence_of(&graph, "leaf").expect("sequence");
        assert_eq!(seq.root_id, "root");
        assert_eq!(seq.members, ["root", "leaf"]);
        assert!(graph.is_sequence_root("root"));
        assert!(!graph.is_sequence_root("leaf"));
        // A non-mine top-level issue is structurally a root, but it is not
        // mine, so `triage` ignores it.
        assert!(graph.is_sequence_root("company"));
        assert_eq!(root_of(&graph, "company"), Some("company".to_string()));
        assert!(
            triage(&graph, &HashSet::new(), &HashSet::new())
                .iter()
                .all(|seq| seq.root_id == "root")
        );
    }

    #[test]
    fn canceled_children_are_ignored_entirely() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("live", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .node("gone", "KFF-3", |n| {
                n.parent("root").mine().canceled().sub_issue_sort_order(0.0)
            })
            .node("orphan", "KFF-4", |n| n.parent("gone").mine().creator("me"))
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(seq.members, ["root", "live"]);
        assert_eq!(seq.leaves, ["live"]);
        // A canceled subtree root has no sequence at all.
        assert!(sequence_for_root(&graph, "gone").is_none());
    }

    #[test]
    fn heads_in_order_advances_through_simulated_done() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("a", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(1.0)
            })
            .node("b", "KFF-3", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(2.0)
            })
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(
            heads_in_order(&graph, &seq, &HashSet::new()),
            ["a".to_string(), "b".to_string()]
        );
        assert_eq!(
            heads_in_order(&graph, &seq, &set(&["a", "root"])),
            ["b".to_string()]
        );
        assert!(heads_in_order(&graph, &seq, &set(&["a", "b"])).is_empty());
    }

    #[test]
    fn heads_in_order_ignores_done_and_blocked_leaves() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("a", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .completed()
                    .sub_issue_sort_order(1.0)
            })
            .node("b", "KFF-3", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(2.0)
            })
            .node("blocker", "KFF-4", |n| n.mine().started())
            .blocker("blocker", "b")
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert!(heads_in_order(&graph, &seq, &HashSet::new()).is_empty());
    }

    #[test]
    fn remaining_hours_uses_estimates_worked_and_floor() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("a", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .node("b", "KFF-3", |n| n.parent("root").mine().creator("me"))
            .node("c", "KFF-4", |n| n.parent("root").mine().creator("me"))
            .node("done", "KFF-5", |n| {
                n.parent("root").mine().creator("me").completed()
            })
            .node("theirs", "KFF-6", |n| n.parent("root").not_mine())
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        let mut estimates = HashMap::new();
        // Keyed by id.
        estimates.insert("a".to_string(), 8.0);
        // Keyed by identifier; over-estimated but never below 25 % of 20 = 5.
        estimates.insert("KFF-3".to_string(), 20.0);
        // `c` has no estimate ⇒ default 2.0.
        // The root is not a leaf, so its estimate never counts.
        estimates.insert("root".to_string(), 100.0);
        let mut worked = HashMap::new();
        worked.insert("a".to_string(), 2.0);
        worked.insert("KFF-3".to_string(), 19.5);
        // 6 (a) + 5 (b floor at 25 %) + 2 (c default) = 13.
        assert_eq!(remaining_hours(&graph, &seq, &estimates, &worked), 13.0);
    }

    #[test]
    fn remaining_hours_counts_every_leaf_without_estimates() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("a", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .node("b", "KFF-3", |n| n.parent("root").mine().creator("me"))
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(
            remaining_hours(
                &graph,
                &seq,
                &HashMap::new(),
                &HashMap::from([("KFF-2".to_string(), 5.0)])
            ),
            // a: max(2 - 5, 0.5, 0.25) = 0.5; b: 2.0.
            2.5
        );
    }

    #[test]
    fn leaf_remaining_hours_is_the_term_of_the_sum() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("a", "KFF-1", |n| n.mine().creator("me"))
            .node("b", "KFF-2", |n| n.mine().creator("me"))
            .build();
        let estimates = HashMap::from([("a".to_string(), 8.0)]);
        let worked = HashMap::from([("KFF-1".to_string(), 3.0)]);

        assert_eq!(
            leaf_remaining_hours(graph.node("a").expect("cached"), &estimates, &worked),
            5.0
        );
        // No estimate ⇒ the default 2.0 applies.
        assert_eq!(
            leaf_remaining_hours(graph.node("b").expect("cached"), &estimates, &worked),
            DEFAULT_ESTIMATE_HOURS
        );
        // The floor of 0.25 h beats a negative remainder.
        assert_eq!(
            leaf_remaining_hours(
                graph.node("a").expect("cached"),
                &estimates,
                &HashMap::from([("a".to_string(), 100.0)])
            ),
            2.0
        );
    }

    #[test]
    fn sequence_priority_is_the_smallest_non_zero_priority() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().priority(0))
            .node("a", "KFF-2", |n| n.parent("root").mine().priority(3))
            .node("b", "KFF-3", |n| n.parent("root").mine().priority(1))
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(sequence_priority(&graph, &seq), 1);

        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().priority(0))
            .node("a", "KFF-2", |n| n.parent("root").mine().priority(4))
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(sequence_priority(&graph, &seq), 4);

        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine().priority(0))
            .build();
        let seq = sequence_of(&graph, "A").expect("sequence");
        assert_eq!(sequence_priority(&graph, &seq), 0);
    }

    #[test]
    fn sequence_deadlines_picks_earliest_and_hard_dates() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().due_on(2026, 11, 20))
            .node("a", "KFF-2", |n| {
                n.parent("root").mine().due_on(2026, 10, 30)
            })
            .node("b", "KFF-3", |n| {
                n.parent("root")
                    .mine()
                    .due_on(2026, 11, 5)
                    .label("Hard Deadline")
            })
            .node("c", "KFF-4", |n| {
                n.parent("root").mine().completed().due_on(2026, 10, 1)
            })
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(
            sequence_deadlines(&graph, &seq),
            vec![
                Deadline {
                    date: date(2026, 10, 30),
                    hard: false
                },
                Deadline {
                    date: date(2026, 11, 5),
                    hard: true
                },
            ]
        );
    }

    #[test]
    fn sequence_deadlines_marks_the_earliest_date_hard() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().due_on(2026, 10, 30))
            .node("a", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .due_on(2026, 10, 30)
                    .label("hard deadline")
            })
            .build();
        let seq = sequence_of(&graph, "root").expect("sequence");
        assert_eq!(
            sequence_deadlines(&graph, &seq),
            vec![Deadline {
                date: date(2026, 10, 30),
                hard: true
            }]
        );
    }

    #[test]
    fn sequence_without_deadlines_has_none() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine())
            .build();
        let seq = sequence_of(&graph, "A").expect("sequence");
        assert!(sequence_deadlines(&graph, &seq).is_empty());
    }

    #[test]
    fn triage_excludes_placed_discarded_and_closed() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("placed", "KFF-1", |n| n.mine().creator("me"))
            .node("discarded", "KFF-2", |n| n.mine().creator("me"))
            .node("closed", "KFF-3", |n| n.mine().creator("me").completed())
            .node("canceled", "KFF-4", |n| n.mine().creator("me").canceled())
            .node("archived", "KFF-5", |n| n.mine().creator("me").archived())
            .node("theirs", "KFF-6", |n| n.not_mine().creator("someone"))
            .node("ready", "KFF-7", |n| n.mine().creator("me"))
            // A child of a placed root is not a root itself.
            .node("child", "KFF-8", |n| {
                n.parent("placed").mine().creator("me")
            })
            .build();
        let triage = triage(&graph, &set(&["placed"]), &set(&["discarded"]));
        let roots: Vec<&str> = triage.iter().map(|seq| seq.root_id.as_str()).collect();
        assert_eq!(roots, ["ready"]);
    }

    #[test]
    fn triage_ordering_is_priority_then_due_then_recency() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("low_urgent", "KFF-1", |n| {
                n.mine()
                    .creator("me")
                    .priority(4)
                    .due_on(2026, 10, 1)
                    .created_at(ts(2026, 10, 1))
            })
            .node("urgent_no_due", "KFF-2", |n| {
                n.mine()
                    .creator("me")
                    .priority(1)
                    .created_at(ts(2026, 10, 2))
            })
            .node("urgent_due", "KFF-3", |n| {
                n.mine()
                    .creator("me")
                    .priority(1)
                    .due_on(2026, 12, 1)
                    .created_at(ts(2026, 10, 3))
            })
            .node("none_due", "KFF-4", |n| {
                n.mine()
                    .creator("me")
                    .priority(0)
                    .due_on(2026, 1, 1)
                    .created_at(ts(2026, 10, 4))
            })
            .build();
        let triage = triage(&graph, &HashSet::new(), &HashSet::new());
        let roots: Vec<&str> = triage.iter().map(|seq| seq.root_id.as_str()).collect();
        assert_eq!(
            roots,
            ["urgent_due", "urgent_no_due", "low_urgent", "none_due"]
        );
    }

    #[test]
    fn triage_breaks_ties_by_creation_recency_then_id() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("older", "KFF-1", |n| {
                n.mine()
                    .creator("me")
                    .priority(3)
                    .created_at(ts(2026, 1, 1))
            })
            .node("newer", "KFF-2", |n| {
                n.mine()
                    .creator("me")
                    .priority(3)
                    .created_at(ts(2026, 6, 1))
            })
            .build();
        let triage = triage(&graph, &HashSet::new(), &HashSet::new());
        let roots: Vec<&str> = triage.iter().map(|seq| seq.root_id.as_str()).collect();
        assert_eq!(roots, ["newer", "older"]);
    }

    #[test]
    fn triage_of_a_reparented_sequence_uses_the_new_root() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("new_root", "KFF-1", |n| n.mine().creator("me"))
            .node("old_root", "KFF-2", |n| {
                n.parent("new_root").mine().creator("me")
            })
            .build();
        // `old_root` is placed; the new mine ancestor appears in triage.
        let triage = triage(&graph, &set(&["old_root"]), &HashSet::new());
        let roots: Vec<&str> = triage.iter().map(|seq| seq.root_id.as_str()).collect();
        assert_eq!(roots, ["new_root"]);
    }

    #[test]
    fn state_type_started_is_not_closed() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine().state(StateType::Started))
            .build();
        assert!(!graph.is_closed("A"));
    }

    /// The graph of the `hard_deadline_work` cases:
    /// `root ─┬─ parent ─┬─ a (3h)`, `│        └─ b (5h, 1h worked)`,
    /// `       └─ later (4h)`, `       └─ theirs (100h, not mine)`.
    fn deadline_graph(deadline_on: &str, hard: bool) -> (IssueGraph, WorkSequence) {
        let deadline = |n: NodeBuilder| match hard {
            true => n.due_on(2026, 10, 30).label("Hard Deadline"),
            false => n.due_on(2026, 10, 30),
        };
        let builder = GraphBuilder::new().me("me");
        let builder = builder.node("root", "KFF-1", |n| n.mine().creator("me"));
        let builder = builder.node("parent", "KFF-2", |n| match deadline_on == "parent" {
            true => deadline(n.parent("root").mine().sub_issue_sort_order(1.0)),
            false => n.parent("root").mine().sub_issue_sort_order(1.0),
        });
        let builder = builder.node("a", "KFF-3", |n| match deadline_on == "a" {
            true => deadline(n.parent("parent").mine().sub_issue_sort_order(1.0)),
            false => n.parent("parent").mine().sub_issue_sort_order(1.0),
        });
        let builder = builder.node("b", "KFF-4", |n| match deadline_on == "b" {
            true => deadline(n.parent("parent").mine().sub_issue_sort_order(2.0)),
            false => n.parent("parent").mine().sub_issue_sort_order(2.0),
        });
        let builder = builder.node("later", "KFF-5", |n| match deadline_on == "later" {
            true => deadline(n.parent("root").mine().sub_issue_sort_order(2.0)),
            false => n.parent("root").mine().sub_issue_sort_order(2.0),
        });
        let graph = builder
            .node("theirs", "KFF-6", |n| {
                n.parent("root").not_mine().sub_issue_sort_order(3.0)
            })
            .build();
        let seq = sequence_for_root(&graph, "root").expect("sequence");
        assert_eq!(
            seq.leaves,
            ["a", "b", "later", "theirs"],
            "the cases below follow the sequence order"
        );
        (graph, seq)
    }

    /// The work a hard deadline requires (spec 04 §Hard deadlines are
    /// guarantees): a parent requires its whole subtree, anything else the
    /// members before it in sequence order plus itself.
    #[test]
    fn hard_deadline_work_is_table_driven_over_who_carries_the_deadline() {
        let estimates = HashMap::from([
            ("a".to_string(), 3.0),
            ("b".to_string(), 5.0),
            ("later".to_string(), 4.0),
            // A leaf that is not mine never counts.
            ("theirs".to_string(), 100.0),
        ]);
        let worked = HashMap::from([("b".to_string(), 1.0)]);

        // (who carries the 2026-10-30 hard deadline, p90 hours required,
        //  unfinished members they cover)
        let cases = [
            // A parent: every unfinished sub-issue below it.
            ("parent", 7.0, 2),
            // The first leaf: itself.
            ("a", 3.0, 1),
            // A leaf behind another one: the members before it plus itself.
            ("b", 7.0, 2),
            ("later", 11.0, 3),
        ];
        for (carrier, hours, members) in cases {
            let (graph, seq) = deadline_graph(carrier, true);
            assert_eq!(
                hard_deadline_work(&graph, &seq, &estimates, &estimates, &worked),
                vec![DeadlineWork {
                    date: date(2026, 10, 30),
                    hours,
                    hours_p90: hours,
                    members,
                }],
                "the hard deadline on {carrier} requires {hours}h of {members} members"
            );
        }
    }

    #[test]
    fn hard_deadline_work_ignores_done_leaves_and_soft_deadlines() {
        let estimates = HashMap::from([("a".to_string(), 3.0), ("b".to_string(), 5.0)]);
        let worked = HashMap::new();

        // A done sub-issue is not work anymore.
        let done = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("parent", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("a", "KFF-3", |n| {
                n.parent("parent")
                    .mine()
                    .completed()
                    .sub_issue_sort_order(1.0)
            })
            .node("b", "KFF-4", |n| {
                n.parent("parent").mine().sub_issue_sort_order(2.0)
            })
            .build();
        let seq = sequence_for_root(&done, "root").expect("sequence");
        assert_eq!(
            hard_deadline_work(&done, &seq, &estimates, &estimates, &worked),
            vec![DeadlineWork {
                date: date(2026, 10, 30),
                hours: 5.0,
                hours_p90: 5.0,
                members: 1,
            }]
        );

        // A soft deadline has no required work: it is not a promise.
        let (soft_graph, soft_seq) = deadline_graph("parent", false);
        assert_eq!(
            sequence_deadlines(&soft_graph, &soft_seq),
            vec![Deadline {
                date: date(2026, 10, 30),
                hard: false
            }]
        );
        assert!(
            hard_deadline_work(&soft_graph, &soft_seq, &estimates, &estimates, &worked).is_empty()
        );
    }

    #[test]
    fn hard_deadline_work_takes_the_widest_carrier_of_a_date() {
        // Two members share the hard date: the union of their work is the
        // widest of the two (the members are prefixes of the leaf order).
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("a", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
                    .sub_issue_sort_order(1.0)
            })
            .node("b", "KFF-3", |n| {
                n.parent("root")
                    .mine()
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
                    .sub_issue_sort_order(2.0)
            })
            .build();
        let seq = sequence_for_root(&graph, "root").expect("sequence");
        let estimates = HashMap::from([("a".to_string(), 2.0), ("b".to_string(), 6.0)]);
        assert_eq!(
            hard_deadline_work(&graph, &seq, &estimates, &estimates, &HashMap::new()),
            vec![DeadlineWork {
                date: date(2026, 10, 30),
                hours: 8.0,
                hours_p90: 8.0,
                members: 2,
            }]
        );
    }
}
