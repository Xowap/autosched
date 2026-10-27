//! Human-readable explanations attached to each [`Suggestion`](super::Suggestion)
//! (spec 04 §Output).
//!
//! Reasons are deterministic and stable for a given simulation state; they are
//! meant to be shown as reason tags in the Scheduling tab.

use crate::schedule::params::StrategyParams;
use crate::schedule::types::FocusHours;
use crate::schedule::weights;
use crate::sequence::Deadline;

/// Everything needed to explain one emitted packet.
pub(crate) struct ReasonContext<'a> {
    pub params: &'a StrategyParams,
    pub focus: &'a dyn FocusHours,
    pub priority: u8,
    pub deadlines: &'a [Deadline],
    pub remaining: f64,
    pub head_remaining: f64,
    pub served: f64,
    pub fair: f64,
    pub initial_surplus: f64,
}

fn priority_label(priority: u8) -> Option<&'static str> {
    match priority {
        1 => Some("Urgent"),
        2 => Some("High"),
        3 => Some("Medium"),
        4 => Some("Low"),
        _ => None,
    }
}

/// Build the ordered list of reasons for one suggestion.
pub(crate) fn build(ctx: &ReasonContext<'_>) -> Vec<String> {
    let mut reasons = Vec::new();

    // Deadline, if any: explain the most urgent deadline.
    if let Some(deadline) = most_urgent_deadline(ctx) {
        let available = ctx.focus.available_focus_hours(deadline.date).max(0.0);
        let r = ctx.remaining / available.max(0.1);
        reasons.push(deadline_reason(deadline, available, r, ctx.remaining));
    }

    // Overlooked: negative initial surplus means the sequence was under-served.
    if ctx.initial_surplus < -1e-9 {
        reasons.push(format!(
            "Overlooked: {:.1}h in {:.0}d vs {:.1}h fair share",
            ctx.served, ctx.params.half_life_days, ctx.fair
        ));
    }

    if let Some(label) = priority_label(ctx.priority) {
        reasons.push(format!("Priority: {label}"));
    }

    if ctx.params.delta > 0.0 {
        reasons.push(format!("Quick win: {:.1}h head", ctx.head_remaining));
    }

    reasons
}

fn most_urgent_deadline(ctx: &ReasonContext<'_>) -> Option<Deadline> {
    let mut best: Option<(f64, Deadline)> = None;
    for &deadline in ctx.deadlines {
        let u = weights::deadline_urgency(deadline, ctx.remaining, ctx.focus, ctx.params);
        if best.map(|(bu, _)| u > bu).unwrap_or(true) {
            best = Some((u, deadline));
        }
    }
    best.map(|(_, d)| d)
}

fn deadline_reason(deadline: Deadline, available: f64, r: f64, remaining: f64) -> String {
    if deadline.hard {
        if available <= 0.0 {
            format!("Hard deadline passed (needs {remaining:.0}h)")
        } else if r >= 0.95 {
            format!(
                "Hard deadline nearly infeasible: needs {remaining:.0}h in {available:.1} focus hours"
            )
        } else {
            format!("Hard deadline in {available:.1} focus hours (needs {remaining:.0}h)")
        }
    } else if available <= 0.0 {
        "Soft deadline passed".to_owned()
    } else {
        format!("Soft deadline in {available:.1} focus hours (needs {remaining:.0}h)")
    }
}
