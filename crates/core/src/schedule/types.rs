//! Input and output types of the scheduling algorithm (spec 04).
//!
//! The vocabulary is shared with the other core modules: a sequence deadline
//! is [`crate::sequence::Deadline`] and the working week is
//! [`crate::workhours::WorkSchedule`]. The scheduler never reads the clock: it
//! consumes a [`FocusHours`] provider, whose production implementation is the
//! [`ScheduleFocusHours`] adapter over
//! [`crate::workhours::available_focus_hours`] (and [`FixedFocusHours`] for
//! tests and synthetic horizons).

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, NaiveDate, Utc};

use crate::issue::IssueGraph;
use crate::sequence::{self, Deadline, DeadlineWork, WorkSequence};
use crate::snooze::Snoozes;
use crate::workhours::{WorkSchedule, available_focus_hours};

/// A node of the hierarchical scheduling tree.
///
/// The tree is assembled from buckets (user grouping) and work sequences
/// (schedulable leaves). The order of `children` is significant: it is the
/// queue order the round robin visits (`position`, spec 04 §Inputs), so the
/// caller must supply children already sorted by `position` — buckets and
/// sequences interleaved, one shared position space.
#[derive(Debug, Clone, PartialEq)]
pub enum SchedNode {
    /// A bucket grouping other buckets and sequences.
    Bucket {
        /// Stable database id.
        id: i64,
        /// Display name (also used for [`Suggestion::bucket_path`]).
        name: String,
        /// User weight in `[0, 1000]`; `0` kills the bucket and its subtree.
        weight: u32,
        /// Children in queue order (`position`, spec 04 §Inputs).
        children: Vec<SchedNode>,
    },
    /// A schedulable work sequence.
    Sequence(SeqInfo),
}

/// Everything the scheduler needs to know about one work sequence.
#[derive(Debug, Clone, PartialEq)]
pub struct SeqInfo {
    /// Id of the sequence root issue.
    pub root_id: String,
    /// The head first, then the following actionable leaves the sequence
    /// would move to as heads are consumed (`heads_in_order`).
    pub heads: Vec<HeadInfo>,
    /// Max urgency among the members: the smallest non-zero Linear priority
    /// (`1 = urgent`); `0` when no member has a priority.
    pub priority: u8,
    /// Deadlines of the sequence (see spec 03 §Deadline).
    pub deadlines: Vec<Deadline>,
    /// What each hard deadline of the sequence requires (spec 04 §Hard
    /// deadlines are guarantees): the `p90` remaining work of every unfinished
    /// member that must be done for it, and how many members that is. Empty for
    /// a sequence without a hard deadline.
    pub deadline_work: Vec<DeadlineWork>,
    /// Remaining work in hours (spec 03 §Remaining work): the estimate's mean.
    pub remaining_hours: f64,
    /// The same remaining work computed from the estimate's `p90` instead of its
    /// mean (spec 03 §Remaining work). A hard deadline is guaranteed against it
    /// (spec 04 §Hard deadlines are guarantees); soft deadlines use the mean.
    pub remaining_hours_p90: f64,
    /// Decayed served hours from work intervals (spec 04 §History).
    pub served_hours_decayed: f64,
    /// The promise this sequence is the virtual sequence of (spec 04 §Hard
    /// deadlines are guarantees); `None` for a regular sequence.
    pub hard_set: Option<HardSeq>,
}

impl SeqInfo {
    /// The schedulable sequence of `seq` (spec 04 §Inputs), or `None` when it
    /// has no actionable head — an idle sequence is never scheduled (spec 03).
    ///
    /// `deadline_work`, `served_hours_decayed` and `hard_set` stay at their
    /// empty values: the caller fills them (`served_hours_decayed` from the
    /// work history, the promise fields from
    /// [`crate::schedule::apply_hard_deadlines`]).
    pub fn of(
        graph: &IssueGraph,
        seq: &WorkSequence,
        estimates: &HashMap<String, f64>,
        estimates_p90: &HashMap<String, f64>,
        worked: &HashMap<String, f64>,
        snoozed: &Snoozes,
    ) -> Option<SeqInfo> {
        let heads: Vec<HeadInfo> = sequence::heads_in_order(graph, seq, &HashSet::new(), snoozed)
            .into_iter()
            .map(|issue_id| {
                let node = graph
                    .node(&issue_id)
                    .expect("heads_in_order only returns cached leaves");
                HeadInfo {
                    issue_id,
                    identifier: node.identifier.clone(),
                    title: node.title.clone(),
                    remaining_hours: sequence::leaf_remaining_hours(node, estimates, worked),
                }
            })
            .collect();
        if heads.is_empty() {
            return None;
        }
        Some(SeqInfo {
            root_id: seq.root_id.clone(),
            heads,
            priority: sequence::sequence_priority(graph, seq),
            deadlines: sequence::sequence_deadlines(graph, seq),
            deadline_work: Vec::new(),
            remaining_hours: sequence::remaining_hours(graph, seq, estimates, worked, snoozed),
            remaining_hours_p90: sequence::remaining_hours(
                graph,
                seq,
                estimates_p90,
                worked,
                snoozed,
            ),
            served_hours_decayed: 0.0,
            hard_set: None,
        })
    }
}

/// The tag of a hard deadline promise's virtual sequence (spec 04 §Hard
/// deadlines are guarantees).
///
/// The scheduler uses it to say *why* a head is hard: an inherited head carries
/// `Blocks hard` (`inherited`), and a blocker that is not mine is named
/// (`foreign_blockers`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardSeq {
    /// Identifier of the carrier whose promise this sequence is.
    pub carrier: String,
    /// The hard date.
    pub date: NaiveDate,
    /// `(issue id, carrier identifier)` of the heads that only *block* the
    /// carrier: they are hard because of the promise, not because they carry
    /// the label.
    pub inherited: Vec<(String, String)>,
    /// Identifiers of active blockers that are not mine: named, not served.
    pub foreign_blockers: Vec<String>,
}

/// One actionable leaf of a sequence.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadInfo {
    /// Issue id.
    pub issue_id: String,
    /// Human identifier (e.g. `ENG-42`).
    pub identifier: String,
    /// Issue title.
    pub title: String,
    /// Remaining hours of this head.
    pub remaining_hours: f64,
}

/// Supplies the deadline clock of the simulation: the focus hours available
/// before a deadline date and how many working days away it is.
///
/// `now` is implicit: an implementation knows the current time and returns
/// the remaining working hours (already multiplied by
/// `1 - meeting_fraction`) between `now` and `deadline`. It must return `0.0`
/// for a deadline that is already past.
pub trait FocusHours {
    /// Focus hours available between "now" and `deadline`.
    fn available_focus_hours(&self, deadline: NaiveDate) -> f64;

    /// Working days between "now" and `deadline`
    /// ([`crate::workhours::working_days_until`]): the calendar distance the
    /// hard-deadline urgency floor of spec 04 §Node weights is expressed in.
    fn working_days_until(&self, deadline: NaiveDate) -> u32;
}

/// Adapter from a [`WorkSchedule`] and a fixed instant to [`FocusHours`]
/// (GoF *Adapter*).
///
/// This is the production provider: it delegates to
/// [`available_focus_hours`], so the scheduler agrees exactly with the
/// work-hours computation of `docs/spec/04`. `now` is supplied by the caller
/// (typically `Clock::now()`), never read here.
#[derive(Debug, Clone, Copy)]
pub struct ScheduleFocusHours<'a> {
    now: DateTime<Utc>,
    schedule: &'a WorkSchedule,
}

impl<'a> ScheduleFocusHours<'a> {
    /// Focus hours counted from `now` under `schedule`.
    pub fn new(now: DateTime<Utc>, schedule: &'a WorkSchedule) -> Self {
        Self { now, schedule }
    }
}

impl FocusHours for ScheduleFocusHours<'_> {
    fn available_focus_hours(&self, deadline: NaiveDate) -> f64 {
        available_focus_hours(self.now, deadline, self.schedule)
    }

    fn working_days_until(&self, deadline: NaiveDate) -> u32 {
        crate::workhours::working_days_until(self.now, deadline, self.schedule)
    }
}

/// A deterministic [`FocusHours`] implementation backed by fixed maps.
///
/// Used by tests and by callers that want to inject a synthetic horizon.
/// Unlisted dates fall back to the configured default. [`Self::new`] reports
/// `u32::MAX` working days unless a date was given: a test double that does not
/// ask for the calendar floor of spec 04 §Node weights never gets it.
#[derive(Debug, Clone, Default)]
pub struct FixedFocusHours {
    hours: BTreeMap<NaiveDate, f64>,
    default: f64,
    working_days: BTreeMap<NaiveDate, u32>,
    default_working_days: u32,
}

impl FixedFocusHours {
    /// Create a provider returning `default` for any date not explicitly set.
    pub fn new(default: f64) -> Self {
        Self {
            hours: BTreeMap::new(),
            default,
            working_days: BTreeMap::new(),
            default_working_days: u32::MAX,
        }
    }

    /// Return `hours` for `date`. Builder-style so it chains.
    pub fn with(mut self, date: NaiveDate, hours: f64) -> Self {
        self.hours.insert(date, hours);
        self
    }

    /// Return `days` working days for `date`. Builder-style so it chains.
    pub fn with_working_days(mut self, date: NaiveDate, days: u32) -> Self {
        self.working_days.insert(date, days);
        self
    }
}

impl FocusHours for FixedFocusHours {
    fn available_focus_hours(&self, deadline: NaiveDate) -> f64 {
        self.hours.get(&deadline).copied().unwrap_or(self.default)
    }

    fn working_days_until(&self, deadline: NaiveDate) -> u32 {
        self.working_days
            .get(&deadline)
            .copied()
            .unwrap_or(self.default_working_days)
    }
}

/// One sequence deadline with the numbers behind its urgency.
///
/// The Scheduling tab's explanation panel shows this as the "deadline math":
/// how much focus time is left before the deadline against what the sequence
/// still needs (spec 08, "Scheduling tab").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeadlineMath {
    /// The deadline date.
    pub date: NaiveDate,
    /// Whether the deadline is hard (spec 03 §Deadline).
    pub hard: bool,
    /// Focus hours left between "now" and `date`; `0.0` when it is past.
    pub available_focus_hours: f64,
    /// Remaining hours the deadline is weighed with, at the moment of the
    /// suggestion: the `p90` remaining for a hard deadline, the mean one for a
    /// soft deadline (spec 04 §Hard deadlines are guarantees).
    pub remaining_hours: f64,
}

/// One bucket on a [`Suggestion::bucket_path`], with the weight it had in the
/// round the suggestion was emitted from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BucketWeight {
    /// The bucket's own weight, as the user set it. It is never `0`: a killed
    /// bucket and its subtree are dropped before the simulation.
    pub user_weight: u32,
    /// The bucket's weight at the moment the packet was emitted:
    /// `user_weight · max(1, max_descendant_U)^(β · ρ)`.
    pub weight: f64,
}

/// One scheduled slice in the suggestion list.
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    /// 1-based position in the list.
    pub rank: usize,
    /// Issue id of the suggested head.
    pub issue_id: String,
    /// Human identifier of the suggested head.
    pub identifier: String,
    /// Title of the suggested head.
    pub title: String,
    /// Root id of the sequence the head belongs to.
    pub sequence_root_id: String,
    /// Bucket names from the top-level bucket down to the sequence.
    pub bucket_path: Vec<String>,
    /// The weights of the buckets on [`Self::bucket_path`], in the same order.
    pub bucket_weights: Vec<BucketWeight>,
    /// Length of this slice in hours.
    pub slice_hours: f64,
    /// Simulated start offset of this slice in hours.
    pub cumulative_hours: f64,
    /// Sequence weight `w = 10 · P^α · U^β · S` at emission time.
    pub weight: f64,
    /// Raw priority factor `P(priority)` (before the `α` exponent).
    pub priority_factor: f64,
    /// Raw urgency `U` of the sequence (before the `β` exponent).
    pub urgency: f64,
    /// Size factor `S` of the sequence (spec 04 §Node weights; `1.0` when the
    /// `δ` exponent is `0`).
    pub size_factor: f64,
    /// Deadline math of the sequence at emission time (spec 08, explanation
    /// panel); empty when the sequence has no deadline.
    pub deadline_math: Vec<DeadlineMath>,
    /// Surplus counter of the sequence in its parent bucket at simulation start.
    pub initial_surplus: f64,
    /// Human-readable explanations (deadline, overlooked, priority, …).
    pub reasons: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
    }

    fn now(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .expect("valid rfc3339 timestamp")
            .with_timezone(&Utc)
    }

    fn office_hours() -> WorkSchedule {
        WorkSchedule {
            meeting_fraction: 0.0,
            ..WorkSchedule::default()
        }
    }

    #[test]
    fn schedule_focus_hours_delegates_to_available_focus_hours() {
        let schedule = office_hours();
        let instant = now("2026-10-21T13:00:00+02:00");
        let focus = ScheduleFocusHours::new(instant, &schedule);
        // Wednesday 13:00 CEST → 18:00 = 5h.
        assert_eq!(focus.available_focus_hours(date(2026, 10, 21)), 5.0);
        assert_eq!(
            focus.available_focus_hours(date(2026, 10, 22)),
            available_focus_hours(instant, date(2026, 10, 22), &schedule)
        );
        // A past deadline has no focus hours left.
        assert_eq!(focus.available_focus_hours(date(2026, 10, 20)), 0.0);
    }

    #[test]
    fn schedule_focus_hours_applies_the_meeting_fraction() {
        let schedule = WorkSchedule::default();
        let focus = ScheduleFocusHours::new(now("2026-10-21T07:00:00+02:00"), &schedule);
        // Whole 9h window, half of it in meetings.
        assert_eq!(focus.available_focus_hours(date(2026, 10, 21)), 4.5);
    }
}
