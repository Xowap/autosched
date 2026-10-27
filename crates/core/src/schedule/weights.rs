//! Node weights: priority factor `P`, urgency `U`, size factor `S`, and the
//! resulting sequence / bucket weights (spec 04 §Node weights).

use crate::schedule::params::StrategyParams;
use crate::schedule::types::FocusHours;
use crate::sequence::Deadline;

/// Priority factor `P(priority)` for Linear priorities (spec 04).
///
/// `1 = urgent → 4.0`, `2 = high → 2.0`, `3 = medium → 1.0`,
/// `4 = low → 0.6`, `0 = none → 0.8`. Any other value behaves like `none`.
/// (The unrelated sort key of spec 03 is [`crate::issue::priority_rank`].)
pub(crate) fn priority_factor(priority: u8) -> f64 {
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
pub(crate) fn deadline_urgency(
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
pub(crate) fn sequence_urgency(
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
pub(crate) fn size_factor(head_remaining_hours: f64, delta: f64) -> f64 {
    let base = 1.0 / (1.0 + head_remaining_hours.max(0.0));
    base.powf(delta)
}

/// Sequence weight `w = 10 · P^α · U^β · S`.
///
/// The leading `10` makes a medium, deadline-free sequence equal to a default
/// bucket ("equal footing").
pub(crate) fn sequence_weight(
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
pub(crate) fn bucket_weight(
    raw_weight: u32,
    max_descendant_urgency: f64,
    params: &StrategyParams,
) -> f64 {
    let base = max_descendant_urgency.max(1.0);
    f64::from(raw_weight) * base.powf(params.beta * params.rho)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::types::FixedFocusHours;
    use chrono::NaiveDate;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 6, day).expect("valid date")
    }

    #[test]
    fn priority_factor_matches_spec() {
        assert_eq!(priority_factor(1), 4.0);
        assert_eq!(priority_factor(2), 2.0);
        assert_eq!(priority_factor(3), 1.0);
        assert_eq!(priority_factor(4), 0.6);
        assert_eq!(priority_factor(0), 0.8);
    }

    #[test]
    fn urgency_cases() {
        let params = StrategyParams::default();
        let focus = FixedFocusHours::new(10.0).with(date(1), 0.0);

        // No deadline -> urgency 1.
        assert_eq!(sequence_urgency(&[], 5.0, &focus, &params), 1.0);
        // Soft, not past: min(1 + 2*r^2, 10).
        let soft = Deadline {
            date: date(10),
            hard: false,
        };
        let u = deadline_urgency(soft, 5.0, &focus, &params);
        assert!((u - 1.5).abs() < 1e-9, "soft urgency {u}");
        // Soft, past -> 10.
        let soft_past = Deadline {
            date: date(1),
            hard: false,
        };
        assert_eq!(deadline_urgency(soft_past, 5.0, &focus, &params), 10.0);
        // Hard, near infeasible (r >= 0.95) -> 100.
        let hard = Deadline {
            date: date(10),
            hard: true,
        };
        assert_eq!(deadline_urgency(hard, 20.0, &focus, &params), 100.0);
        // Hard, feasible.
        let u = deadline_urgency(hard, 2.0, &focus, &params);
        assert!(
            (u - (1.0 + 3.0 * 0.2 / 0.8)).abs() < 1e-9,
            "hard urgency {u}"
        );
        // Sequence urgency is the max over its deadlines.
        let u = sequence_urgency(&[soft, hard], 2.0, &focus, &params);
        assert!((u - 1.75).abs() < 1e-9, "seq urgency {u}");
    }

    #[test]
    fn sequence_weight_equal_footing() {
        let params = StrategyParams::default();
        // medium, deadline-free => 10 (equal to a default bucket).
        assert_eq!(sequence_weight(3, 1.0, 5.0, &params), 10.0);
        // Urgent priority with alpha=1: 10 * 4 = 40.
        assert_eq!(sequence_weight(1, 1.0, 5.0, &params), 40.0);
    }

    #[test]
    fn size_factor_is_disabled_by_default() {
        assert_eq!(size_factor(0.0, 0.0), 1.0);
        assert_eq!(size_factor(1000.0, 0.0), 1.0);
        assert_eq!(size_factor(0.0, 1.0), 1.0);
        assert!((size_factor(1.0, 1.0) - 0.5).abs() < 1e-9);
    }
}
