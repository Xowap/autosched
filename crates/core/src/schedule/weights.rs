//! Node weights: priority factor `P`, urgency `U`, size factor `S`, and the
//! resulting sequence / bucket weights (spec 04 §Node weights).

use crate::schedule::params::StrategyParams;
use crate::schedule::types::{Deadline, FocusHours};

/// Priority factor `P(priority)` for Linear priorities (spec 04).
///
/// `1 = urgent → 4.0`, `2 = high → 2.0`, `3 = medium → 1.0`,
/// `4 = low → 0.6`, `0 = none → 0.8`. Any other value behaves like `none`.
pub fn priority_factor(priority: u8) -> f64 {
    match priority {
        1 => 4.0,
        2 => 2.0,
        3 => 1.0,
        4 => 0.6,
        _ => 0.8,
    }
}

/// Urgency `U` of a single deadline.
///
/// `A` = `available_focus_hours(date)`, `R = remaining`, `r = R / max(A, 0.1)`.
/// A deadline is considered "past" when `A <= 0`.
pub fn deadline_urgency(
    deadline: Deadline,
    remaining: f64,
    focus: &dyn FocusHours,
    params: &StrategyParams,
) -> f64 {
    let available = focus.available_focus_hours(deadline.date).max(0.0);
    let r = remaining / available.max(0.1);
    if deadline.hard {
        if available <= 0.0 || r >= 0.95 {
            100.0
        } else {
            (1.0 + params.k_hard * r / (1.0 - r)).min(100.0)
        }
    } else if available <= 0.0 {
        10.0
    } else {
        (1.0 + params.k_soft * r * r).min(10.0)
    }
}

/// Urgency of a sequence: the maximum urgency over its deadlines (`1` when it
/// has none).
pub fn sequence_urgency(
    deadlines: &[Deadline],
    remaining: f64,
    focus: &dyn FocusHours,
    params: &StrategyParams,
) -> f64 {
    let mut urgency = 1.0_f64;
    for &deadline in deadlines {
        urgency = urgency.max(deadline_urgency(deadline, remaining, focus, params));
    }
    urgency
}

/// Size factor `S = (1 / (1 + head.remaining_hours))^δ` (quick wins).
///
/// With `δ = 0` this is always `1.0`.
pub fn size_factor(head_remaining_hours: f64, delta: f64) -> f64 {
    let base = 1.0 / (1.0 + head_remaining_hours.max(0.0));
    base.powf(delta)
}

/// Sequence weight `w = 10 · P^α · U^β · S`.
///
/// The leading `10` makes a medium, deadline-free sequence equal to a default
/// bucket ("equal footing").
pub fn sequence_weight(
    priority: u8,
    urgency: f64,
    head_remaining_hours: f64,
    params: &StrategyParams,
) -> f64 {
    let p = priority_factor(priority);
    let s = size_factor(head_remaining_hours, params.delta);
    10.0 * p.powf(params.alpha) * urgency.powf(params.beta) * s
}

/// Bucket weight `w = weight · max(1, max_descendant_U)^(β · ρ)`.
///
/// `max_descendant_urgency` is the maximum urgency among the bucket's active
/// descendant sequences (`0.0` when there is none, which is then clamped to 1).
pub fn bucket_weight(raw_weight: u32, max_descendant_urgency: f64, params: &StrategyParams) -> f64 {
    let base = max_descendant_urgency.max(1.0);
    f64::from(raw_weight) * base.powf(params.beta * params.rho)
}
