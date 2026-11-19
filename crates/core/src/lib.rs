//! Pure domain types and algorithms of Autosched (`docs/spec/`).
//!
//! No IO, no async, no database, no network and no clock: time is always a
//! parameter, which is what makes every algorithm here deterministic and
//! testable. The crates above build the inputs (`autosched-db`,
//! `autosched-linear`, `autosched-worklog`) and the app drives them.
//!
//! # Modules
//!
//! - [`clock`]: the [`Clock`] trait, [`SystemClock`] (the only place in the
//!   workspace that reads the wall clock) and [`FixedClock`].
//! - [`issue`]: the issue graph ([`IssueGraph`], [`IssueNode`]) and the
//!   dependency predicates derived from it (*Builder* for the test helper).
//! - [`sequence`]: work sequences, heads, triage and deadlines
//!   ([`WorkSequence`], [`Deadline`]).
//! - [`snooze`]: the tickets deferred to the next morning ([`Snoozes`]), and
//!   the subtree rule that makes a snoozed ticket not schedulable.
//! - [`workhours`]: the working week ([`WorkSchedule`]) and the focus hours
//!   available before a deadline.
//! - [`schedule`]: the hierarchical surplus round robin scheduler; its
//!   presets are a *Strategy*, [`ScheduleFocusHours`] the *Adapter* from work
//!   hours to [`FocusHours`].
//! - [`worklog`]: the JSONL work-report contract ([`WorkEvent`]) and the
//!   derivation of [`WorkInterval`]s from it.
//! - [`day`]: the local day windows the Work log and the Everhour export cut
//!   their time at ([`DayBoundary`]).
//! - [`export`]: the per-day, per-ticket allocation of a range of work
//!   ([`export::allocate`]) the Everhour export posts.
//!
//! # Public API
//!
//! The modules keep the canonical paths (`autosched_core::worklog::…`); the
//! domain vocabulary they share is re-exported at the crate root, so callers
//! can `use autosched_core::{IssueGraph, WorkSequence, WorkSchedule, …}`.

pub mod clock;
pub mod day;
pub mod export;
pub mod issue;
pub mod schedule;
pub mod sequence;
pub mod snooze;
pub mod workhours;
pub mod worklog;

mod util;

pub use clock::{Clock, FixedClock, SystemClock};
pub use day::DayBoundary;
pub use issue::{GraphConfig, IssueGraph, IssueNode, StateType, priority_rank};
pub use schedule::{
    FixedFocusHours, FocusHours, HardSeq, HeadInfo, SchedNode, ScheduleFocusHours, SeqInfo,
    StrategyParams, StrategyPreset, Suggestion, apply_hard_deadlines,
};
pub use sequence::{Deadline, WorkSequence};
pub use snooze::Snoozes;
pub use workhours::{WorkSchedule, available_focus_hours, next_workday_start};
pub use worklog::{Attribution, IntervalParams, WorkEvent, WorkInterval};
