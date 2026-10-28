//! The hard-deadline super bucket and the deadline checks over the emitted
//! plan (spec 04 §Hard deadlines are guarantees).
//!
//! The surplus round robin *weighs* deadlines, it does not honour them: a
//! ticket whose urgency is diluted by a large sibling tree still lands wherever
//! the queue puts it. A **hard** deadline is a promise, so this module turns
//! the ones the normal plan would miss into a virtual top-level super bucket —
//! the *Hard deadlines* bucket — that is served strictly first.
//!
//! A hard-deadline sequence is promoted when the work its deadline requires
//! (its `p90` remaining, see [`crate::sequence::DeadlineWork`]) either does not
//! fit in `safety · A` at all, or completes after that bound in the normal
//! plan. Sequences that are on track stay in their own bucket with their own
//! weights. Inside the super bucket the earliest deadline goes first, ties by
//! least slack.
//!
//! Soft deadlines are not promises: a sequence that would finish after one
//! keeps its place and carries an "at risk" reason.

use chrono::NaiveDate;

use crate::schedule::params::StrategyParams;
use crate::schedule::types::{FocusHours, Suggestion};
use crate::sequence::DeadlineWork;

/// Tolerance below which two simulated offsets count as equal.
const EPS: f64 = 1e-9;

/// One sequence the super bucket holds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Promotion {
    /// Root id of the promoted sequence.
    pub root_id: String,
    /// The hard deadline it was promoted for.
    pub date: NaiveDate,
    /// `p90` hours its deadline requires: what the promotion is decided on.
    pub needed: f64,
    /// The same work at the mean estimates: how much of the sequence the super
    /// bucket serves.
    pub serves: f64,
    /// Unfinished members that work covers.
    pub members: usize,
    /// Focus hours left before the deadline.
    pub available: f64,
    /// The offset the normal plan would complete that work at; `None` when the
    /// plan does not hold the sequence at all.
    pub completion: Option<f64>,
}

impl Promotion {
    /// The offset the work must fit inside: `safety · A`.
    fn limit(&self, params: &StrategyParams) -> f64 {
        params.safety * self.available
    }

    /// The slack of the promise: how much focus time is left over once the
    /// required work fits in `safety · A`. Negative when it does not fit.
    fn slack(&self, params: &StrategyParams) -> f64 {
        self.limit(params) - self.needed
    }

    /// Why the sequence is in the super bucket, as the explanation shows it
    /// (spec 08, the reason sentences of the Scheduling tab).
    pub(crate) fn reason(&self, params: &StrategyParams) -> String {
        let work = match self.members {
            1 => "p90".to_owned(),
            members => format!("{members} sub-issues, p90"),
        };
        // A work that does not fit the limit says so; anything else is here
        // because the plan completes it too late, and that completion is known.
        let why = match self.completion {
            Some(completion) if self.needed <= self.limit(params) + EPS => {
                format!("the normal plan completes it at +{completion:.1}h")
            }
            _ => format!(
                "more than the {:.1}h its deadline may take",
                self.limit(params)
            ),
        };
        format!(
            "In Hard deadlines: needs {:.1}h ({work}) of {:.1} focus hours left — {why}",
            self.needed, self.available
        )
    }
}

/// One sequence the super bucket may hold.
pub(crate) struct Candidate<'a> {
    /// Root id of the sequence.
    pub root_id: &'a str,
    /// What its hard deadlines require (spec 04 §Hard deadlines are
    /// guarantees).
    pub deadline_work: &'a [DeadlineWork],
}

/// The super bucket for a provisional plan: the sequences to serve strictly
/// first, in the order they are served (earliest deadline first, ties by least
/// slack).
///
/// `provisional` is the plan the round robin emits on its own; it says where
/// that work would complete. A sequence the plan does not hold has no completion
/// to compare (the round robin stopped on the horizon before it): it is then
/// promoted on its work alone, because a promise that does not fit `safety · A`
/// cannot be kept wherever it would land.
pub(crate) fn promotions(
    candidates: &[Candidate<'_>],
    provisional: &[Suggestion],
    focus: &dyn FocusHours,
    params: &StrategyParams,
) -> Vec<Promotion> {
    let mut promotions: Vec<Promotion> = Vec::new();
    for candidate in candidates {
        for work in candidate.deadline_work {
            let available = focus.available_focus_hours(work.date).max(0.0);
            if available <= 0.0 || work.hours_p90 <= 0.0 || work.hours <= 0.0 {
                // A deadline already past, or work that is already done: there
                // is nothing left to serve first.
                continue;
            }
            let completion = completion_of(provisional, candidate.root_id, work);
            let limit = params.safety * available;
            let too_much_work = work.hours_p90 > limit + EPS;
            let too_late = completion.is_some_and(|completion| completion > limit + EPS);
            if !too_much_work && !too_late {
                continue;
            }
            promotions.push(Promotion {
                root_id: candidate.root_id.to_owned(),
                date: work.date,
                needed: work.hours_p90,
                serves: work.hours,
                members: work.members,
                available,
                completion,
            });
        }
    }

    // Earliest deadline first, ties by least slack; the root id keeps the order
    // deterministic.
    promotions.sort_by(|left, right| {
        left.date
            .cmp(&right.date)
            .then_with(|| left.slack(params).total_cmp(&right.slack(params)))
            .then_with(|| left.root_id.cmp(&right.root_id))
    });

    // One promotion per sequence: the first deadline it would miss is the one
    // it is served for.
    promotions.dedup_by(|left, right| left.root_id == right.root_id);
    promotions
}

/// The simulated offset at which `root_id` would complete the work `work`
/// describes in `plan`.
///
/// The packets of the sequence are consumed in order, each of them ending at
/// its own offset: the completion is the end of the packet during which the
/// accumulated hours reach the required work. A plan that carries less than
/// that (it stopped on the horizon) is extended by the missing hours after the
/// last packet. `None` when the plan holds no packet of the sequence at all.
fn completion_of(plan: &[Suggestion], root_id: &str, work: &DeadlineWork) -> Option<f64> {
    let packets = plan
        .iter()
        .filter(|suggestion| suggestion.sequence_root_id == root_id);
    let mut emitted = 0.0;
    let mut last_end = None;
    for suggestion in packets {
        emitted += suggestion.slice_hours;
        let end = suggestion.cumulative_hours + suggestion.slice_hours;
        last_end = Some(end);
        if emitted >= work.hours_p90 - EPS {
            return Some(end);
        }
    }
    last_end.map(|end| end + (work.hours_p90 - emitted).max(0.0))
}

/// Flag the sequences whose packets would finish after a soft deadline
/// (spec 04 §Hard deadlines are guarantees): a soft deadline is not moved, it
/// is reported.
pub(crate) fn flag_soft_at_risk(suggestions: &mut [Suggestion]) {
    let mut tracked: Vec<Tracked> = Vec::new();
    for suggestion in suggestions.iter() {
        let entry = match tracked
            .iter_mut()
            .find(|entry| entry.root_id == suggestion.sequence_root_id)
        {
            Some(entry) => entry,
            None => {
                tracked.push(Tracked::of(suggestion));
                tracked.last_mut().expect("just pushed")
            }
        };
        entry.emitted += suggestion.slice_hours;
        entry.end = suggestion.cumulative_hours + suggestion.slice_hours;
    }

    let at_risk: Vec<(String, String)> = tracked
        .into_iter()
        .filter(|entry| entry.available > 0.0 && entry.completion() > entry.available + EPS)
        .map(|entry| {
            (
                entry.root_id.clone(),
                at_risk_reason(entry.available, entry.needs),
            )
        })
        .collect();
    for (root_id, reason) in at_risk {
        push_reason(suggestions, &root_id, reason);
    }
}

/// What the soft-deadline check needs to know about one sequence of the plan.
struct Tracked {
    root_id: String,
    /// Focus hours left before the earliest soft deadline; `0.0` when the
    /// sequence has none.
    available: f64,
    /// Remaining hours the deadline is weighed with.
    needs: f64,
    /// Hours the plan emits for the sequence, and the offset its last packet
    /// ends at.
    emitted: f64,
    end: f64,
}

impl Tracked {
    /// The first packet of a sequence carries its initial deadline math.
    fn of(suggestion: &Suggestion) -> Self {
        let soft = suggestion
            .deadline_math
            .iter()
            .filter(|deadline| !deadline.hard && deadline.available_focus_hours > 0.0)
            .min_by_key(|deadline| deadline.date);
        Self {
            root_id: suggestion.sequence_root_id.clone(),
            available: soft
                .map(|deadline| deadline.available_focus_hours)
                .unwrap_or(0.0),
            needs: soft.map(|deadline| deadline.remaining_hours).unwrap_or(0.0),
            emitted: 0.0,
            end: 0.0,
        }
    }

    /// The offset the sequence finishes at: its last packet, plus what the plan
    /// did not carry when it stopped before the sequence was done.
    fn completion(&self) -> f64 {
        self.end + (self.needs - self.emitted).max(0.0)
    }
}

/// The sentence of a sequence that would miss a soft deadline.
fn at_risk_reason(available: f64, needs: f64) -> String {
    format!(
        "Soft deadline at risk: would finish after it — needs {needs:.1}h, {available:.1} focus hours left"
    )
}

/// Put `reason` first in every packet of `root_id`, once.
pub(crate) fn push_reason(suggestions: &mut [Suggestion], root_id: &str, reason: String) {
    for suggestion in suggestions
        .iter_mut()
        .filter(|suggestion| suggestion.sequence_root_id == root_id)
    {
        if !suggestion.reasons.contains(&reason) {
            suggestion.reasons.insert(0, reason.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::schedule::types::{DeadlineMath, FixedFocusHours, Suggestion};
    use pretty_assertions::assert_eq;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 6, day).expect("valid date")
    }

    fn hard(day: u32, available: f64, needs: f64) -> DeadlineMath {
        DeadlineMath {
            date: date(day),
            hard: true,
            available_focus_hours: available,
            remaining_hours: needs,
        }
    }

    fn soft(day: u32, available: f64, needs: f64) -> DeadlineMath {
        DeadlineMath {
            date: date(day),
            hard: false,
            available_focus_hours: available,
            remaining_hours: needs,
        }
    }

    /// One packet of a sequence, as the round robin emits it.
    fn packet(root_id: &str, slice: f64, cumulative: f64, math: Vec<DeadlineMath>) -> Suggestion {
        Suggestion {
            rank: 1,
            issue_id: format!("{root_id}-head"),
            identifier: root_id.to_uppercase(),
            title: "title".to_owned(),
            sequence_root_id: root_id.to_owned(),
            bucket_path: Vec::new(),
            bucket_weights: Vec::new(),
            slice_hours: slice,
            cumulative_hours: cumulative,
            weight: 1.0,
            priority_factor: 3.0,
            urgency: 1.0,
            size_factor: 1.0,
            deadline_math: math,
            initial_surplus: 0.0,
            reasons: Vec::new(),
        }
    }

    fn required(day: u32, hours: f64, members: usize) -> DeadlineWork {
        DeadlineWork {
            date: date(day),
            hours,
            hours_p90: hours,
            members,
        }
    }

    fn promoted(
        candidates: &[Candidate<'_>],
        plan: &[Suggestion],
        focus: &dyn FocusHours,
    ) -> Vec<String> {
        promotions(candidates, plan, focus, &StrategyParams::default())
            .into_iter()
            .map(|promotion| promotion.root_id)
            .collect()
    }

    /// The promotion rule of spec 04 §Hard deadlines are guarantees: the work a
    /// deadline requires either does not fit in `safety · A` at all, or
    /// completes after that bound in the normal plan.
    #[test]
    fn promotion_is_table_driven_over_work_and_completion() {
        // safety 0.7: `available` 10 ⇒ the work must fit in 7 focus hours.
        let focus = FixedFocusHours::new(0.0).with(date(10), 10.0);
        let candidate = [Candidate {
            root_id: "h",
            deadline_work: &[required(10, 5.0, 1)],
        }];
        // (first packet offset, emitted hours, promoted?)
        let cases = [
            // Freely on time: the work fits and the plan completes it inside
            // the 7 focus hours the deadline leaves.
            (0.0, 5.0, false),
            (1.9, 5.0, false),
            // The plan would complete it after the bound.
            (2.1, 5.0, true),
            (20.0, 5.0, true),
            // The work alone does not fit, whatever the plan does.
            (0.0, 7.1, true),
            // … even when the plan would complete it right away.
            (0.0, 20.0, true),
        ];
        for (offset, emitted, expected) in cases {
            let plan = [packet("h", emitted, offset, vec![hard(10, 10.0, 5.0)])];
            assert_eq!(
                promoted(&candidate, &plan, &focus),
                match expected {
                    true => vec!["h".to_owned()],
                    false => Vec::<String>::new(),
                },
                "offset {offset}, emitted {emitted}"
            );
        }
    }

    #[test]
    fn a_past_deadline_or_finished_work_is_never_promoted() {
        let past = FixedFocusHours::new(0.0).with(date(10), 0.0);
        let plan = [packet("h", 5.0, 100.0, vec![hard(10, 0.0, 5.0)])];
        assert!(
            promoted(
                &[Candidate {
                    root_id: "h",
                    deadline_work: &[required(10, 5.0, 1)],
                }],
                &plan,
                &past
            )
            .is_empty()
        );

        // Nothing left to do: the deadline is already met.
        let focus = FixedFocusHours::new(0.0).with(date(10), 1.0);
        assert!(
            promoted(
                &[Candidate {
                    root_id: "h",
                    deadline_work: &[required(10, 0.0, 0)],
                }],
                &plan,
                &focus
            )
            .is_empty()
        );
    }

    /// A sequence the provisional plan does not hold has no completion to
    /// compare: it is promoted on its work alone when that does not fit, and
    /// stays where it is when it does.
    #[test]
    fn a_sequence_outside_the_plan_is_promoted_on_its_work_alone() {
        // One focus hour left: 0.7 is the limit, and 50 hours never fit.
        let focus = FixedFocusHours::new(0.0).with(date(10), 1.0);
        let outside = [packet("other", 3.0, 0.0, Vec::new())];
        assert_eq!(
            promoted(
                &[Candidate {
                    root_id: "h",
                    deadline_work: &[required(10, 50.0, 3)],
                }],
                &outside,
                &focus
            ),
            ["h"]
        );
        // Half an hour fits the 0.7 the deadline leaves: without a completion to
        // miss, there is nothing to promote for.
        assert!(
            promoted(
                &[Candidate {
                    root_id: "h",
                    deadline_work: &[required(10, 0.5, 1)],
                }],
                &outside,
                &focus
            )
            .is_empty()
        );
    }

    /// Inside the super bucket: earliest deadline first, ties by least slack.
    #[test]
    fn the_super_bucket_orders_by_deadline_then_slack() {
        let focus = FixedFocusHours::new(0.0)
            .with(date(10), 10.0)
            .with(date(11), 4.0);
        let candidates = [
            // Same deadline as `roomy`, and much less slack: it goes first.
            Candidate {
                root_id: "late",
                deadline_work: &[required(11, 10.0, 1)],
            },
            Candidate {
                root_id: "roomy",
                deadline_work: &[required(11, 2.0, 1)],
            },
            Candidate {
                root_id: "soon",
                // The earliest deadline goes first, slack or not.
                deadline_work: &[required(10, 2.0, 1)],
            },
        ];
        let plan = [
            packet("late", 3.0, 0.0, vec![hard(11, 4.0, 10.0)]),
            packet("roomy", 3.0, 3.0, vec![hard(11, 4.0, 2.0)]),
            packet("soon", 3.0, 6.0, vec![hard(10, 10.0, 2.0)]),
        ];
        assert_eq!(
            promoted(&candidates, &plan, &focus),
            ["soon", "late", "roomy"]
        );
    }

    #[test]
    fn a_promotion_reason_names_the_work_and_the_focus_hours_left() {
        let params = StrategyParams::default();
        let focus = FixedFocusHours::new(0.0).with(date(10), 12.75);
        let plan = [packet("h", 2.9, 13.0, vec![hard(10, 12.75, 2.9)])];
        let promotion = promotions(
            &[Candidate {
                root_id: "h",
                deadline_work: &[required(10, 2.9, 1)],
            }],
            &plan,
            &focus,
            &params,
        );
        assert_eq!(
            promotion[0].reason(&params),
            "In Hard deadlines: needs 2.9h (p90) of 12.8 focus hours left — the normal plan completes it at +15.9h"
        );

        // A sequence of sub-issues says how many the work covers, and the
        // reason of a work that does not fit names the bound instead.
        let tight = FixedFocusHours::new(0.0).with(date(10), 10.0);
        let promotion = promotions(
            &[Candidate {
                root_id: "h",
                deadline_work: &[required(10, 9.0, 3)],
            }],
            &[packet("h", 3.0, 0.0, vec![hard(10, 10.0, 9.0)])],
            &tight,
            &params,
        );
        assert_eq!(
            promotion[0].reason(&params),
            "In Hard deadlines: needs 9.0h (3 sub-issues, p90) of 10.0 focus hours left — more than the 7.0h its deadline may take"
        );
    }

    /// The completion of a work in a plan: the end of the packet during which
    /// the required hours are reached, or the end of the last packet plus what
    /// the plan did not carry.
    #[test]
    fn completion_is_the_end_of_the_packet_that_finishes_the_work() {
        let plan = [
            packet("a", 3.0, 0.0, Vec::new()),
            packet("b", 3.0, 3.0, Vec::new()),
            packet("a", 3.0, 6.0, Vec::new()),
            packet("a", 3.0, 9.0, Vec::new()),
        ];
        let completion = |hours| completion_of(&plan, "a", &required(10, hours, 1)).unwrap();
        // 3, 6 and 9 hours of `a` complete at the end of its packets.
        assert_eq!(completion(3.0), 3.0);
        assert_eq!(completion(5.0), 9.0);
        assert_eq!(completion(9.0), 12.0);
        // More work than the plan carries: the missing hours follow the last
        // packet.
        assert_eq!(completion(12.0), 15.0);
        // A sequence the plan does not hold has no completion.
        assert!(completion_of(&plan, "gone", &required(10, 3.0, 1)).is_none());
    }

    #[test]
    fn soft_deadlines_are_flagged_and_not_moved() {
        // 4 focus hours left, a plan that finishes the sequence at +14h.
        let mut plan = [
            packet("s", 2.0, 0.0, vec![soft(10, 4.0, 10.0)]),
            packet("s", 2.0, 12.0, vec![soft(10, 4.0, 10.0)]),
        ];
        flag_soft_at_risk(&mut plan);
        assert_eq!(
            plan[0].reasons,
            ["Soft deadline at risk: would finish after it — needs 10.0h, 4.0 focus hours left"]
        );
        assert_eq!(plan[1].reasons, plan[0].reasons);

        // The plan completes the work inside the soft deadline: nothing to say.
        let mut met = [
            packet("s", 2.0, 0.0, vec![soft(10, 4.0, 2.0)]),
            packet("s", 0.5, 2.5, vec![soft(10, 4.0, 2.0)]),
        ];
        flag_soft_at_risk(&mut met);
        assert!(met[0].reasons.is_empty());

        // A past soft deadline is a fact of the data, not a plan problem: the
        // deadline sentence of the simulation already says it is passed.
        let mut past = [packet("s", 2.0, 0.0, vec![soft(10, 0.0, 2.0)])];
        flag_soft_at_risk(&mut past);
        assert!(past[0].reasons.is_empty());
    }
}
