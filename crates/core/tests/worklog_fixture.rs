//! End-to-end test over the committed JSONL fixture, exercising the whole pure
//! pipeline of `autosched_core::worklog`: parse → derive → merge → attribute →
//! format (spec 05 §1, §6).
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use autosched_core::worklog::{
    Attribution, IntervalParams, IntervalTuning, WorkEvent, derive_intervals, format_report_line,
    merge_by_ticket, worked_hours,
};
use chrono::{DateTime, Utc};
use chrono_tz::UTC;

/// Default tunables with the tickets of the fixture (spec 05 §6 rule 1).
fn params() -> IntervalParams {
    IntervalParams::new(
        IntervalTuning::default(),
        ["KFF-129", "FAH-84", "LOG-12", "OLD-7"]
            .into_iter()
            .map(str::to_string)
            .collect(),
    )
}

fn t(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn fixture_lines() -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/work-events.jsonl");
    let contents =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    contents
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn fixture_lines_all_parse() {
    let lines = fixture_lines();
    assert_eq!(lines.len(), 30, "fixture should carry ~30 realistic lines");
    for (i, line) in lines.iter().enumerate() {
        WorkEvent::from_jsonl_line(line)
            .unwrap_or_else(|e| panic!("line {} failed to parse: {e}\n{line}", i + 1));
    }
}

#[test]
fn fixture_derives_expected_intervals() {
    let events: Vec<WorkEvent> = fixture_lines()
        .iter()
        .map(|l| WorkEvent::from_jsonl_line(l).unwrap())
        .collect();

    let intervals = derive_intervals(&events, &params());
    let merged = merge_by_ticket(&intervals);

    // Only the three confident tickets survive; OLD-7 (0.4) is dropped.
    let tickets: Vec<&str> = merged.keys().map(String::as_str).collect();
    assert_eq!(tickets, vec!["FAH-84", "KFF-129", "LOG-12"]);

    assert_eq!(
        merged["KFF-129"],
        vec![
            (t("2026-10-20T09:00:00Z"), t("2026-10-20T09:35:00Z")),
            (t("2026-10-20T11:00:00Z"), t("2026-10-20T11:25:00Z")),
        ]
    );

    // Cross-session + cross-machine on FAH-84: ses_06c1 [14:03,14:35] and
    // ses_08g1 [14:20,14:45] overlap and merge; ses_05f1 is closed by `end`.
    assert_eq!(
        merged["FAH-84"],
        vec![
            (t("2026-10-20T17:00:00Z"), t("2026-10-20T17:12:00Z")),
            (t("2026-10-21T14:03:00Z"), t("2026-10-21T14:45:00Z")),
        ]
    );

    // LOG-12 proves child-session inheritance: ses_07d1 has no marker of its
    // own and inherits LOG-12 from its parent.
    assert_eq!(
        merged["LOG-12"],
        vec![
            (t("2026-10-20T09:00:00Z"), t("2026-10-20T09:25:00Z")),
            (t("2026-10-21T14:50:00Z"), t("2026-10-21T15:05:00Z")),
            (t("2026-10-21T15:30:00Z"), t("2026-10-21T15:45:00Z")),
        ]
    );
}

#[test]
fn fixture_split_lower_than_full_for_overlapping_tickets() {
    let events: Vec<WorkEvent> = fixture_lines()
        .iter()
        .map(|l| WorkEvent::from_jsonl_line(l).unwrap())
        .collect();
    let intervals = derive_intervals(&events, &params());

    let full = worked_hours(&intervals, Attribution::Full);
    let split = worked_hours(&intervals, Attribution::Split);

    // KFF-129 and LOG-12 overlap on 2026-10-20 09:00–09:25.
    assert!((full["KFF-129"] - 1.0).abs() < 1e-9);
    assert!((split["KFF-129"] - 47.5 / 60.0).abs() < 1e-9);
    assert!(split["KFF-129"] < full["KFF-129"]);
    assert!(split["LOG-12"] < full["LOG-12"]);
    assert!(!full.contains_key("OLD-7"));
}

#[test]
fn fixture_report_line_for_kff_129() {
    let events: Vec<WorkEvent> = fixture_lines()
        .iter()
        .map(|l| WorkEvent::from_jsonl_line(l).unwrap())
        .collect();
    let merged = merge_by_ticket(&derive_intervals(&events, &params()));

    let line = format_report_line("KFF-129", &merged["KFF-129"], UTC);
    assert_eq!(
        line,
        "KFF-129: worked on from [2026-10-20 09:00, 2026-10-20 09:35], \
         [2026-10-20 11:00, 2026-10-20 11:25]  (1h0m)"
    );
}
