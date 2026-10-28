//! Human-readable explanations attached to each [`Suggestion`](super::Suggestion)
//! (spec 04 §Output).
//!
//! Reasons are deterministic and stable for a given simulation state; they are
//! meant to be shown as reason tags in the Scheduling tab.

use crate::issue::priority_label;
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
    pub remaining_p90: f64,
    pub head_remaining: f64,
    pub served: f64,
    pub fair: f64,
    pub initial_surplus: f64,
}

/// Build the ordered list of reasons for one suggestion.
pub(crate) fn build(ctx: &ReasonContext<'_>) -> Vec<String> {
    let mut reasons = Vec::new();

    // Deadline, if any: explain the most urgent deadline.
    if let Some(deadline) = most_urgent_deadline(ctx) {
        reasons.push(deadline_reason(ctx, deadline));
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
        let u = weights::deadline_urgency(
            deadline,
            ctx.remaining,
            ctx.remaining_p90,
            ctx.focus,
            ctx.params,
        );
        if best.map(|(bu, _)| u > bu).unwrap_or(true) {
            best = Some((u, deadline));
        }
    }
    best.map(|(_, d)| d)
}

/// The sentence of one deadline: the focus hours left, what the sequence still
/// needs (its `p90` remaining for a hard deadline), and the calendar floor when
/// it is what makes the deadline urgent (spec 04 §Node weights).
fn deadline_reason(ctx: &ReasonContext<'_>, deadline: Deadline) -> String {
    let available = ctx.focus.available_focus_hours(deadline.date).max(0.0);
    let remaining = if deadline.hard {
        ctx.remaining_p90
    } else {
        ctx.remaining
    };
    let r = remaining / available.max(0.1);
    // The calendar floor of spec 04 §Node weights is what makes a deadline in
    // its last working days urgent, over what the curve alone says; the
    // sentence names those days when it is what decided the urgency.
    let curve = weights::deadline_urgency_curve(
        deadline,
        ctx.remaining,
        ctx.remaining_p90,
        ctx.focus,
        ctx.params,
    );
    let floored = weights::calendar_floor(deadline, ctx.focus, ctx.params) > curve;
    let in_its_last_days = floored.then(|| ctx.focus.working_days_until(deadline.date));

    if deadline.hard {
        if available <= 0.0 {
            format!("Hard deadline passed (needs {remaining:.0}h)")
        } else if r >= 0.95 {
            format!(
                "Hard deadline nearly infeasible: needs {remaining:.0}h in {available:.1} focus hours"
            )
        } else {
            format!(
                "Hard deadline in {available:.1} focus hours (needs {remaining:.0}h){}",
                floor_clause(in_its_last_days)
            )
        }
    } else if available <= 0.0 {
        "Soft deadline passed".to_owned()
    } else {
        format!("Soft deadline in {available:.1} focus hours (needs {remaining:.0}h)")
    }
}

/// `, in the last 2 working days` — the clause a floored hard deadline carries.
fn floor_clause(days: Option<u32>) -> String {
    match days {
        None => String::new(),
        Some(0) => ", today".to_owned(),
        Some(1) => ", on its last working day".to_owned(),
        Some(days) => format!(", in the last {days} working days"),
    }
}
