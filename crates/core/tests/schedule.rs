//! Integration tests for `autosched_core::schedule` (spec 04 §Required tests).

use std::collections::{HashMap, HashSet};

use autosched_core::schedule::weights;
use autosched_core::schedule::{
    Deadline, FixedFocusHours, HeadInfo, SchedNode, SeqInfo, StrategyParams, StrategyPreset,
    schedule,
};
use chrono::NaiveDate;
use pretty_assertions::assert_eq;
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn date(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 6, day).expect("valid date")
}

fn head(issue_id: &str, identifier: &str, remaining: f64) -> HeadInfo {
    HeadInfo {
        issue_id: issue_id.to_owned(),
        identifier: identifier.to_owned(),
        title: format!("{identifier} title"),
        remaining_hours: remaining,
    }
}

#[allow(clippy::too_many_arguments)]
fn seq(
    root_id: &str,
    remaining: f64,
    served: f64,
    priority: u8,
    deadlines: Vec<Deadline>,
    heads: Vec<HeadInfo>,
) -> SchedNode {
    SchedNode::Sequence(SeqInfo {
        root_id: root_id.to_owned(),
        heads,
        priority,
        deadlines,
        remaining_hours: remaining,
        served_hours_decayed: served,
    })
}

fn simple_seq(root_id: &str, identifier: &str, remaining: f64) -> SchedNode {
    seq(
        root_id,
        remaining,
        0.0,
        3,
        Vec::new(),
        vec![head(root_id, identifier, remaining)],
    )
}

fn bucket(id: i64, name: &str, weight: u32, children: Vec<SchedNode>) -> SchedNode {
    SchedNode::Bucket {
        id,
        name: name.to_owned(),
        weight,
        children,
    }
}

/// Wrap children in an explicit (implicit-weight) root bucket.
fn root(children: Vec<SchedNode>) -> SchedNode {
    bucket(0, "", 1, children)
}

fn ids(out: &[autosched_core::schedule::Suggestion]) -> Vec<String> {
    out.iter().map(|s| s.identifier.clone()).collect()
}

fn hours_of(out: &[autosched_core::schedule::Suggestion], identifier: &str) -> f64 {
    out.iter()
        .filter(|s| s.identifier == identifier)
        .map(|s| s.slice_hours)
        .sum()
}

// ---------------------------------------------------------------------------
// weights
// ---------------------------------------------------------------------------

#[test]
fn priority_factor_matches_spec() {
    assert_eq!(weights::priority_factor(1), 4.0);
    assert_eq!(weights::priority_factor(2), 2.0);
    assert_eq!(weights::priority_factor(3), 1.0);
    assert_eq!(weights::priority_factor(4), 0.6);
    assert_eq!(weights::priority_factor(0), 0.8);
}

#[test]
fn urgency_cases() {
    let params = StrategyParams::default();
    let focus = FixedFocusHours::new(10.0).with(date(1), 0.0);

    // No deadline -> urgency 1.
    assert_eq!(weights::sequence_urgency(&[], 5.0, &focus, &params), 1.0);
    // Soft, not past: min(1 + 2*r^2, 10).
    let soft = Deadline {
        date: date(10),
        hard: false,
    };
    let u = weights::deadline_urgency(soft, 5.0, &focus, &params);
    assert!((u - 1.5).abs() < 1e-9, "soft urgency {u}");
    // Soft, past -> 10.
    let soft_past = Deadline {
        date: date(1),
        hard: false,
    };
    assert_eq!(
        weights::deadline_urgency(soft_past, 5.0, &focus, &params),
        10.0
    );
    // Hard, near infeasible (r >= 0.95) -> 100.
    let hard = Deadline {
        date: date(10),
        hard: true,
    };
    assert_eq!(
        weights::deadline_urgency(hard, 20.0, &focus, &params),
        100.0
    );
    // Hard, feasible.
    let u = weights::deadline_urgency(hard, 2.0, &focus, &params);
    assert!(
        (u - (1.0 + 3.0 * 0.2 / 0.8)).abs() < 1e-9,
        "hard urgency {u}"
    );
    // Sequence urgency is the max over its deadlines.
    let u = weights::sequence_urgency(&[soft, hard], 2.0, &focus, &params);
    assert!((u - 1.75).abs() < 1e-9, "seq urgency {u}");
}

#[test]
fn sequence_weight_equal_footing() {
    let params = StrategyParams::default();
    // medium, deadline-free => 10 (equal to a default bucket).
    assert_eq!(weights::sequence_weight(3, 1.0, 5.0, &params), 10.0);
    // Urgent priority with alpha=1: 10 * 4 = 40.
    assert_eq!(weights::sequence_weight(1, 1.0, 5.0, &params), 40.0);
}

#[test]
fn presets_are_detected() {
    for preset in StrategyPreset::ALL {
        assert_eq!(StrategyPreset::detect(&preset.params()), Some(preset));
    }
    let custom = StrategyParams {
        alpha: 1.23,
        ..StrategyParams::default()
    };
    assert_eq!(StrategyPreset::detect(&custom), None);
}

#[test]
fn preset_table_values() {
    let quick = StrategyPreset::QuickWins.params();
    assert_eq!(quick.max_slice_hours, 1.5);
    assert_eq!(quick.delta, 1.0);
    assert_eq!(quick.gamma, 0.5);
    let overlooked = StrategyPreset::OverlookedFirst.params();
    assert_eq!(overlooked.max_slice_hours, 2.0);
    assert_eq!(overlooked.half_life_days, 14.0);
    assert_eq!(overlooked.lookback_days, 60.0);
    assert_eq!(overlooked.gamma, 3.0);
    let deadline = StrategyPreset::DeadlineFirst.params();
    assert_eq!(deadline.beta, 2.0);
    assert_eq!(deadline.rho, 1.0);
}

// ---------------------------------------------------------------------------
// required tests (spec 04)
// ---------------------------------------------------------------------------

#[test]
fn two_equal_sequences_alternate() {
    let tree = root(vec![
        simple_seq("a", "A-1", 100.0),
        simple_seq("b", "B-1", 100.0),
    ]);
    let params = StrategyParams {
        max_suggestions: 6,
        horizon_hours: 1000.0,
        ..StrategyParams::default()
    };
    let focus = FixedFocusHours::new(0.0);
    let out = schedule(&tree, &params, &focus);
    assert_eq!(ids(&out), vec!["A-1", "B-1", "A-1", "B-1", "A-1", "B-1"]);
}

#[test]
fn bucket_weights_give_three_to_one_ratio() {
    let tree = root(vec![
        bucket(1, "A", 30, vec![simple_seq("a", "A-1", 100_000.0)]),
        bucket(2, "B", 10, vec![simple_seq("b", "B-1", 100_000.0)]),
    ]);
    let params = StrategyParams {
        max_suggestions: 100_000,
        horizon_hours: 3_000.0,
        ..StrategyParams::default()
    };
    let focus = FixedFocusHours::new(0.0);
    let out = schedule(&tree, &params, &focus);

    let a: f64 = out
        .iter()
        .filter(|s| s.bucket_path == vec!["A".to_owned()])
        .map(|s| s.slice_hours)
        .sum();
    let b: f64 = out
        .iter()
        .filter(|s| s.bucket_path == vec!["B".to_owned()])
        .map(|s| s.slice_hours)
        .sum();
    let ratio = a / b;
    println!(
        "T03 measured bucket weight 30:10 ratio over {:.0}h simulated = {ratio:.4} (A={a:.1}h, B={b:.1}h, packets={})",
        a + b,
        out.len()
    );
    assert!(
        (ratio - 3.0).abs() <= 0.3,
        "ratio {ratio} (A={a}, B={b}) not within 10% of 3.0"
    );
}

#[test]
fn killed_bucket_never_appears() {
    let tree = root(vec![
        simple_seq("a", "A-1", 100.0),
        bucket(
            1,
            "Killed",
            0,
            vec![bucket(2, "Deep", 10, vec![simple_seq("k", "K-1", 100.0)])],
        ),
    ]);
    let params = StrategyParams {
        max_suggestions: 25,
        horizon_hours: 1000.0,
        ..StrategyParams::default()
    };
    let focus = FixedFocusHours::new(0.0);
    let out = schedule(&tree, &params, &focus);
    assert!(!out.is_empty());
    assert!(
        out.iter().all(|s| s.identifier.starts_with("A-")),
        "killed descendant leaked: {:?}",
        ids(&out)
    );
}

#[test]
fn hard_deadline_dominates_under_every_preset() {
    for preset in StrategyPreset::ALL {
        let params = StrategyParams {
            max_suggestions: 25,
            horizon_hours: 1000.0,
            ..preset.params()
        };
        let focus = FixedFocusHours::new(0.0).with(date(10), 5.0);
        let soft = simple_seq("s", "S-1", 10_000.0);
        let hard = seq(
            "h",
            10_000.0,
            0.0,
            3,
            vec![Deadline {
                date: date(10),
                hard: true,
            }],
            vec![head("h", "H-1", 10_000.0)],
        );
        let killed = bucket(
            3,
            "Killed",
            0,
            vec![seq(
                "k",
                10_000.0,
                0.0,
                3,
                vec![Deadline {
                    date: date(10),
                    hard: true,
                }],
                vec![head("k", "K-1", 10_000.0)],
            )],
        );
        let tree = root(vec![soft, hard, killed]);
        let out = schedule(&tree, &params, &focus);

        let hard_hours = hours_of(&out, "H-1");
        let soft_hours = hours_of(&out, "S-1");
        assert!(
            hard_hours > soft_hours * 2.0,
            "preset {}: hard {hard_hours} vs soft {soft_hours}",
            preset.label()
        );
        let first_hard = out.iter().position(|s| s.identifier == "H-1");
        assert!(
            first_hard.is_some_and(|i| i < 3),
            "preset {}: hard not near the top: {:?}",
            preset.label(),
            ids(&out)
        );
        assert!(
            out.iter().all(|s| s.identifier != "K-1"),
            "preset {}: killed deadline leaked",
            preset.label()
        );
    }
}

#[test]
fn overlooked_sequence_goes_first() {
    let tree = root(vec![
        seq(
            "o",
            100.0,
            0.0,
            3,
            Vec::new(),
            vec![head("o", "O-1", 100.0)],
        ),
        seq(
            "s",
            100.0,
            10.0,
            3,
            Vec::new(),
            vec![head("s", "S-1", 100.0)],
        ),
    ]);
    let params = StrategyParams {
        max_suggestions: 6,
        horizon_hours: 1000.0,
        ..StrategyParams::default()
    };
    let focus = FixedFocusHours::new(0.0);
    let out = schedule(&tree, &params, &focus);
    assert_eq!(out[0].identifier, "O-1");
    assert!(
        out[0].initial_surplus < 0.0,
        "overlooked sequence should carry a negative initial surplus"
    );
    assert!(out[0].reasons.iter().any(|r| r.starts_with("Overlooked")));
}

#[test]
fn sequence_advances_to_next_head() {
    let tree = root(vec![seq(
        "h",
        6.0,
        0.0,
        3,
        Vec::new(),
        vec![head("h1", "H-1", 1.0), head("h2", "H-2", 5.0)],
    )]);
    let params = StrategyParams {
        max_suggestions: 5,
        horizon_hours: 100.0,
        ..StrategyParams::default()
    };
    let focus = FixedFocusHours::new(0.0);
    let out = schedule(&tree, &params, &focus);
    assert_eq!(ids(&out), vec!["H-1", "H-2", "H-2"]);
    assert_eq!(out[0].slice_hours, 1.0);
    assert_eq!(out[1].slice_hours, 3.0);
    assert_eq!(out[1].rank, 2);
    assert_eq!(out[1].cumulative_hours, 1.0);
}

#[test]
fn reasons_are_human_readable() {
    let tree = root(vec![
        seq(
            "o",
            100.0,
            0.0,
            1,
            vec![Deadline {
                date: date(10),
                hard: false,
            }],
            vec![head("o", "O-1", 100.0)],
        ),
        seq(
            "s",
            100.0,
            10.0,
            3,
            Vec::new(),
            vec![head("s", "S-1", 100.0)],
        ),
    ]);
    let params = StrategyParams {
        max_suggestions: 3,
        horizon_hours: 1000.0,
        ..StrategyParams::default()
    };
    let focus = FixedFocusHours::new(0.0).with(date(10), 20.0);
    let out = schedule(&tree, &params, &focus);
    let first = &out[0];
    assert_eq!(first.identifier, "O-1");
    assert!(
        first
            .reasons
            .iter()
            .any(|r| r == "Soft deadline in 20.0 focus hours (needs 100h)"),
        "reasons: {:?}",
        first.reasons
    );
    assert!(
        first.reasons.iter().any(|r| r.starts_with("Overlooked:")),
        "reasons: {:?}",
        first.reasons
    );
    assert!(first.reasons.iter().any(|r| r == "Priority: Urgent"));
}

#[test]
fn determinism() {
    let tree = root(vec![
        bucket(1, "A", 30, vec![simple_seq("a", "A-1", 50.0)]),
        bucket(2, "B", 10, vec![simple_seq("b", "B-1", 50.0)]),
        simple_seq("c", "C-1", 20.0),
    ]);
    let params = StrategyParams::default();
    let focus = FixedFocusHours::new(5.0);
    let first = schedule(&tree, &params, &focus);
    let second = schedule(&tree, &params, &focus);
    assert_eq!(first, second);
    assert!(!first.is_empty());
}

#[test]
fn empty_tree_yields_nothing() {
    let tree = root(vec![]);
    let out = schedule(
        &tree,
        &StrategyParams::default(),
        &FixedFocusHours::new(0.0),
    );
    assert!(out.is_empty());
}

#[test]
fn bucket_path_is_names_from_top_down() {
    let tree = root(vec![bucket(
        1,
        "Clients",
        10,
        vec![bucket(
            2,
            "Primagaz",
            10,
            vec![simple_seq("p", "P-1", 20.0)],
        )],
    )]);
    let out = schedule(
        &tree,
        &StrategyParams::default(),
        &FixedFocusHours::new(0.0),
    );
    assert_eq!(out[0].bucket_path, vec!["Clients", "Primagaz"]);
}

#[test]
fn root_sequence_is_wrapped_in_implicit_bucket() {
    let tree = SchedNode::Sequence(SeqInfo {
        root_id: "solo".to_owned(),
        heads: vec![head("solo", "SOLO-1", 5.0)],
        priority: 2,
        deadlines: Vec::new(),
        remaining_hours: 5.0,
        served_hours_decayed: 0.0,
    });
    let out = schedule(
        &tree,
        &StrategyParams::default(),
        &FixedFocusHours::new(0.0),
    );
    assert_eq!(out[0].identifier, "SOLO-1");
    assert!(out[0].bucket_path.is_empty());
}

// ---------------------------------------------------------------------------
// proptest
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum GenNode {
    Bucket {
        weight: u32,
        children: Vec<GenNode>,
    },
    Seq {
        priority: u8,
        remaining: f64,
        served: f64,
        heads: Vec<f64>,
        deadlines: Vec<(u32, bool)>,
    },
}

fn arb_gen(depth: u32) -> BoxedStrategy<GenNode> {
    let seq = (
        0u8..5,
        0.0f64..20.0,
        0.0f64..30.0,
        prop::collection::vec(0.0f64..8.0, 1..4),
        prop::collection::vec((1u32..28, any::<bool>()), 0..3),
    )
        .prop_map(
            |(priority, remaining, served, heads, deadlines)| GenNode::Seq {
                priority,
                remaining,
                served,
                heads,
                deadlines,
            },
        );
    if depth == 0 {
        return seq.boxed();
    }
    prop_oneof![
        seq.boxed(),
        (0u32..40, prop::collection::vec(arb_gen(depth - 1), 0..4))
            .prop_map(|(weight, children)| GenNode::Bucket { weight, children }),
    ]
    .boxed()
}

fn materialize(node: &GenNode, counter: &mut usize) -> SchedNode {
    match node {
        GenNode::Seq {
            priority,
            remaining,
            served,
            heads,
            deadlines,
        } => {
            let n = *counter;
            *counter += 1;
            let root_id = format!("seq-{n}");
            let heads = heads
                .iter()
                .enumerate()
                .map(|(i, rem)| HeadInfo {
                    issue_id: format!("seq-{n}-h{i}"),
                    identifier: format!("S{n}H{i}"),
                    title: format!("t{n}.{i}"),
                    remaining_hours: *rem,
                })
                .collect();
            let deadlines = deadlines
                .iter()
                .map(|(day, hard)| Deadline {
                    date: date(*day),
                    hard: *hard,
                })
                .collect();
            SchedNode::Sequence(SeqInfo {
                root_id,
                heads,
                priority: *priority,
                deadlines,
                remaining_hours: *remaining,
                served_hours_decayed: *served,
            })
        }
        GenNode::Bucket { weight, children } => {
            let id = *counter as i64;
            *counter += 1;
            SchedNode::Bucket {
                id,
                name: format!("B{id}"),
                weight: *weight,
                children: children
                    .iter()
                    .map(|child| materialize(child, counter))
                    .collect(),
            }
        }
    }
}

fn collect(
    node: &SchedNode,
    killed: bool,
    heads_by_root: &mut HashMap<String, Vec<String>>,
    killed_heads: &mut HashSet<String>,
) {
    match node {
        SchedNode::Bucket {
            weight, children, ..
        } => {
            let killed = killed || *weight == 0;
            for child in children {
                collect(child, killed, heads_by_root, killed_heads);
            }
        }
        SchedNode::Sequence(info) => {
            let head_ids: Vec<String> = info.heads.iter().map(|h| h.issue_id.clone()).collect();
            heads_by_root.insert(info.root_id.clone(), head_ids.clone());
            if killed {
                for id in head_ids {
                    killed_heads.insert(id);
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, ..ProptestConfig::default() })]

    #[test]
    fn prop_suggestions_are_heads_of_active_sequences(tree_gen in arb_gen(3)) {
        let mut counter = 0usize;
        let node = materialize(&tree_gen, &mut counter);
        let tree = root(vec![node]);

        let params = StrategyParams {
            max_suggestions: 12,
            horizon_hours: 48.0,
            ..StrategyParams::default()
        };
        let focus = FixedFocusHours::new(3.0)
            .with(date(1), 0.0)
            .with(date(2), 40.0);

        let once = schedule(&tree, &params, &focus);
        let twice = schedule(&tree, &params, &focus);
        prop_assert_eq!(&once, &twice);

        let mut heads_by_root = HashMap::new();
        let mut killed_heads = HashSet::new();
        collect(&tree, false, &mut heads_by_root, &mut killed_heads);

        prop_assert!(once.len() <= params.max_suggestions);

        let mut running = 0.0;
        for (i, s) in once.iter().enumerate() {
            prop_assert_eq!(s.rank, i + 1);
            prop_assert!(s.slice_hours > 0.0);
            prop_assert!(s.slice_hours <= params.max_slice_hours + 1e-9);
            prop_assert!((s.cumulative_hours - running).abs() < 1e-6);
            prop_assert!(s.weight > 0.0);
            prop_assert!(s.priority_factor > 0.0);
            prop_assert!(s.urgency >= 1.0);

            // Never a killed bucket's descendant.
            prop_assert!(!killed_heads.contains(&s.issue_id));

            // Always a head of an active (built) sequence.
            let known_heads = heads_by_root.get(&s.sequence_root_id);
            prop_assert!(known_heads.is_some(), "unknown sequence root");
            prop_assert!(
                known_heads.is_some_and(|h| h.contains(&s.issue_id)),
                "issue is not a head of its sequence"
            );

            running += s.slice_hours;
        }
        prop_assert!(running <= params.horizon_hours + params.max_slice_hours + 1e-6);
    }
}
