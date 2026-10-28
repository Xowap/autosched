//! Integration tests for `autosched_core::schedule` (spec 04 §Required tests).
//!
//! The empty-root case is covered by the doctest of `autosched_core::schedule`.

use std::collections::{HashMap, HashSet};

use autosched_core::schedule::{
    FixedFocusHours, HeadInfo, SchedNode, ScheduleFocusHours, SeqInfo, StrategyParams,
    StrategyPreset, insertion_position, schedule,
};
use autosched_core::sequence::{Deadline, DeadlineWork};
use autosched_core::workhours::{WorkSchedule, available_focus_hours};
use chrono::{DateTime, NaiveDate, Utc};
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

/// The work each hard deadline of a synthetic sequence requires: the whole
/// sequence at its `p90` (spec 04 §Hard deadlines are guarantees).
fn work_of(deadlines: &[Deadline], hours_p90: f64) -> Vec<DeadlineWork> {
    deadlines
        .iter()
        .filter(|deadline| deadline.hard)
        .map(|deadline| DeadlineWork {
            date: deadline.date,
            hours: hours_p90,
            hours_p90,
            members: 1,
        })
        .collect()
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
    seq_with(
        root_id, remaining, remaining, served, priority, deadlines, heads,
    )
}

/// [`seq`] with a `p90` remaining different from the mean one.
#[allow(clippy::too_many_arguments)]
fn seq_with(
    root_id: &str,
    remaining: f64,
    remaining_p90: f64,
    served: f64,
    priority: u8,
    deadlines: Vec<Deadline>,
    heads: Vec<HeadInfo>,
) -> SchedNode {
    let deadline_work = work_of(&deadlines, remaining_p90);
    SchedNode::Sequence(SeqInfo {
        root_id: root_id.to_owned(),
        heads,
        priority,
        deadlines,
        deadline_work,
        remaining_hours: remaining,
        remaining_hours_p90: remaining_p90,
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

/// The required test of spec 04: "A nearly infeasible hard deadline gets the
/// largest share of the first rounds' hours under all presets (but killed
/// buckets stay excluded)."
///
/// The deadline is 10 000 hours of work in 10 focus hours, so it cannot fit
/// `safety · A` and the *Hard deadlines* super bucket serves it strictly first:
/// it takes the whole horizon, whatever the preset's exponents do. (Before the
/// super bucket the queue-order visit rule made this a question of quanta —
/// the ticket at the head of the queue led the list and the deadline only took
/// the largest share of the hours.)
#[test]
fn hard_deadline_gets_the_largest_share_under_every_preset() {
    // 10 000 h of work in 10 focus hours: r = 1000, so the hard urgency
    // saturates at 100 under every preset (a nearly infeasible deadline).
    let deadline_math = |root: &str, identifier: &str| {
        (
            vec![Deadline {
                date: date(10),
                hard: true,
            }],
            vec![head(root, identifier, 10_000.0)],
        )
    };
    let (deadlines, heads) = deadline_math("h", "H-1");
    let hard = seq("h", 10_000.0, 0.0, 3, deadlines, heads);
    // Competitors: a more urgent ticket without a deadline (10 · 4² under
    // "Priority first"), a quick-win-sized one and a far-away soft deadline.
    let urgent = simple_seq("u", "U-1", 10_000.0);
    let small = seq(
        "m",
        10_000.0,
        0.0,
        2,
        Vec::new(),
        vec![head("m", "M-1", 10_000.0)],
    );
    let soft = seq(
        "s",
        10_000.0,
        0.0,
        3,
        vec![Deadline {
            date: date(20),
            hard: false,
        }],
        vec![head("s", "S-1", 10_000.0)],
    );
    // The queue puts the hard deadline last, so its share comes from the
    // weights alone, never from the visit order.
    let tree = root(vec![urgent, small, soft, hard]);
    let focus = FixedFocusHours::new(0.0)
        .with(date(10), 10.0)
        .with(date(20), 100.0);

    for preset in StrategyPreset::ALL {
        let params = StrategyParams {
            max_suggestions: 25,
            horizon_hours: 1000.0,
            ..preset.params()
        };
        let out = schedule(&tree, &params, &focus);
        let hard_hours = hours_of(&out, "H-1");
        println!(
            "T23 {}: queue = {:?}, hard share = {hard_hours}h of {}h",
            preset.label(),
            ids(&out),
            out.iter().map(|s| s.slice_hours).sum::<f64>()
        );
        for other in ["U-1", "M-1", "S-1"] {
            let hours = hours_of(&out, other);
            assert!(
                hard_hours > hours,
                "preset {}: hard {hard_hours} <= {other} {hours}",
                preset.label()
            );
        }
    }
}

/// A killed bucket stays out even when its descendant carries the deadline
/// (spec 04, same test).
#[test]
fn a_killed_bucket_leaves_the_deadline_out_of_the_shares() {
    let deadline = |root: &str, identifier: &str| {
        seq(
            root,
            10_000.0,
            0.0,
            3,
            vec![Deadline {
                date: date(10),
                hard: true,
            }],
            vec![head(root, identifier, 10_000.0)],
        )
    };
    let tree = root(vec![
        simple_seq("s", "S-1", 10_000.0),
        bucket(3, "Killed", 0, vec![deadline("k", "K-1")]),
    ]);
    let params = StrategyParams {
        max_suggestions: 25,
        horizon_hours: 1000.0,
        ..StrategyParams::default()
    };
    let focus = FixedFocusHours::new(0.0).with(date(10), 5.0);
    let out = schedule(&tree, &params, &focus);
    assert!(!out.is_empty());
    assert!(
        out.iter().all(|s| s.identifier != "K-1"),
        "killed deadline leaked: {:?}",
        ids(&out)
    );
    assert!(hours_of(&out, "S-1") > 0.0);
}

/// The required test of spec 04: "Queue order: two equal sequences in a bucket,
/// the one at the lower `position` is suggested first; swapping their positions
/// swaps the order; Linear priority alone does not change the visit order."
#[test]
fn queue_order_is_the_visit_order() {
    let params = StrategyParams {
        max_suggestions: 6,
        horizon_hours: 1000.0,
        ..StrategyParams::default()
    };
    let focus = FixedFocusHours::new(0.0);
    let one_bucket = |children| root(vec![bucket(1, "B", 10, children)]);

    let in_queue_order = schedule(
        &one_bucket(vec![
            simple_seq("a", "A-1", 40.0),
            simple_seq("b", "B-1", 40.0),
        ]),
        &params,
        &focus,
    );
    assert_eq!(
        ids(&in_queue_order),
        vec!["A-1", "B-1", "A-1", "B-1", "A-1", "B-1"],
        "the head of the queue is suggested first, then they alternate"
    );

    // Swapping the two children swaps the order: the schedule is the queue.
    let swapped = schedule(
        &one_bucket(vec![
            simple_seq("b", "B-1", 40.0),
            simple_seq("a", "A-1", 40.0),
        ]),
        &params,
        &focus,
    );
    assert_eq!(
        ids(&swapped),
        vec!["B-1", "A-1", "B-1", "A-1", "B-1", "A-1"]
    );

    // Linear priority does not reorder the queue: an Urgent ticket *behind* a
    // Medium one still yields to the Medium head.
    let by_priority = schedule(
        &one_bucket(vec![
            seq("m", 40.0, 0.0, 3, Vec::new(), vec![head("m", "M-1", 40.0)]),
            seq("u", 40.0, 0.0, 1, Vec::new(), vec![head("u", "U-1", 40.0)]),
        ]),
        &params,
        &focus,
    );
    assert_eq!(
        by_priority[0].identifier,
        "M-1",
        "priority is not the queue: got {:?}",
        ids(&by_priority)
    );
    assert!(
        hours_of(&by_priority, "U-1") > hours_of(&by_priority, "M-1"),
        "the Urgent ticket still gets the larger share"
    );

    // A finished sequence leaves the rotation, so the queue moves up.
    let head_then_next = schedule(
        &one_bucket(vec![
            seq(
                "a",
                40.0,
                0.0,
                3,
                Vec::new(),
                vec![head("a1", "A-1", 0.0), head("a2", "A-2", 40.0)],
            ),
            simple_seq("b", "B-1", 40.0),
        ]),
        &params,
        &focus,
    );
    assert_eq!(
        ids(&head_then_next),
        vec!["A-2", "B-1", "A-2", "B-1", "A-2", "B-1"],
        "a sequence whose head is done starts at its next head"
    );
}

/// The required tests of spec 04 for `insertion_position` (§Placement order).
#[test]
fn insertion_positions_follow_the_priority_rule() {
    // The children of a bucket in queue order: sequence priorities, `None`
    // for a child bucket.
    let place = |siblings: &[(f64, Option<u8>)], priority: u8| {
        let position = insertion_position(siblings, priority);
        let mut all: Vec<(f64, Option<u8>)> = siblings.to_vec();
        all.push((position, Some(priority)));
        all.sort_by(|left, right| left.0.total_cmp(&right.0));
        all.into_iter()
            .map(|(_, priority)| priority)
            .collect::<Vec<_>>()
    };

    // Urgent into [High, Medium] → first.
    assert_eq!(
        place(&[(1.0, Some(2)), (2.0, Some(3))], 1),
        vec![Some(1), Some(2), Some(3)]
    );
    // Medium into [Urgent, Medium, Low] → after the existing Medium.
    assert_eq!(
        place(&[(1.0, Some(1)), (2.0, Some(3)), (3.0, Some(4))], 3),
        vec![Some(1), Some(3), Some(3), Some(4)]
    );
    // None → last.
    assert_eq!(
        place(&[(1.0, Some(1)), (2.0, Some(3))], 0),
        vec![Some(1), Some(3), Some(0)]
    );
    // Empty → append.
    assert_eq!(insertion_position(&[], 3), 1.0);
    // Child buckets are ignored by the comparison.
    assert_eq!(
        place(&[(1.0, Some(2)), (2.0, None), (3.0, Some(4))], 1),
        vec![Some(1), Some(2), None, Some(4)]
    );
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
        deadline_work: Vec::new(),
        remaining_hours: 5.0,
        remaining_hours_p90: 5.0,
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
// hard deadlines are guarantees (spec 04)
// ---------------------------------------------------------------------------

/// A [`seq`] whose hard deadline requires `work` (spec 04 §Hard deadlines are
/// guarantees), as a sequence of sub-issues does.
fn required_seq(
    root_id: &str,
    priority: u8,
    work: DeadlineWork,
    heads: Vec<HeadInfo>,
) -> SchedNode {
    let remaining: f64 = heads.iter().map(|head| head.remaining_hours).sum();
    SchedNode::Sequence(SeqInfo {
        root_id: root_id.to_owned(),
        heads,
        priority,
        deadlines: vec![Deadline {
            date: work.date,
            hard: true,
        }],
        deadline_work: vec![work],
        remaining_hours: remaining,
        remaining_hours_p90: work.hours_p90,
        served_hours_decayed: 0.0,
    })
}

fn instant(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339)
        .expect("a valid RFC 3339 instant")
        .with_timezone(&Utc)
}

/// The user's real case (T34): `Internal(30) › Cybersec Crisis(10)` holds
/// `REMY-454` (High, hard deadline Friday 30 October, 0.86 h mean / 2.9 h p90)
/// next to the 100-weighted Niji Merger bucket and the rest of the tree, with
/// the working week of the app (09:00–18:00, half of it in meetings).
///
/// The normal plan ranks it far down, so the *Hard deadlines* super bucket
/// serves it first, and the promise — 2.9 h inside `0.7 · A` — is kept.
#[test]
fn the_remy_454_fixture_is_served_first_from_the_super_bucket() {
    let now = instant("2026-10-28T10:30:00+01:00");
    let week = WorkSchedule {
        meeting_fraction: 0.5,
        ..WorkSchedule::default()
    };
    let focus = ScheduleFocusHours::new(now, &week);
    let deadline = NaiveDate::from_ymd_opt(2026, 10, 30).expect("valid date");
    let available = available_focus_hours(now, deadline, &week);
    assert_eq!(
        available, 12.75,
        "Wednesday 10:30 → Friday 18:00, half of it in meetings"
    );

    let niji = (1..=4)
        .map(|index| simple_seq(&format!("niji{index}"), &format!("REMY-46{index}"), 8.0))
        .collect();
    // The queue of `Internal` is the user's: the 100-weighted Niji Merger
    // bucket and the rest of the work come first, and `Cybersec Crisis` — with
    // REMY-454 — last. That is what dilutes it to a few percent of the plan and
    // puts its completion far past Friday.
    let tree = root(vec![bucket(
        1,
        "Internal",
        30,
        vec![
            bucket(3, "Niji Merger", 100, niji),
            simple_seq("ai-transition", "REMY-500", 12.0),
            simple_seq("kerfufoo", "REMY-600", 8.0),
            bucket(
                4,
                "Billable",
                10,
                vec![
                    simple_seq("avv", "REMY-700", 10.0),
                    simple_seq("partnerships", "REMY-800", 10.0),
                ],
            ),
            bucket(
                2,
                "Cybersec Crisis",
                10,
                vec![seq_with(
                    "remy454",
                    0.86,
                    2.9,
                    0.0,
                    2,
                    vec![Deadline {
                        date: deadline,
                        hard: true,
                    }],
                    vec![head("remy454", "REMY-454", 0.86)],
                )],
            ),
        ],
    )]);

    let params = StrategyParams::default();
    let out = schedule(&tree, &params, &focus);
    println!("T34 fixture plan: {:?}", ids(&out));

    let first = &out[0];
    assert_eq!(
        first.identifier, "REMY-454",
        "the super bucket is served strictly first"
    );
    assert!(
        first.reasons[0].starts_with(
            "In Hard deadlines: needs 2.9h (p90) of 12.8 focus hours left — the normal plan completes it at"
        ),
        "reasons: {:?}",
        first.reasons
    );
    assert_eq!(
        first.deadline_math[0].remaining_hours, 2.9,
        "a hard deadline is weighed with the p90"
    );
    let limit = params.safety * available;
    assert!(
        first.cumulative_hours + first.slice_hours <= limit,
        "REMY-454 completes at +{}h, after the {limit}h its deadline leaves",
        first.cumulative_hours + first.slice_hours
    );
    assert!(
        first.urgency >= params.hard_floor_urgency,
        "two working days before the deadline the urgency is floored: {}",
        first.urgency
    );
    // The super bucket holds the ticket, not the plan: the rest of the tree
    // follows in its own queue order.
    assert!(out.iter().any(|s| s.identifier == "REMY-461"));
}

/// A parent whose sub-issues are each small but whose sum does not fit is
/// promoted: the work of a deadline is summed over every unfinished member it
/// requires (spec 04 §Hard deadlines are guarantees).
#[test]
fn a_parent_whose_sub_issues_do_not_fit_together_is_promoted() {
    // 7 focus hours may be used; the three sub-issues need 9 together.
    let focus = FixedFocusHours::new(0.0).with(date(10), 10.0);
    let parent = required_seq(
        "parent",
        2,
        DeadlineWork {
            date: date(10),
            hours: 9.0,
            hours_p90: 9.0,
            members: 3,
        },
        vec![
            head("sub1", "SUB-1", 3.0),
            head("sub2", "SUB-2", 3.0),
            head("sub3", "SUB-3", 3.0),
        ],
    );
    // The queue puts 20h of other work first: each sub-issue would fit, their
    // sum never does.
    let tree = root(vec![simple_seq("other", "OTHER-1", 20.0), parent]);

    let params = StrategyParams::default();
    let out = schedule(&tree, &params, &focus);
    assert_eq!(ids(&out)[0], "SUB-1", "plan: {:?}", ids(&out));
    assert!(
        out[0].reasons[0]
            == "In Hard deadlines: needs 9.0h (3 sub-issues, p90) of 10.0 focus hours left — more than the 7.0h its deadline may take",
        "reasons: {:?}",
        out[0].reasons
    );
}

/// A hard deadline the normal plan meets stays where the queue put it, with its
/// own weight (spec 04 §Hard deadlines are guarantees).
#[test]
fn an_on_track_hard_deadline_stays_in_its_bucket() {
    // 70 focus hours may be used; the work needs 4, and the plan completes it
    // at +10h.
    let focus = FixedFocusHours::new(0.0).with(date(10), 100.0);
    let tree = root(vec![
        simple_seq("first", "FIRST-1", 6.0),
        seq(
            "hard",
            4.0,
            0.0,
            2,
            vec![Deadline {
                date: date(10),
                hard: true,
            }],
            vec![head("hard", "HARD-1", 4.0)],
        ),
    ]);

    let out = schedule(&tree, &StrategyParams::default(), &focus);
    assert_eq!(
        ids(&out)[0],
        "FIRST-1",
        "the queue order is untouched: {:?}",
        ids(&out)
    );
    assert!(
        out.iter().all(|suggestion| !suggestion
            .reasons
            .iter()
            .any(|reason| reason.starts_with("In Hard deadlines"))),
        "nothing is promoted"
    );
    assert!(ids(&out).contains(&"HARD-1".to_owned()));
}

/// Inside the super bucket the earliest deadline goes first, and its work is
/// served before the first packet of the later one (spec 04 §Hard deadlines are
/// guarantees).
#[test]
fn the_super_bucket_serves_the_earliest_deadline_first() {
    // Both sequences are far too big for the focus hours left before their own
    // deadline; the heavier, later one leads the queue.
    let focus = FixedFocusHours::new(0.0)
        .with(date(10), 10.0)
        .with(date(12), 6.0);
    let tree = root(vec![
        bucket(
            1,
            "Heavy",
            200,
            vec![seq(
                "later",
                20.0,
                0.0,
                1,
                vec![Deadline {
                    date: date(12),
                    hard: true,
                }],
                vec![head("later", "LATER-1", 20.0)],
            )],
        ),
        seq(
            "sooner",
            20.0,
            0.0,
            3,
            vec![Deadline {
                date: date(10),
                hard: true,
            }],
            vec![head("sooner", "SOONER-1", 20.0)],
        ),
    ]);

    let out = schedule(&tree, &StrategyParams::default(), &focus);
    assert_eq!(ids(&out)[0], "SOONER-1", "plan: {:?}", ids(&out));
    let later = out
        .iter()
        .position(|suggestion| suggestion.identifier == "LATER-1")
        .expect("the later deadline is served too");
    let sooner = out
        .iter()
        .rposition(|suggestion| suggestion.identifier == "SOONER-1")
        .expect("the earlier deadline is served");
    assert!(
        sooner < later,
        "the earlier deadline's work is served first ({sooner} < {later})"
    );
}

/// The super bucket spends the *owning* bucket's share: a packet served there
/// is charged to the surplus counters of the ticket's regular bucket chain, so
/// the siblings catch up over the horizon (spec 04 §Hard deadlines are
/// guarantees).
#[test]
fn a_promoted_packet_is_charged_to_its_regular_bucket_chain() {
    // `A` (weight 30) owns an infeasible hard deadline: its 30 hours are served
    // from the super bucket. `B` (weight 10) has all the rest of the horizon to
    // itself. The 3:1 of the bucket weights still holds — 30 hours for A, 10 for
    // B — because A's bucket paid for the work it got first.
    let focus = FixedFocusHours::new(0.0).with(date(10), 5.0);
    let tree = root(vec![
        bucket(
            1,
            "A",
            30,
            vec![
                seq(
                    "deadline",
                    30.0,
                    0.0,
                    3,
                    vec![Deadline {
                        date: date(10),
                        hard: true,
                    }],
                    vec![head("deadline", "A-1", 30.0)],
                ),
                simple_seq("after", "A-2", 5_000.0),
            ],
        ),
        bucket(2, "B", 10, vec![simple_seq("sibling", "B-1", 5_000.0)]),
    ]);
    let params = StrategyParams {
        max_suggestions: 200,
        horizon_hours: 200.0,
        ..StrategyParams::default()
    };

    let out = schedule(&tree, &params, &focus);
    let hours_in = |bucket_name: &str| {
        out.iter()
            .filter(|suggestion| suggestion.bucket_path == vec![bucket_name.to_owned()])
            .map(|suggestion| suggestion.slice_hours)
            .sum::<f64>()
    };
    let (a, b) = (hours_in("A"), hours_in("B"));
    println!(
        "T34 charged chain: A = {a:.1}h, B = {b:.1}h over {:.0}h",
        a + b
    );
    assert_eq!(out[0].identifier, "A-1", "the promise goes first");
    let ratio = a / b;
    println!("T34 charged chain ratio = {ratio:.4}");
    assert!(
        (ratio - 3.0).abs() <= 0.3,
        "A and B still share the horizon 3:1, super bucket included: {a}h vs {b}h"
    );
}

/// A hard deadline the plan never reaches is served first all the same when its
/// work does not fit `safety · A`: the promise cannot be kept wherever it lands
/// (spec 04 §Hard deadlines are guarantees).
#[test]
fn a_hard_deadline_the_plan_never_reaches_is_promoted() {
    // Five packets of other work fill the whole plan (the horizon stops it
    // there), and the hard deadline is last in the queue.
    let focus = FixedFocusHours::new(0.0).with(date(10), 10.0);
    let tree = root(vec![
        simple_seq("other", "OTHER-1", 100.0),
        seq(
            "hard",
            9.0,
            0.0,
            3,
            vec![Deadline {
                date: date(10),
                hard: true,
            }],
            vec![head("hard", "HARD-1", 9.0)],
        ),
    ]);
    let params = StrategyParams {
        max_suggestions: 5,
        horizon_hours: 1_000.0,
        ..StrategyParams::default()
    };

    let out = schedule(&tree, &params, &focus);
    assert_eq!(ids(&out)[0], "HARD-1", "plan: {:?}", ids(&out));
    assert!(
        out[0].reasons[0]
            .starts_with("In Hard deadlines: needs 9.0h (p90) of 10.0 focus hours left"),
        "reasons: {:?}",
        out[0].reasons
    );
    assert!(
        out[0].reasons[0].contains("more than the 7.0h its deadline may take"),
        "reasons: {:?}",
        out[0].reasons
    );
}

/// A soft deadline is not a promise: the sequence keeps its place and says it
/// would miss it (spec 04 §Hard deadlines are guarantees).
#[test]
fn a_soft_deadline_the_plan_misses_is_flagged_at_risk() {
    let focus = FixedFocusHours::new(0.0).with(date(10), 2.0);
    let tree = root(vec![
        simple_seq("first", "FIRST-1", 20.0),
        seq(
            "soft",
            20.0,
            0.0,
            3,
            vec![Deadline {
                date: date(10),
                hard: false,
            }],
            vec![head("soft", "SOFT-1", 20.0)],
        ),
    ]);

    let out = schedule(&tree, &StrategyParams::default(), &focus);
    let soft = out
        .iter()
        .find(|suggestion| suggestion.identifier == "SOFT-1")
        .expect("the soft-deadline sequence is scheduled");
    assert_eq!(
        soft.reasons[0],
        "Soft deadline at risk: would finish after it — needs 20.0h, 2.0 focus hours left"
    );
    assert!(
        out.iter().all(|suggestion| !suggestion
            .reasons
            .iter()
            .any(|reason| reason.starts_with("In Hard deadlines"))),
        "a soft deadline is never promoted"
    );
    assert_eq!(
        ids(&out)[0],
        "FIRST-1",
        "and nothing is moved: {:?}",
        ids(&out)
    );
}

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
            let deadlines: Vec<Deadline> = deadlines
                .iter()
                .map(|(day, hard)| Deadline {
                    date: date(*day),
                    hard: *hard,
                })
                .collect();
            let deadline_work = work_of(&deadlines, *remaining);
            SchedNode::Sequence(SeqInfo {
                root_id,
                heads,
                priority: *priority,
                deadlines,
                deadline_work,
                remaining_hours: *remaining,
                remaining_hours_p90: *remaining,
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
