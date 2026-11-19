//! Work sequences, their heads and triage (`docs/spec/03-work-sequences.md`).
//!
//! A **work sequence** is a *root* issue (the topmost ancestor that is mine)
//! plus all its descendants, flattened depth-first. It is the unit that gets
//! placed into buckets, triaged and scheduled.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::issue::{IssueGraph, IssueNode, priority_rank};
use crate::snooze::Snoozes;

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
///
/// A leaf covered by `snoozed` is not a head (`Snoozes::covers`): the sequence
/// advances to the next one while the snooze is in force.
pub fn head(graph: &IssueGraph, seq: &WorkSequence, snoozed: &Snoozes) -> Option<String> {
    head_excluding(graph, seq, &HashSet::new(), snoozed)
}

/// `heads_in_order(seq, simulated_done)`: the head first, then every following
/// actionable leaf the sequence would move to after finishing the previous
/// ones. The scheduler uses this to advance a sequence without mutating it.
///
/// Leaves covered by `snoozed` are skipped, like the ones already consumed.
pub fn heads_in_order(
    graph: &IssueGraph,
    seq: &WorkSequence,
    simulated_done: &HashSet<String>,
    snoozed: &Snoozes,
) -> Vec<String> {
    let mut done = simulated_done.clone();
    let mut heads = Vec::new();
    while let Some(next) = head_excluding(graph, seq, &done, snoozed) {
        done.insert(next.clone());
        heads.push(next);
    }
    heads
}

/// A sequence with no head is idle: greyed in the buckets view and excluded
/// from scheduling.
pub fn is_idle(graph: &IssueGraph, seq: &WorkSequence, snoozed: &Snoozes) -> bool {
    head(graph, seq, snoozed).is_none()
}

/// The head rule of `docs/spec/03`, with a set of leaves treated as done.
fn head_excluding(
    graph: &IssueGraph,
    seq: &WorkSequence,
    simulated_done: &HashSet<String>,
    snoozed: &Snoozes,
) -> Option<String> {
    seq.leaves
        .iter()
        .find(|leaf_id| is_actionable(graph, seq, leaf_id, simulated_done, snoozed))
        .cloned()
}

fn is_actionable(
    graph: &IssueGraph,
    seq: &WorkSequence,
    leaf_id: &str,
    simulated_done: &HashSet<String>,
    snoozed: &Snoozes,
) -> bool {
    if simulated_done.contains(leaf_id) || snoozed.covers(graph, leaf_id) {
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
    if !is_mine_actionable(graph, leaf) {
        return false;
    }
    // 3. no active blocker on the leaf or on any ancestor up to the root.
    no_active_blocker_up_to_root(graph, seq, leaf_id)
}

/// The "mine and actionable" rule of `docs/spec/03` §Head step 2: assigned to
/// me, or unassigned and created by me. The viewer is the viewer of the
/// connected accounts (`docs/spec/13`).
pub(crate) fn is_mine_actionable(graph: &IssueGraph, node: &IssueNode) -> bool {
    let config = graph.config();
    let mine = |user_id: Option<&str>| user_id.is_some_and(|id| config.is_me(id));
    mine(node.assignee_id.as_deref())
        || (node.assignee_id.is_none() && mine(node.creator_id.as_deref()))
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

/// One servable leaf of a hard-deadline promise (`docs/spec/03` §Hard
/// deadlines: scope and blockers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HardSetHead {
    /// Issue id of the leaf.
    pub issue_id: String,
    /// Human identifier, e.g. `KFF-129`.
    pub identifier: String,
    /// Title.
    pub title: String,
    /// The carrier identifier when this head is an *inherited* blocker: it is
    /// hard because it blocks that ticket, not because it carries the label.
    /// `None` for a leaf of the carrier's own subtree.
    pub blocks: Option<String>,
}

/// One hard-deadline promise: the carrier's subtree plus everything blocking a
/// promise member (`docs/spec/03` §Hard deadlines: scope and blockers).
///
/// The promise is the unit of the guarantee of `docs/spec/04` §Hard deadlines
/// are guarantees: its `heads` are served in order (blockers first), and the
/// app turns it into its own virtual sequence, so a carrier behind unfinished
/// siblings jumps ahead without dragging them along.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HardSet {
    /// Root of the sequence the carriers belong to (where the promise lives).
    pub root_id: String,
    /// The hard date.
    pub date: NaiveDate,
    /// Identifiers of the label-carrying members sharing that date.
    pub carriers: Vec<String>,
    /// Servable leaves in service order: blockers before what they block.
    pub heads: Vec<HardSetHead>,
    /// Remaining work of the promise's leaves at the mean estimates.
    pub hours: f64,
    /// The same at the `p90`.
    pub hours_p90: f64,
    /// How many leaves that work covers.
    pub members: usize,
    /// Active blockers that are not actionable by me: named, not served.
    pub foreign_blockers: Vec<String>,
    /// Every issue id the promise claims: the carrier and blocker subtrees.
    pub claims: HashSet<String>,
}

/// The hard-deadline promises of `graph` (`docs/spec/03` §Hard deadlines:
/// scope and blockers).
///
/// A snoozed ticket (03 §Snoozed tickets) is not a promise member: a snoozed
/// carrier is skipped, a snoozed leaf is not counted nor served, and a snoozed
/// blocker leaves what it gates unservable.
///
/// One [`HardSet`] per `(sequence root, hard date)`, for the carriers that live
/// in a placed sequence (`placed_roots`): like any sequence, a promise is only
/// scheduled when its carrier is placed. A promise claims the carrier's subtree
/// and every issue blocking a promise member — directly or transitively,
/// including blockers of an ancestor — with its own subtree; a blocker that
/// blocks promises on several dates inherits the earliest one. A blocker that
/// is not actionable by me is a `foreign_blocker` (named, not served). A
/// blocker that is closed is not active and is ignored. A `blocks` cycle is
/// broken deterministically instead of looping.
pub(crate) fn hard_deadline_sets(
    graph: &IssueGraph,
    placed_roots: &HashSet<String>,
    estimates: &HashMap<String, f64>,
    estimates_p90: &HashMap<String, f64>,
    worked: &HashMap<String, f64>,
    snoozed: &Snoozes,
) -> Vec<HardSet> {
    struct Group {
        root_id: String,
        date: NaiveDate,
        carriers: Vec<String>,
    }

    let mut carriers: Vec<&IssueNode> = graph
        .nodes()
        .filter(|node| is_hard_carrier(graph, node))
        .filter(|node| !snoozed.covers(graph, &node.id))
        .collect();
    carriers.sort_by(|a, b| a.due_date.cmp(&b.due_date).then_with(|| a.id.cmp(&b.id)));

    let mut groups: Vec<Group> = Vec::new();
    for carrier in carriers {
        let Some(root_id) = root_of(graph, &carrier.id) else {
            continue;
        };
        if !placed_roots.contains(&root_id) {
            continue;
        }
        let date = carrier.due_date.expect("a hard carrier has a due date");
        match groups
            .iter_mut()
            .find(|group| group.root_id == root_id && group.date == date)
        {
            Some(group) => group.carriers.push(carrier.id.clone()),
            None => groups.push(Group {
                root_id,
                date,
                carriers: vec![carrier.id.clone()],
            }),
        }
    }
    // Earliest date first, so a blocker shared by several promises is claimed
    // by the earliest one (spec 03 §Hard deadlines).
    groups.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.root_id.cmp(&b.root_id)));

    let mut claimed: HashSet<String> = HashSet::new();
    let mut sets = Vec::new();
    for group in groups {
        let carriers: Vec<&IssueNode> = group
            .carriers
            .iter()
            .filter_map(|id| graph.node(id))
            .filter(|node| !claimed.contains(&node.id))
            .collect();
        if carriers.is_empty() {
            continue;
        }
        if let Some(set) = promise(
            graph,
            &group.root_id,
            group.date,
            &carriers,
            estimates,
            estimates_p90,
            worked,
            snoozed,
            &mut claimed,
        ) {
            sets.push(set);
        }
    }
    sets
}

/// A member that carries the hard-deadline label and a due date.
fn is_hard_carrier(graph: &IssueGraph, node: &IssueNode) -> bool {
    node.is_mine
        && node.due_date.is_some()
        && !graph.is_done_ish(&node.id)
        && node
            .labels
            .iter()
            .any(|label| graph.config().is_hard_deadline_label(label))
}

/// What one blocker of a promise member means (spec 03 §Hard deadlines: scope
/// and blockers).
enum Blocker {
    /// Mine, open: the promise takes its subtree in.
    Promise,
    /// Closed: it does not block anymore.
    Done,
    /// Not mine, in review or not cached: the promise names it, it cannot serve
    /// it.
    Foreign(String),
}

/// Classify `blocker` against the issues the promise already claims: the rule
/// is the promise's *scope* — the carrier's subtree plus every mine, open issue
/// blocking a member.
fn classify_blocker(graph: &IssueGraph, promised: &HashSet<String>, blocker: &str) -> Blocker {
    if promised.contains(blocker) {
        return Blocker::Promise;
    }
    let Some(node) = graph.node(blocker) else {
        // Not cached: we cannot prove it is done, and it is not work.
        return Blocker::Foreign(blocker.to_owned());
    };
    if node.is_closed() {
        return Blocker::Done;
    }
    if is_mine_actionable(graph, node) && !graph.is_in_review(blocker) {
        Blocker::Promise
    } else {
        Blocker::Foreign(node.identifier.clone())
    }
}

/// The promise of one `(root, date)` group of carriers.
#[allow(clippy::too_many_arguments)]
fn promise(
    graph: &IssueGraph,
    root_id: &str,
    date: NaiveDate,
    carriers: &[&IssueNode],
    estimates: &HashMap<String, f64>,
    estimates_p90: &HashMap<String, f64>,
    worked: &HashMap<String, f64>,
    snoozed: &Snoozes,
    claimed: &mut HashSet<String>,
) -> Option<HardSet> {
    // The issues the promise claims, and which carrier each was found for.
    let mut here: HashSet<String> = HashSet::new();
    let mut origin: HashMap<String, usize> = HashMap::new();
    let mut carrier_subtree: HashSet<String> = HashSet::new();
    // The nodes whose blockers still have to be examined.
    let mut gate: VecDeque<(String, usize)> = VecDeque::new();
    let mut gate_seen: HashSet<String> = HashSet::new();

    for (index, carrier) in carriers.iter().enumerate() {
        for id in subtree_members(graph, &carrier.id) {
            here.insert(id.clone());
            carrier_subtree.insert(id.clone());
            origin.entry(id.clone()).or_insert(index);
            if gate_seen.insert(id.clone()) {
                gate.push_back((id, index));
            }
        }
        for id in gate_path(graph, &carrier.id) {
            origin.entry(id.clone()).or_insert(index);
            if gate_seen.insert(id.clone()) {
                gate.push_back((id, index));
            }
        }
    }

    let mut foreign: Vec<String> = Vec::new();
    while let Some((node_id, index)) = gate.pop_front() {
        for blocker in graph.blockers_of(&node_id).to_vec() {
            if here.contains(&blocker) {
                continue;
            }
            match classify_blocker(graph, &here, &blocker) {
                // Closed: it does not block anymore.
                Blocker::Done => {}
                Blocker::Foreign(identifier) => foreign.push(identifier),
                Blocker::Promise => {
                    for id in subtree_members(graph, &blocker) {
                        here.insert(id.clone());
                        origin.entry(id.clone()).or_insert(index);
                        if gate_seen.insert(id.clone()) {
                            gate.push_back((id, index));
                        }
                    }
                    for id in gate_path(graph, &blocker) {
                        origin.entry(id.clone()).or_insert(index);
                        if gate_seen.insert(id.clone()) {
                            gate.push_back((id, index));
                        }
                    }
                }
            }
        }
    }

    // Another promise may already hold part of this subtree — a nested carrier,
    // or a blocker shared with an earlier promise, which "inherits the earliest
    // one" (spec 03 §Hard deadlines: scope and blockers). That work belongs to
    // the other promise, served first: it is not claimed twice.
    here.retain(|id| !claimed.contains(id));
    carrier_subtree.retain(|id| here.contains(id));

    // The promise's work: the graph leaves it claims that are mine, open and
    // not deferred by a snooze (a snoozed ticket is not work until morning).
    let leaves: Vec<&IssueNode> = here
        .iter()
        .filter_map(|id| graph.node(id))
        .filter(|node| node.is_mine && !graph.is_done_ish(&node.id))
        .filter(|node| graph.children_of(&node.id).is_empty())
        .filter(|node| !snoozed.covers(graph, &node.id))
        .collect();

    // A leaf whose active blockers are not all in the promise, which is not
    // actionable by me (spec 03 §Head step 2), or whose blockers are snoozed
    // cannot be started: it stays in the hours but is not a head. A snoozed
    // blocker is not done — it just waits — so what it gates waits with it.
    let mut servable: Vec<&IssueNode> = Vec::new();
    for leaf in &leaves {
        if !is_mine_actionable(graph, leaf) {
            continue;
        }
        let blocked = gate_path(graph, &leaf.id).iter().any(|node| {
            graph.blockers_of(node).iter().any(|blocker| {
                if snoozed.covers(graph, blocker) {
                    return true;
                }
                let Blocker::Foreign(identifier) = classify_blocker(graph, &here, blocker) else {
                    return false;
                };
                foreign.push(identifier);
                true
            })
        });
        if !blocked {
            servable.push(leaf);
        }
    }

    if servable.is_empty() {
        // Nothing actionable: there is no promise to serve first. The work
        // stays where it was.
        return None;
    }

    let heads = ordered_heads(graph, &servable, &here, &carrier_subtree, carriers, &origin);
    let hours: f64 = leaves
        .iter()
        .map(|leaf| leaf_remaining_hours(leaf, estimates, worked))
        .sum();
    let hours_p90: f64 = leaves
        .iter()
        .map(|leaf| leaf_remaining_hours(leaf, estimates_p90, worked))
        .sum();

    foreign.sort();
    foreign.dedup();
    for id in &here {
        claimed.insert(id.clone());
    }
    Some(HardSet {
        root_id: root_id.to_owned(),
        date,
        carriers: carriers
            .iter()
            .map(|node| node.identifier.clone())
            .collect(),
        heads,
        hours,
        hours_p90,
        members: leaves.len(),
        foreign_blockers: foreign,
        claims: here,
    })
}

/// The promise's heads in service order (`docs/spec/03`): a leaf comes after
/// every leaf of a promise blocker that gates it (directly or through an
/// ancestor), ties broken by sequence order. A `blocks` cycle is a back-edge
/// and is skipped.
fn ordered_heads(
    graph: &IssueGraph,
    servable: &[&IssueNode],
    here: &HashSet<String>,
    carrier_subtree: &HashSet<String>,
    carriers: &[&IssueNode],
    origin: &HashMap<String, usize>,
) -> Vec<HardSetHead> {
    let servable_ids: HashSet<&str> = servable.iter().map(|node| node.id.as_str()).collect();

    // Each leaf depends on the leaves of every promise blocker gating it.
    let mut deps: HashMap<String, Vec<String>> = HashMap::new();
    for leaf in servable {
        let mut blocked_by: Vec<String> = Vec::new();
        for node in gate_path(graph, &leaf.id) {
            for blocker in graph.blockers_of(&node) {
                if !here.contains(blocker) {
                    continue;
                }
                for member in subtree_members(graph, blocker) {
                    if member != leaf.id && servable_ids.contains(member.as_str()) {
                        blocked_by.push(member);
                    }
                }
            }
        }
        blocked_by.sort();
        blocked_by.dedup();
        deps.insert(leaf.id.clone(), blocked_by);
    }

    let mut order: Vec<&IssueNode> = servable.to_vec();
    order.sort_by_key(|node| sequence_key(graph, node));

    let mut state: HashMap<String, u8> = HashMap::new();
    let mut out: Vec<&IssueNode> = Vec::new();
    for leaf in order {
        visit(graph, &leaf.id, &deps, &mut state, &mut out);
    }

    out.into_iter()
        .map(|node| {
            let blocks = (!carrier_subtree.contains(&node.id)).then(|| {
                origin
                    .get(&node.id)
                    .and_then(|index| carriers.get(*index))
                    .or_else(|| carriers.first())
                    .map(|carrier| carrier.identifier.clone())
            });
            HardSetHead {
                issue_id: node.id.clone(),
                identifier: node.identifier.clone(),
                title: node.title.clone(),
                blocks: blocks.flatten(),
            }
        })
        .collect()
}

/// Depth-first topological visit: dependencies first, a back-edge skipped.
fn visit<'a>(
    graph: &'a IssueGraph,
    id: &str,
    deps: &HashMap<String, Vec<String>>,
    state: &mut HashMap<String, u8>,
    out: &mut Vec<&'a IssueNode>,
) {
    match state.get(id) {
        Some(2) => return,
        // In progress: a `blocks` cycle; skipping the back-edge breaks it.
        Some(1) => return,
        _ => {}
    }
    state.insert(id.to_owned(), 1);
    if let Some(blocked_by) = deps.get(id) {
        for dependency in blocked_by {
            visit(graph, dependency, deps, state, out);
        }
    }
    state.insert(id.to_owned(), 2);
    if let Some(node) = graph.node(id) {
        out.push(node);
    }
}

/// A deterministic position for the tie-break of [`ordered_heads`]: the leaf's
/// sequence root, then its place in that sequence.
fn sequence_key(graph: &IssueGraph, node: &IssueNode) -> (String, usize, String) {
    let root_id = root_of(graph, &node.id).unwrap_or_else(|| node.id.clone());
    let position = sequence_for_root(graph, &root_id)
        .and_then(|sequence| {
            sequence
                .members
                .iter()
                .position(|member| member == &node.id)
        })
        .unwrap_or(usize::MAX);
    (root_id, position, node.id.clone())
}

/// The non-canceled subtree of `id`, `id` included, depth first.
fn subtree_members(graph: &IssueGraph, id: &str) -> Vec<String> {
    let mut members = Vec::new();
    let mut stack = vec![id.to_owned()];
    while let Some(node_id) = stack.pop() {
        let Some(node) = graph.node(&node_id) else {
            continue;
        };
        if node.is_canceled() {
            continue;
        }
        members.push(node_id.clone());
        for child in graph.children_of(&node_id).iter().rev() {
            stack.push(child.clone());
        }
    }
    members
}

/// The path from `id`'s sequence root down to `id`, inclusive: the nodes whose
/// blockers gate `id` (spec 03 §Head step 3).
fn gate_path(graph: &IssueGraph, id: &str) -> Vec<String> {
    let mut path = vec![id.to_owned()];
    let mut current = id.to_owned();
    while let Some(parent_id) = graph.node(&current).and_then(|node| node.parent_id.clone()) {
        match graph.node(&parent_id) {
            Some(parent) if parent.is_mine => {
                path.push(parent_id.clone());
                current = parent_id;
            }
            _ => break,
        }
    }
    path.reverse();
    path
}

/// Remaining work of a sequence, in hours (`docs/spec/03`).
///
/// Sums, over the leaves that are mine, not done-ish and not covered by a
/// snooze, [`leaf_remaining_hours`].
///
/// `estimates` and `worked` may be keyed either by issue id or by identifier
/// (`KFF-129`), which is what the DB and the work-log produce respectively;
/// the issue id wins when both are present.
pub fn remaining_hours(
    graph: &IssueGraph,
    seq: &WorkSequence,
    estimates: &HashMap<String, f64>,
    worked: &HashMap<String, f64>,
    snoozed: &Snoozes,
) -> f64 {
    seq.leaves
        .iter()
        .filter_map(|leaf_id| graph.node(leaf_id))
        .filter(|leaf| leaf.is_mine && !graph.is_done_ish(&leaf.id))
        .filter(|leaf| !snoozed.covers(graph, &leaf.id))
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
    use crate::issue::{GraphBuilder, StateType};
    use chrono::{DateTime, NaiveDate, TimeZone as _, Utc};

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
        assert_eq!(
            head(&graph, &seq, &Snoozes::default()),
            Some("A".to_string())
        );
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
        assert_eq!(
            head(&graph, &seq, &Snoozes::default()),
            Some("next".to_string())
        );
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
        assert_eq!(
            head(&graph, &seq, &Snoozes::default()),
            Some("mine".to_string())
        );
    }

    #[test]
    fn head_accepts_unassigned_leaf_created_by_me() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine().creator("me"))
            .build();
        let seq = sequence_of(&graph, "A").expect("sequence");
        assert_eq!(
            head(&graph, &seq, &Snoozes::default()),
            Some("A".to_string())
        );
    }

    #[test]
    fn head_rejects_unassigned_leaf_created_by_someone_else() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("A", "KFF-1", |n| n.mine().creator("other"))
            .build();
        let seq = sequence_of(&graph, "A").expect("sequence");
        assert_eq!(head(&graph, &seq, &Snoozes::default()), None);
        assert!(is_idle(&graph, &seq, &Snoozes::default()));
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
        assert_eq!(head(&graph, &seq, &Snoozes::default()), None);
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
        assert_eq!(head(&graph, &seq, &Snoozes::default()), None);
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
        assert_eq!(
            head(&graph, &seq, &Snoozes::default()),
            Some("leaf".to_string())
        );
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
        assert_eq!(head(&graph, &seq, &Snoozes::default()), None);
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
            heads_in_order(&graph, &seq, &HashSet::new(), &Snoozes::default()),
            ["a".to_string(), "b".to_string()]
        );
        assert_eq!(
            heads_in_order(&graph, &seq, &set(&["a", "root"]), &Snoozes::default()),
            ["b".to_string()]
        );
        assert!(heads_in_order(&graph, &seq, &set(&["a", "b"]), &Snoozes::default()).is_empty());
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
        assert!(heads_in_order(&graph, &seq, &HashSet::new(), &Snoozes::default()).is_empty());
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
        assert_eq!(
            remaining_hours(&graph, &seq, &estimates, &worked, &Snoozes::default()),
            13.0
        );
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
                &HashMap::from([("KFF-2".to_string(), 5.0)]),
                &Snoozes::default()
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

    fn placed() -> HashSet<String> {
        set(&["root"])
    }

    fn estimates(entries: &[(&str, f64)]) -> HashMap<String, f64> {
        entries
            .iter()
            .map(|(id, hours)| ((*id).to_string(), *hours))
            .collect()
    }

    /// `root ─┬─ first (4h)`, `└─ carrier (2h, hard label, due 2026-10-30)`.
    fn carrier_leaf_graph() -> IssueGraph {
        GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("first", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(1.0)
            })
            .node("carrier", "KFF-3", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(2.0)
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .build()
    }

    /// A carrier leaf after an unfinished sibling claims only itself
    /// (spec 03 §Hard deadlines: the carrier's subtree).
    #[test]
    fn a_carrier_leaf_claims_only_itself_and_not_the_sibling_before_it() {
        let graph = carrier_leaf_graph();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &estimates(&[("first", 4.0), ("carrier", 2.0)]),
            &estimates(&[("first", 4.0), ("carrier", 2.0)]),
            &HashMap::new(),
            &Snoozes::default(),
        );
        assert_eq!(sets.len(), 1);
        let promise = &sets[0];
        assert_eq!(promise.root_id, "root");
        assert_eq!(promise.date, date(2026, 10, 30));
        assert_eq!(promise.carriers, ["KFF-3"]);
        assert_eq!(promise.claims, set(&["carrier"]));
        assert_eq!(promise.members, 1);
        assert_eq!(promise.hours, 2.0);
        assert_eq!(
            promise.heads,
            vec![HardSetHead {
                issue_id: "carrier".to_owned(),
                identifier: "KFF-3".to_owned(),
                title: "KFF-3".to_owned(),
                blocks: None,
            }]
        );
        assert!(
            !promise.claims.contains("first"),
            "the sibling before the carrier is not work for the promise"
        );
    }

    /// Two hard carriers on different dates, one inside the other's subtree: the
    /// earlier one keeps its own promise and the outer one does not claim its
    /// work again — no issue is served twice.
    #[test]
    fn a_nested_carrier_keeps_its_own_promise() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("outer", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 11, 6)
                    .label("Hard Deadline")
            })
            .node("inner", "KFF-3", |n| {
                n.parent("outer")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("own", "KFF-4", |n| {
                n.parent("outer")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(2.0)
            })
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        assert_eq!(sets.len(), 2, "one promise per date");
        assert_eq!(sets[0].claims, set(&["inner"]));
        assert_eq!(
            sets[1].claims,
            set(&["outer", "own"]),
            "the outer promise does not re-claim the inner's work"
        );
        let mut seen: HashSet<&String> = HashSet::new();
        for set in &sets {
            for id in &set.claims {
                assert!(seen.insert(id), "{id} is claimed twice");
            }
        }
    }

    /// A blocker of two promises on different dates inherits the earliest one
    /// (spec 03 §Hard deadlines: scope and blockers): the later promise does not
    /// claim it again.
    #[test]
    fn a_shared_blocker_joins_the_earliest_promise_only() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("early", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("late", "KFF-3", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(2.0)
                    .due_on(2026, 11, 6)
                    .label("Hard Deadline")
            })
            .node("blocker", "KFF-4", |n| n.mine().creator("me").started())
            .blocker("blocker", "early")
            .blocker("blocker", "late")
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[0].claims, set(&["early", "blocker"]));
        assert_eq!(sets[1].claims, set(&["late"]));
        assert_eq!(
            sets[1]
                .heads
                .iter()
                .map(|h| h.issue_id.as_str())
                .collect::<Vec<_>>(),
            ["late"],
            "the later promise serves what it can start"
        );
    }

    /// A carrier parent claims its whole subtree, in sequence order.
    #[test]
    fn a_carrier_parent_claims_its_subtree() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("a", "KFF-3", |n| {
                n.parent("carrier")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(1.0)
            })
            .node("b", "KFF-4", |n| {
                n.parent("carrier")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(2.0)
            })
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &estimates(&[("a", 3.0), ("b", 5.0)]),
            &estimates(&[("a", 3.0), ("b", 5.0)]),
            &HashMap::new(),
            &Snoozes::default(),
        );
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].claims, set(&["carrier", "a", "b"]));
        assert_eq!(sets[0].hours, 8.0);
        assert_eq!(sets[0].members, 2);
        let heads: Vec<&str> = sets[0].heads.iter().map(|h| h.issue_id.as_str()).collect();
        assert_eq!(heads, ["a", "b"]);
        assert!(sets[0].heads.iter().all(|head| head.blocks.is_none()));
    }

    /// A done sub-issue is not work, and a soft deadline is no promise.
    #[test]
    fn a_soft_deadline_creates_no_promise_and_done_work_is_ignored() {
        let soft = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root").mine().creator("me").due_on(2026, 10, 30)
            })
            .build();
        assert!(
            hard_deadline_sets(
                &soft,
                &placed(),
                &HashMap::new(),
                &HashMap::new(),
                &HashMap::new(),
                &Snoozes::default()
            )
            .is_empty(),
            "a soft deadline is not a promise"
        );

        let done = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("a", "KFF-3", |n| {
                n.parent("carrier")
                    .mine()
                    .creator("me")
                    .completed()
                    .sub_issue_sort_order(1.0)
            })
            .node("b", "KFF-4", |n| {
                n.parent("carrier")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(2.0)
            })
            .build();
        let sets = hard_deadline_sets(
            &done,
            &placed(),
            &estimates(&[("a", 3.0), ("b", 5.0)]),
            &estimates(&[("a", 3.0), ("b", 5.0)]),
            &HashMap::new(),
            &Snoozes::default(),
        );
        assert_eq!(sets[0].hours, 5.0);
        assert_eq!(sets[0].members, 1);
    }

    /// A carrier that is not placed gets no promise.
    #[test]
    fn an_unplaced_carrier_gets_no_promise() {
        assert!(
            hard_deadline_sets(
                &carrier_leaf_graph(),
                &HashSet::new(),
                &HashMap::new(),
                &HashMap::new(),
                &HashMap::new(),
                &Snoozes::default()
            )
            .is_empty()
        );
    }

    /// A direct blocker is inherited with the same date, served first, and its
    /// work counts in the promise's hours.
    #[test]
    fn a_direct_blocker_is_inherited_and_served_first() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("blocker", "KFF-3", |n| n.mine().creator("me").started())
            .blocker("blocker", "carrier")
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &estimates(&[("carrier", 2.0), ("blocker", 5.0)]),
            &estimates(&[("carrier", 2.0), ("blocker", 5.0)]),
            &HashMap::new(),
            &Snoozes::default(),
        );
        assert_eq!(sets.len(), 1);
        let heads: Vec<(&str, Option<&str>)> = sets[0]
            .heads
            .iter()
            .map(|head| (head.issue_id.as_str(), head.blocks.as_deref()))
            .collect();
        assert_eq!(heads, [("blocker", Some("KFF-2")), ("carrier", None)]);
        assert_eq!(sets[0].hours, 7.0);
        assert_eq!(sets[0].members, 2);
        assert_eq!(sets[0].claims, set(&["carrier", "blocker"]));
    }

    /// A blocker of a blocker is inherited too, transitively.
    #[test]
    fn a_transitive_blocker_is_inherited() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("blocker1", "KFF-3", |n| n.mine().creator("me").started())
            .node("blocker2", "KFF-4", |n| n.mine().creator("me").started())
            .blocker("blocker1", "carrier")
            .blocker("blocker2", "blocker1")
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        let heads: Vec<&str> = sets[0].heads.iter().map(|h| h.issue_id.as_str()).collect();
        assert_eq!(heads, ["blocker2", "blocker1", "carrier"]);
    }

    /// A blocker of an *ancestor* of the carrier blocks the whole subtree
    /// (spec 03 §Head step 3), so it is inherited too.
    #[test]
    fn a_blocker_of_an_ancestor_is_inherited() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("mid", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .node("carrier", "KFF-3", |n| {
                n.parent("mid")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("blocker", "KFF-4", |n| n.mine().creator("me").started())
            .blocker("blocker", "mid")
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        let heads: Vec<&str> = sets[0].heads.iter().map(|h| h.issue_id.as_str()).collect();
        assert_eq!(heads, ["blocker", "carrier"]);
    }

    /// A blocker in Triage is inherited: it is served from the promise, even
    /// though it is not placed (spec 03 §Hard deadlines).
    #[test]
    fn a_blocker_in_triage_is_inherited() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            // Not placed: it is not a child of any bucket.
            .node("blocker", "KFF-3", |n| n.mine().creator("me").started())
            .blocker("blocker", "carrier")
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        let heads: Vec<&str> = sets[0].heads.iter().map(|h| h.issue_id.as_str()).collect();
        assert_eq!(heads, ["blocker", "carrier"]);
        assert_eq!(sets[0].claims, set(&["carrier", "blocker"]));
    }

    /// A blocker that is not mine is named, not served.
    #[test]
    fn a_blocker_that_is_not_mine_is_foreign() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("a", "KFF-3", |n| {
                n.parent("carrier")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(1.0)
            })
            .node("b", "KFF-4", |n| {
                n.parent("carrier")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(2.0)
            })
            .node("blocker", "KFF-5", |n| {
                n.not_mine().assignee("someone").started()
            })
            .blocker("blocker", "b")
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        assert_eq!(sets.len(), 1);
        let heads: Vec<&str> = sets[0].heads.iter().map(|h| h.issue_id.as_str()).collect();
        assert_eq!(heads, ["a"], "the blocked leaf cannot be started");
        assert_eq!(sets[0].foreign_blockers, ["KFF-5"]);
        assert!(!sets[0].claims.contains("blocker"));
        // The blocked leaf is still work the promise must do.
        assert_eq!(sets[0].members, 2);
    }

    /// A leaf assigned to someone else is not a head, even when it is mine
    /// because I created it (spec 03 §Head step 2): it stays in the hours.
    #[test]
    fn a_promise_skips_a_leaf_assigned_to_someone_else() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("mine", "KFF-3", |n| {
                n.parent("carrier")
                    .mine()
                    .creator("me")
                    .assignee("me")
                    .sub_issue_sort_order(1.0)
            })
            .node("theirs", "KFF-4", |n| {
                n.parent("carrier")
                    .mine()
                    .creator("me")
                    .assignee("someone")
                    .sub_issue_sort_order(2.0)
            })
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        let heads: Vec<&str> = sets[0].heads.iter().map(|h| h.issue_id.as_str()).collect();
        assert_eq!(heads, ["mine"]);
        assert_eq!(sets[0].members, 2, "both are mine, so both are work");
    }

    /// A `blocks` cycle terminates instead of looping.
    #[test]
    fn a_blocks_cycle_terminates() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("blocker", "KFF-3", |n| n.mine().creator("me").started())
            .blocker("blocker", "carrier")
            .blocker("carrier", "blocker")
            .build();
        let sets = hard_deadline_sets(
            &graph,
            &placed(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        let heads: Vec<&str> = sets[0].heads.iter().map(|h| h.issue_id.as_str()).collect();
        assert_eq!(heads.len(), 2);
        assert!(heads.contains(&"carrier") && heads.contains(&"blocker"));
    }

    /// A snooze is a small set of `(issue id, end)` pairs; the end itself is
    /// the app's business, the core only asks whether an id is in force.
    fn snoozed(ids: &[&str]) -> Snoozes {
        let end = Utc
            .with_ymd_and_hms(2026, 10, 29, 8, 0, 0)
            .single()
            .expect("a valid instant");
        Snoozes::new(ids.iter().map(|id| ((*id).to_string(), end)))
    }

    /// A snoozed leaf is not a head: the sequence advances to the next one,
    /// and its hours do not count as remaining work (`docs/spec/03` §Snoozed
    /// tickets).
    #[test]
    fn a_snoozed_leaf_is_skipped_and_leaves_the_remaining_work_alone() {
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
        let seq = sequence_for_root(&graph, "root").expect("sequence");
        let mut estimates = HashMap::new();
        estimates.insert("a".to_string(), 4.0);
        estimates.insert("b".to_string(), 2.0);
        let snoozes = snoozed(&["a"]);

        assert_eq!(
            head(&graph, &seq, &snoozes),
            Some("b".to_string()),
            "the snoozed leaf is not proposed"
        );
        assert_eq!(
            remaining_hours(&graph, &seq, &estimates, &HashMap::new(), &snoozes),
            2.0,
            "a snoozed leaf is not work today"
        );
        assert_eq!(
            remaining_hours(
                &graph,
                &seq,
                &estimates,
                &HashMap::new(),
                &Snoozes::default()
            ),
            6.0,
            "without the snooze both leaves count"
        );
    }

    /// A snoozed parent defers its whole subtree: its leaves are not heads and
    /// not remaining work, while a sibling stays schedulable.
    #[test]
    fn a_snoozed_parent_defers_its_subtree() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("parent", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(1.0)
            })
            .node("child", "KFF-3", |n| {
                n.parent("parent").mine().creator("me")
            })
            .node("sibling", "KFF-4", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .sub_issue_sort_order(2.0)
            })
            .build();
        let seq = sequence_for_root(&graph, "root").expect("sequence");
        let mut estimates = HashMap::new();
        estimates.insert("child".to_string(), 3.0);
        estimates.insert("sibling".to_string(), 2.0);
        let snoozes = snoozed(&["parent"]);

        assert_eq!(head(&graph, &seq, &snoozes), Some("sibling".to_string()));
        assert_eq!(
            remaining_hours(&graph, &seq, &estimates, &HashMap::new(), &snoozes),
            2.0
        );
        assert!(
            !snoozes.covers(&graph, "sibling"),
            "the sibling is not under the snoozed parent"
        );
    }

    /// A snoozed hard carrier has no promise, and a snoozed blocker leaves
    /// what it gates unservable (`docs/spec/03` §Snoozed tickets).
    #[test]
    fn snoozed_tickets_leave_hard_deadline_promises() {
        let carrier = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .build();
        assert!(
            hard_deadline_sets(
                &carrier,
                &placed(),
                &HashMap::new(),
                &HashMap::new(),
                &HashMap::new(),
                &snoozed(&["carrier"]),
            )
            .is_empty(),
            "a snoozed carrier is not a promise"
        );

        let gated = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 10, 30)
                    .label("Hard Deadline")
            })
            .node("leaf", "KFF-3", |n| {
                n.parent("carrier").mine().creator("me")
            })
            .node("blocker", "KFF-4", |n| n.mine().creator("me").started())
            .blocker("blocker", "leaf")
            .build();
        assert!(
            hard_deadline_sets(
                &gated,
                &placed(),
                &HashMap::new(),
                &HashMap::new(),
                &HashMap::new(),
                &snoozed(&["blocker"]),
            )
            .is_empty(),
            "the leaf is gated by a snoozed blocker: nothing can start"
        );
    }
}
