//! The hard-deadline input step (spec 04 §Hard deadlines are guarantees).
//!
//! A hard deadline is a promise, and its scope is the carrier's subtree plus
//! every issue blocking a promise member (spec 03 §Hard deadlines: scope and
//! blockers). That scope spans sequences, has its own urgency and must be
//! served before the carrier's siblings — while a sibling must not inherit the
//! hard date. So the promise is *split out* before the round robin runs:
//! [`apply_hard_deadlines`] removes the claimed issues from their regular
//! sequences and inserts one virtual sequence per promise, in the carrier's
//! bucket just before the carrier's own sequence. The virtual sequence carries
//! the promise's `deadline_work`, so the super bucket of
//! [`crate::schedule::deadlines`] promotes it exactly like any other
//! hard-deadline sequence.

use std::collections::{HashMap, HashSet};

use crate::issue::IssueGraph;
use crate::schedule::types::{HardSeq, HeadInfo, SchedNode, SeqInfo};
use crate::sequence::{self, Deadline, DeadlineWork, HardSet, WorkSequence};
use crate::snooze::Snoozes;

/// Rewrite `tree` so every hard-deadline promise is its own virtual sequence
/// (spec 04 §Hard deadlines are guarantees).
///
/// Regular sequences that lose claimed issues are rebuilt; a sequence the split
/// empties is dropped. A promise whose carrier is not in the tree (Triage
/// carrier) or that has no servable head is not split out at all, so nothing is
/// removed from the tree for it. Returns `tree` unchanged when there is no
/// promise to split.
///
/// `served` is the decayed served hours per ticket identifier (spec 04
/// §History): the split keeps the history of the claimed tickets with the
/// promise and the rest with the regular sequence.
pub fn apply_hard_deadlines(
    graph: &IssueGraph,
    tree: SchedNode,
    estimates: &HashMap<String, f64>,
    estimates_p90: &HashMap<String, f64>,
    worked: &HashMap<String, f64>,
    served: &HashMap<String, f64>,
    snoozed: &Snoozes,
) -> SchedNode {
    let mut placed_roots: HashSet<String> = HashSet::new();
    collect_roots(&tree, &mut placed_roots);
    let sets = sequence::hard_deadline_sets(
        graph,
        &placed_roots,
        estimates,
        estimates_p90,
        worked,
        snoozed,
    );
    if sets.is_empty() {
        return tree;
    }

    let mut claimed: HashSet<String> = HashSet::new();
    for set in &sets {
        claimed.extend(set.claims.iter().cloned());
    }
    let split = Split {
        graph,
        estimates,
        estimates_p90,
        worked,
        served,
        snoozed,
        claimed,
        sets,
    };
    rebuild(tree, &split)
}

/// Everything the split reads.
struct Split<'a> {
    graph: &'a IssueGraph,
    estimates: &'a HashMap<String, f64>,
    estimates_p90: &'a HashMap<String, f64>,
    worked: &'a HashMap<String, f64>,
    /// Decayed served hours per ticket identifier (spec 04 §History).
    served: &'a HashMap<String, f64>,
    /// The tickets deferred to the next morning (spec 03 §Snoozed tickets).
    snoozed: &'a Snoozes,
    /// Every issue id claimed by a promise, removed from its regular sequence.
    claimed: HashSet<String>,
    /// The promises, in the deterministic order of [`sequence::hard_deadline_sets`].
    sets: Vec<HardSet>,
}

/// The root ids of the sequences the tree holds.
fn collect_roots(node: &SchedNode, roots: &mut HashSet<String>) {
    match node {
        SchedNode::Bucket { children, .. } => {
            for child in children {
                collect_roots(child, roots);
            }
        }
        SchedNode::Sequence(info) => {
            roots.insert(info.root_id.clone());
        }
    }
}

/// Rebuild a node with its promises split out.
fn rebuild(node: SchedNode, split: &Split) -> SchedNode {
    match node {
        SchedNode::Bucket {
            id,
            name,
            weight,
            children,
        } => {
            let mut rebuilt = Vec::with_capacity(children.len());
            for child in children {
                match child {
                    SchedNode::Sequence(info) => {
                        push_promises(&info.root_id, &mut rebuilt, split);
                        if let Some(regular) = regular_sequence(&info, split) {
                            rebuilt.push(SchedNode::Sequence(regular));
                        }
                    }
                    SchedNode::Bucket { .. } => rebuilt.push(rebuild(child, split)),
                }
            }
            SchedNode::Bucket {
                id,
                name,
                weight,
                children: rebuilt,
            }
        }
        // A sequence at the root is wrapped in the implicit bucket, like
        // `srr::Sim::new` does.
        SchedNode::Sequence(info) => {
            let mut children = Vec::new();
            push_promises(&info.root_id, &mut children, split);
            if let Some(regular) = regular_sequence(&info, split) {
                children.push(SchedNode::Sequence(regular));
            }
            SchedNode::Bucket {
                id: 0,
                name: String::new(),
                weight: 1,
                children,
            }
        }
    }
}

/// Push the virtual sequence of every promise of `root_id`, before the
/// carrier's own sequence.
fn push_promises(root_id: &str, out: &mut Vec<SchedNode>, split: &Split) {
    for set in split.sets.iter().filter(|set| set.root_id == root_id) {
        out.push(promise_sequence(set, split));
    }
}

/// The virtual sequence of one promise (spec 04 §Hard deadlines are
/// guarantees): its heads in service order, the one hard date, and the work it
/// requires.
fn promise_sequence(set: &HardSet, split: &Split) -> SchedNode {
    let heads: Vec<HeadInfo> = set
        .heads
        .iter()
        .map(|head| {
            let node = split
                .graph
                .node(&head.issue_id)
                .expect("a promise head is a cached issue");
            HeadInfo {
                issue_id: head.issue_id.clone(),
                identifier: head.identifier.clone(),
                title: head.title.clone(),
                remaining_hours: sequence::leaf_remaining_hours(
                    node,
                    split.estimates,
                    split.worked,
                ),
            }
        })
        .collect();
    let carrier = set
        .carriers
        .first()
        .expect("a promise has at least one carrier");

    let priority = set
        .claims
        .iter()
        .filter_map(|id| split.graph.node(id))
        .map(|node| node.priority)
        .filter(|priority| *priority != 0)
        .min()
        .unwrap_or(0);
    let inherited: Vec<(String, String)> = set
        .heads
        .iter()
        .filter_map(|head| {
            head.blocks
                .as_ref()
                .map(|carrier| (head.issue_id.clone(), carrier.clone()))
        })
        .collect();

    SchedNode::Sequence(SeqInfo {
        // Stable across a due-date change: the Schedule tab's selection names
        // the promise by this id, and re-dating a hard deadline must not drop
        // the ticket the user is reading (spec 08 §Async & state rules).
        root_id: format!("hard:{carrier}"),
        heads,
        priority,
        deadlines: vec![Deadline {
            date: set.date,
            hard: true,
        }],
        deadline_work: vec![DeadlineWork {
            date: set.date,
            hours: set.hours,
            hours_p90: set.hours_p90,
            members: set.members,
        }],
        remaining_hours: set.hours,
        remaining_hours_p90: set.hours_p90,
        served_hours_decayed: served_of(split, &set.claims),
        hard_set: Some(HardSeq {
            carrier: carrier.clone(),
            date: set.date,
            inherited,
            foreign_blockers: set.foreign_blockers.clone(),
        }),
    })
}

/// Rebuild a regular sequence without the issues a promise claimed. `None` when
/// nothing actionable is left (the sequence is dropped), the sequence itself
/// when no claimed issue is one of its members.
fn regular_sequence(info: &SeqInfo, split: &Split) -> Option<SeqInfo> {
    let original = sequence::sequence_for_root(split.graph, &info.root_id)
        .expect("the tree was built from this graph");
    if !original
        .members
        .iter()
        .any(|member| split.claimed.contains(member))
    {
        return Some(info.clone());
    }

    let reduced = work_sequence_without(&original, &split.claimed);
    let mut rebuilt = SeqInfo::of(
        split.graph,
        &reduced,
        split.estimates,
        split.estimates_p90,
        split.worked,
        split.snoozed,
    )?;
    // The promise carries the history of the tickets it claims; the sequence
    // keeps the history of what stays with it.
    rebuilt.served_hours_decayed = (info.served_hours_decayed
        - original
            .members
            .iter()
            .filter(|member| split.claimed.contains(*member))
            .map(|member| served_of_issue(split, member))
            .sum::<f64>())
    .max(0.0);
    Some(rebuilt)
}

/// The decayed served hours of every claimed issue of `ids`.
fn served_of(split: &Split, ids: &HashSet<String>) -> f64 {
    ids.iter().map(|id| served_of_issue(split, id)).sum()
}

/// The decayed served hours of one issue, by its identifier (spec 04
/// §History): `served` is keyed the way the work log keys its intervals.
fn served_of_issue(split: &Split, issue_id: &str) -> f64 {
    split
        .graph
        .node(issue_id)
        .and_then(|node| split.served.get(&node.identifier))
        .copied()
        .unwrap_or(0.0)
}

/// `seq` without the excluded members. Leafness is kept from the original
/// sequence, so a parent whose children were all claimed does not become a leaf
/// and does not double-count its sub-issues.
fn work_sequence_without(seq: &WorkSequence, excluded: &HashSet<String>) -> WorkSequence {
    WorkSequence {
        root_id: seq.root_id.clone(),
        members: seq
            .members
            .iter()
            .filter(|member| !excluded.contains(*member))
            .cloned()
            .collect(),
        leaves: seq
            .leaves
            .iter()
            .filter(|leaf| !excluded.contains(*leaf))
            .cloned()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::issue::GraphBuilder;
    use crate::schedule::types::FixedFocusHours;
    use crate::schedule::{StrategyParams, schedule};
    use crate::sequence::{heads_in_order, remaining_hours, sequence_deadlines, sequence_priority};
    use crate::snooze::Snoozes;
    use chrono::NaiveDate;
    use pretty_assertions::assert_eq;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 6, day).expect("valid date")
    }

    fn estimates(entries: &[(&str, f64)]) -> HashMap<String, f64> {
        entries
            .iter()
            .map(|(id, hours)| ((*id).to_string(), *hours))
            .collect()
    }

    /// The sequence node of `root_id`, without deadline work (the split adds
    /// it).
    fn sequence_node(
        graph: &IssueGraph,
        root_id: &str,
        estimates: &HashMap<String, f64>,
    ) -> SchedNode {
        let seq = sequence::sequence_for_root(graph, root_id).expect("sequence");
        let heads: Vec<HeadInfo> =
            heads_in_order(graph, &seq, &HashSet::new(), &Snoozes::default())
                .into_iter()
                .map(|issue_id| {
                    let node = graph.node(&issue_id).expect("head is cached");
                    HeadInfo {
                        issue_id,
                        identifier: node.identifier.clone(),
                        title: node.title.clone(),
                        remaining_hours: sequence::leaf_remaining_hours(
                            node,
                            estimates,
                            &HashMap::new(),
                        ),
                    }
                })
                .collect();
        SchedNode::Sequence(SeqInfo {
            root_id: root_id.to_owned(),
            heads,
            priority: sequence_priority(graph, &seq),
            deadlines: sequence_deadlines(graph, &seq),
            deadline_work: Vec::new(),
            remaining_hours: remaining_hours(
                graph,
                &seq,
                estimates,
                &HashMap::new(),
                &Snoozes::default(),
            ),
            remaining_hours_p90: remaining_hours(
                graph,
                &seq,
                estimates,
                &HashMap::new(),
                &Snoozes::default(),
            ),
            served_hours_decayed: 0.0,
            hard_set: None,
        })
    }

    /// The scheduling tree of the placed roots, before the split.
    fn tree(graph: &IssueGraph, roots: &[&str], estimates: &HashMap<String, f64>) -> SchedNode {
        SchedNode::Bucket {
            id: 0,
            name: String::new(),
            weight: 1,
            children: roots
                .iter()
                .map(|root| sequence_node(graph, root, estimates))
                .collect(),
        }
    }

    fn ids(out: &[crate::schedule::Suggestion]) -> Vec<String> {
        out.iter().map(|s| s.identifier.clone()).collect()
    }

    fn params() -> StrategyParams {
        StrategyParams {
            max_suggestions: 20,
            horizon_hours: 1000.0,
            ..StrategyParams::default()
        }
    }

    /// The graph of the scope cases: the sibling is earlier in the sequence
    /// than the carrier.
    fn carrier_and_sibling() -> IssueGraph {
        GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("first", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .priority(3)
                    .sub_issue_sort_order(1.0)
            })
            .node("carrier", "KFF-3", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .priority(3)
                    .sub_issue_sort_order(2.0)
                    .due_on(2026, 6, 10)
                    .label("Hard Deadline")
            })
            .build()
    }

    /// A carrier leaf behind an unfinished sibling: only the carrier is work
    /// for the promise, and it is served first — the sibling keeps its own
    /// place and its own urgency.
    #[test]
    fn a_carrier_leaf_behind_an_unfinished_sibling_is_served_first() {
        let graph = carrier_and_sibling();
        let est = estimates(&[("first", 6.0), ("carrier", 2.0)]);

        // Without the hard label the earlier sibling is first.
        let plain = GraphBuilder::new()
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
            })
            .build();
        let before = schedule(
            &tree(&plain, &["root"], &est),
            &params(),
            &FixedFocusHours::new(0.0),
        );
        assert_eq!(before[0].identifier, "KFF-2", "the sibling is earlier");

        let split = apply_hard_deadlines(
            &graph,
            tree(&graph, &["root"], &est),
            &est,
            &est,
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        // 10 focus hours: the 2h promise fits, so it is on track and served
        // from its own place — before the sibling's sequence.
        let out = schedule(
            &split,
            &params(),
            &FixedFocusHours::new(0.0).with(date(10), 10.0),
        );
        assert_eq!(out[0].identifier, "KFF-3", "the promise jumps ahead");
        assert!(out[0].cumulative_hours < 0.5, "it leads the plan");

        let carrier = out
            .iter()
            .find(|s| s.identifier == "KFF-3")
            .expect("served");
        assert_eq!(carrier.sequence_root_id, "hard:KFF-3");
        assert_eq!(
            carrier.urgency,
            1.0 + 3.0 * (2.0 / 10.0) / (1.0 - 2.0 / 10.0),
            "the hard deadline's urgency"
        );
        let sibling = out
            .iter()
            .find(|s| s.identifier == "KFF-2")
            .expect("served");
        assert_eq!(sibling.urgency, 1.0, "the sibling inherits nothing");
    }

    /// A promise that does not fit `safety · A` is served from the super
    /// bucket, strictly first, whatever the queue says.
    #[test]
    fn an_at_risk_carrier_is_served_from_the_super_bucket() {
        let graph = carrier_and_sibling();
        let est = estimates(&[("first", 6.0), ("carrier", 2.0)]);
        let split = apply_hard_deadlines(
            &graph,
            tree(&graph, &["root"], &est),
            &est,
            &est,
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        // One focus hour: the 2h promise cannot fit 0.7.
        let out = schedule(
            &split,
            &params(),
            &FixedFocusHours::new(0.0).with(date(10), 1.0),
        );
        assert_eq!(out[0].identifier, "KFF-3");
        assert!(
            out[0].reasons[0].starts_with("In Hard deadlines: needs 2.0h (p90)"),
            "reasons: {:?}",
            out[0].reasons
        );
        assert!(ids(&out).contains(&"KFF-2".to_owned()));
    }

    /// A carrier parent brings its whole subtree, in sequence order.
    #[test]
    fn a_carrier_parent_serves_its_subtree() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 6, 10)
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
        let est = estimates(&[("a", 3.0), ("b", 3.0)]);
        let split = apply_hard_deadlines(
            &graph,
            tree(&graph, &["root"], &est),
            &est,
            &est,
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        // 4 focus hours left and 6h of work: it cannot fit and is served first.
        let out = schedule(
            &split,
            &params(),
            &FixedFocusHours::new(0.0).with(date(10), 4.0),
        );
        assert_eq!(&ids(&out)[..2], &["KFF-3".to_owned(), "KFF-4".to_owned()]);
    }

    /// A direct blocker is served before the carrier it blocks, from the
    /// promise, and says why it is hard.
    #[test]
    fn a_direct_blocker_is_served_before_the_carrier() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 6, 10)
                    .label("Hard Deadline")
            })
            .node("blocker", "KFF-3", |n| n.mine().creator("me").started())
            .blocker("blocker", "carrier")
            .build();
        let est = estimates(&[("carrier", 2.0), ("blocker", 2.0)]);
        let split = apply_hard_deadlines(
            &graph,
            tree(&graph, &["root"], &est),
            &est,
            &est,
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        // 2 focus hours: the 4h promise cannot fit and is served first.
        let out = schedule(
            &split,
            &params(),
            &FixedFocusHours::new(0.0).with(date(10), 2.0),
        );
        assert_eq!(&ids(&out)[..2], &["KFF-3".to_owned(), "KFF-2".to_owned()]);
        assert!(
            out[0]
                .reasons
                .iter()
                .any(|reason| reason == "Hard deadline (blocks KFF-2, due Wed 10 Jun)"),
            "reasons: {:?}",
            out[0].reasons
        );
    }

    /// A blocker in Triage is served from the promise even though it is not
    /// placed.
    #[test]
    fn a_triage_blocker_is_served_from_the_promise() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 6, 10)
                    .label("Hard Deadline")
            })
            .node("blocker", "KFF-3", |n| n.mine().creator("me").started())
            .blocker("blocker", "carrier")
            .build();
        let est = estimates(&[("carrier", 2.0), ("blocker", 2.0)]);
        let split = apply_hard_deadlines(
            &graph,
            tree(&graph, &["root"], &est),
            &est,
            &est,
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        let out = schedule(
            &split,
            &params(),
            &FixedFocusHours::new(0.0).with(date(10), 2.0),
        );
        assert!(ids(&out).contains(&"KFF-3".to_owned()));
    }

    /// A `blocks` cycle terminates and both tickets are scheduled.
    #[test]
    fn a_blocks_cycle_terminates() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 6, 10)
                    .label("Hard Deadline")
            })
            .node("blocker", "KFF-3", |n| n.mine().creator("me").started())
            .blocker("blocker", "carrier")
            .blocker("carrier", "blocker")
            .build();
        let est = estimates(&[("carrier", 2.0), ("blocker", 2.0)]);
        let split = apply_hard_deadlines(
            &graph,
            tree(&graph, &["root"], &est),
            &est,
            &est,
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        let out = schedule(
            &split,
            &params(),
            &FixedFocusHours::new(0.0).with(date(10), 2.0),
        );
        assert!(ids(&out).contains(&"KFF-2".to_owned()));
        assert!(ids(&out).contains(&"KFF-3".to_owned()));
    }

    /// A blocker placed in a killed bucket is still served: it is a head of the
    /// promise, whose virtual sequence lives in the carrier's bucket — the
    /// promise wins (spec 04 §Hard deadlines are guarantees).
    #[test]
    fn a_blocker_in_a_killed_bucket_is_served() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("carrier", "KFF-2", |n| {
                n.parent("root")
                    .mine()
                    .creator("me")
                    .due_on(2026, 6, 10)
                    .label("Hard Deadline")
            })
            .node("blocker", "KFF-3", |n| n.mine().creator("me").started())
            .blocker("blocker", "carrier")
            .build();
        let est = estimates(&[("carrier", 2.0), ("blocker", 2.0)]);
        let placed = SchedNode::Bucket {
            id: 0,
            name: String::new(),
            weight: 1,
            children: vec![
                sequence_node(&graph, "root", &est),
                SchedNode::Bucket {
                    id: 9,
                    name: "Killed".to_owned(),
                    weight: 0,
                    children: vec![sequence_node(&graph, "blocker", &est)],
                },
            ],
        };

        // Its own bucket is killed: on its own the blocker is never served.
        let plain = schedule(
            &placed,
            &params(),
            &FixedFocusHours::new(0.0).with(date(10), 2.0),
        );
        assert!(!ids(&plain).contains(&"KFF-3".to_owned()));

        let split = apply_hard_deadlines(
            &graph,
            placed,
            &est,
            &est,
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        let out = schedule(
            &split,
            &params(),
            &FixedFocusHours::new(0.0).with(date(10), 2.0),
        );
        assert_eq!(&ids(&out)[..2], &["KFF-3".to_owned(), "KFF-2".to_owned()]);
    }

    /// A tree without hard deadlines comes back unchanged.
    #[test]
    fn a_tree_without_hard_deadlines_is_unchanged() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("a", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .build();
        let est = estimates(&[("a", 2.0)]);
        let before = tree(&graph, &["root"], &est);
        let after = apply_hard_deadlines(
            &graph,
            before.clone(),
            &est,
            &est,
            &HashMap::new(),
            &HashMap::new(),
            &Snoozes::default(),
        );
        assert_eq!(after, before);
    }
}
