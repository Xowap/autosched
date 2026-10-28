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
/// `A` = `available_focus_hours(date)`, `R` = `remaining` (or `remaining_p90`
/// for a hard deadline, spec 04 §Hard deadlines are guarantees),
/// `r = R / max(A, 0.1)`. A deadline is considered "past" when `A <= 0`.
///
/// A hard deadline in its last `hard_floor_days` working days keeps at least
/// `hard_floor_urgency`, whatever the curve says: near the deadline the
/// remaining work is small, which is exactly when `r` alone would let the
/// urgency fade away.
pub(crate) fn deadline_urgency(
    deadline: Deadline,
    remaining: f64,
    remaining_p90: f64,
    focus: &dyn FocusHours,
    params: &StrategyParams,
) -> f64 {
    deadline_urgency_curve(deadline, remaining, remaining_p90, focus, params)
        .max(calendar_floor(deadline, focus, params))
}

/// The urgency curve of a deadline, without the calendar floor of
/// [`calendar_floor`].
pub(crate) fn deadline_urgency_curve(
    deadline: Deadline,
    remaining: f64,
    remaining_p90: f64,
    focus: &dyn FocusHours,
    params: &StrategyParams,
) -> f64 {
    let available = focus.available_focus_hours(deadline.date).max(0.0);
    let needed = if deadline.hard {
        remaining_p90
    } else {
        remaining
    };
    let r = needed / available.max(0.1);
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

/// The urgency floor of a hard deadline in its last `hard_floor_days` working
/// days (`1.0` — no floor — for anything else, so a `max` can always use it).
pub(crate) fn calendar_floor(
    deadline: Deadline,
    focus: &dyn FocusHours,
    params: &StrategyParams,
) -> f64 {
    if deadline.hard && focus.working_days_until(deadline.date) <= params.hard_floor_days {
        params.hard_floor_urgency
    } else {
        1.0
    }
}

/// Urgency of a sequence: the maximum urgency over its deadlines (`1` when it
/// has none).
pub fn sequence_urgency(
    deadlines: &[Deadline],
    remaining: f64,
    remaining_p90: f64,
    focus: &dyn FocusHours,
    params: &StrategyParams,
) -> f64 {
    let mut urgency = 1.0_f64;
    for &deadline in deadlines {
        urgency = urgency.max(deadline_urgency(
            deadline,
            remaining,
            remaining_p90,
            focus,
            params,
        ));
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
        assert_eq!(sequence_urgency(&[], 5.0, 5.0, &focus, &params), 1.0);
        // Soft, not past: min(1 + 2*r^2, 10).
        let soft = Deadline {
            date: date(10),
            hard: false,
        };
        let u = deadline_urgency(soft, 5.0, 5.0, &focus, &params);
        assert!((u - 1.5).abs() < 1e-9, "soft urgency {u}");
        // Soft, past -> 10.
        let soft_past = Deadline {
            date: date(1),
            hard: false,
        };
        assert_eq!(deadline_urgency(soft_past, 5.0, 5.0, &focus, &params), 10.0);
        // Hard, near infeasible (r >= 0.95) -> 100.
        let hard = Deadline {
            date: date(10),
            hard: true,
        };
        assert_eq!(deadline_urgency(hard, 20.0, 20.0, &focus, &params), 100.0);
        // Hard, feasible.
        let u = deadline_urgency(hard, 2.0, 2.0, &focus, &params);
        assert!(
            (u - (1.0 + 3.0 * 0.2 / 0.8)).abs() < 1e-9,
            "hard urgency {u}"
        );
        // Sequence urgency is the max over its deadlines.
        let u = sequence_urgency(&[soft, hard], 2.0, 2.0, &focus, &params);
        assert!((u - 1.75).abs() < 1e-9, "seq urgency {u}");
    }

    /// A hard deadline is weighed with the `p90` remaining, a soft one with the
    /// mean (spec 04 §Hard deadlines are guarantees).
    #[test]
    fn hard_deadlines_use_the_p90_remaining() {
        let params = StrategyParams::default();
        let focus = FixedFocusHours::new(10.0);
        let hard = Deadline {
            date: date(10),
            hard: true,
        };
        let soft = Deadline {
            date: date(10),
            hard: false,
        };

        // Hard: R is the p90 (5h of 10 ⇒ 1 + 3·0.5/0.5 = 4), not the mean.
        let u = deadline_urgency(hard, 1.0, 5.0, &focus, &params);
        assert!((u - 4.0).abs() < 1e-9, "hard urgency {u}");
        // Soft: R is the mean (1h ⇒ 1 + 2·0.01 = 1.02), the p90 is ignored.
        let u = deadline_urgency(soft, 1.0, 5.0, &focus, &params);
        assert!((u - 1.02).abs() < 1e-9, "soft urgency {u}");
    }

    /// The calendar floor of spec 04 §Node weights: a hard deadline in its last
    /// `hard_floor_days` working days keeps at least `hard_floor_urgency`.
    #[test]
    fn the_calendar_floor_lifts_a_hard_deadline_in_its_last_working_days() {
        let params = StrategyParams::default();
        let hard = Deadline {
            date: date(10),
            hard: true,
        };
        // 12 focus hours left, 1h needed: the curve says ≈1.2.
        let floor_days = |days: u32| {
            FixedFocusHours::new(10.0)
                .with(date(10), 12.0)
                .with_working_days(date(10), days)
        };

        let u = deadline_urgency(hard, 1.0, 1.0, &floor_days(3), &params);
        let curve = 1.0 + 3.0 * (1.0 / 12.0) / (1.0 - 1.0 / 12.0);
        assert!((u - curve).abs() < 1e-9, "outside the floor: {u}");
        // Inside the floor, and on the deadline's own day.
        let u = deadline_urgency(hard, 1.0, 1.0, &floor_days(2), &params);
        assert_eq!(u, 10.0);
        let u = deadline_urgency(hard, 1.0, 1.0, &floor_days(0), &params);
        assert_eq!(u, 10.0);
        // A soft deadline has no floor.
        let soft = Deadline {
            date: date(10),
            hard: false,
        };
        let u = deadline_urgency(soft, 1.0, 1.0, &floor_days(0), &params);
        assert!(
            (u - (1.0 + 2.0 * (1.0 / 12.0) * (1.0 / 12.0))).abs() < 1e-9,
            "soft urgency {u}"
        );
        // The floor never lowers an urgency the curve put above it.
        let u = deadline_urgency(hard, 999.0, 999.0, &floor_days(0), &params);
        assert_eq!(u, 100.0);
    }

    #[test]
    fn the_calendar_floor_parameters_are_tunable() {
        let hard = Deadline {
            date: date(10),
            hard: true,
        };
        let focus = FixedFocusHours::new(10.0)
            .with(date(10), 12.0)
            .with_working_days(date(10), 3);
        let params = StrategyParams {
            hard_floor_days: 3,
            hard_floor_urgency: 25.0,
            ..StrategyParams::default()
        };
        assert_eq!(deadline_urgency(hard, 1.0, 1.0, &focus, &params), 25.0);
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
