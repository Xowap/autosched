//! Input and output types of the scheduling algorithm (spec 04).
//!
//! These are deliberately self-contained: the scheduler does not depend on
//! `autosched-core::sequence` / `workhours` / `clock` (those are built in
//! parallel by other tasks). The integration layer (task T14) converts the
//! database into a [`SchedNode`] tree and provides an implementation of the
//! [`FocusHours`] trait, typically backed by `available_focus_hours`.

use std::collections::BTreeMap;

use chrono::{NaiveDate, NaiveTime, Weekday};
use chrono_tz::Tz;

/// A node of the hierarchical scheduling tree.
///
/// The tree is assembled from buckets (user grouping) and work sequences
/// (schedulable leaves). The order of `children` is significant: it is the
/// "position order" the round robin follows (the caller must supply children
/// already sorted by `(position, id)`).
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
        /// Children in position order.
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
    /// Remaining work in hours (spec 03 §Remaining work).
    pub remaining_hours: f64,
    /// Decayed served hours from work intervals (spec 04 §History).
    pub served_hours_decayed: f64,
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

/// A deadline of a sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deadline {
    /// Calendar date of the deadline.
    pub date: NaiveDate,
    /// `true` when the deadline carries the hard-deadline label.
    pub hard: bool,
}

/// Work hours configuration used to compute available focus hours.
///
/// The scheduler never uses this type directly (it consumes a [`FocusHours`]
/// implementation instead); it is the shape the integration layer builds from
/// user configuration and passes to `available_focus_hours`.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkSchedule {
    /// Timezone the working days/windows are expressed in.
    pub tz: Tz,
    /// Working weekdays.
    pub days: Vec<Weekday>,
    /// Start of the daily working window.
    pub start: NaiveTime,
    /// End of the daily working window.
    pub end: NaiveTime,
    /// Fraction of the window lost to meetings, in `[0, 1]`.
    pub meeting_fraction: f64,
}

/// Supplies the focus hours available before a deadline date.
///
/// `now` is implicit: an implementation knows the current time and returns
/// the remaining working hours (already multiplied by
/// `1 - meeting_fraction`) between `now` and `deadline`. It must return `0.0`
/// for a deadline that is already past.
pub trait FocusHours {
    /// Focus hours available between "now" and `deadline`.
    fn available_focus_hours(&self, deadline: NaiveDate) -> f64;
}

/// A deterministic [`FocusHours`] implementation backed by a fixed map.
///
/// Mainly used by tests (and by callers that want to inject a synthetic
/// horizon). Unlisted dates fall back to the configured default.
#[derive(Debug, Clone, Default)]
pub struct FixedFocusHours {
    hours: BTreeMap<NaiveDate, f64>,
    default: f64,
}

impl FixedFocusHours {
    /// Create a provider returning `default` for any date not explicitly set.
    pub fn new(default: f64) -> Self {
        Self {
            hours: BTreeMap::new(),
            default,
        }
    }

    /// Return `hours` for `date`. Builder-style so it chains.
    pub fn with(mut self, date: NaiveDate, hours: f64) -> Self {
        self.hours.insert(date, hours);
        self
    }
}

impl FocusHours for FixedFocusHours {
    fn available_focus_hours(&self, deadline: NaiveDate) -> f64 {
        self.hours.get(&deadline).copied().unwrap_or(self.default)
    }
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
    /// Surplus counter of the sequence in its parent bucket at simulation start.
    pub initial_surplus: f64,
    /// Human-readable explanations (deadline, overlooked, priority, …).
    pub reasons: Vec<String>,
}
