//! Hierarchical surplus round robin scheduling (`docs/spec/04-scheduling.md`).
//!
//! Pure and deterministic: the same inputs always yield the same output. The
//! module has no IO, no async and no global clock — "now" is hidden behind the
//! [`FocusHours`] trait, so the scheduler can be tested with a fixed map of
//! available hours per deadline date. [`ScheduleFocusHours`] adapts the
//! production work-hours computation to that trait.
//!
//! The selectable strategies are a *Strategy* (GoF): [`StrategyPreset`] names
//! the policy and produces the [`StrategyParams`] the algorithm is configured
//! with; [`schedule`] is the context that runs it. Deadlines come from
//! [`crate::sequence::Deadline`], work hours from
//! [`crate::workhours::WorkSchedule`].
//!
//! # Entry point
//!
//! ```
//! use autosched_core::schedule::{schedule, FixedFocusHours, SchedNode, StrategyParams};
//!
//! let tree = SchedNode::Bucket {
//!     id: 0,
//!     name: String::new(),
//!     weight: 1,
//!     children: vec![],
//! };
//! let params = StrategyParams::default();
//! let focus = FixedFocusHours::new(0.0);
//! let suggestions = schedule(&tree, &params, &focus);
//! assert!(suggestions.is_empty());
//! ```
//!
//! # Modules (private; everything public is re-exported here)
//!
//! - `types`: inputs ([`SchedNode`], [`SeqInfo`], [`FocusHours`]) and output
//!   ([`Suggestion`]).
//! - `params`: [`StrategyParams`] and the [`StrategyPreset`]s.
//! - `weights`: priority factor, urgency, size factor and node weights.
//! - `history`: the decayed served hours (`served_hours_decayed`).
//! - `placement`: [`insertion_index`] / [`insertion_position`] — where a newly
//!   placed sequence lands in a bucket's queue (spec 04 §Placement order).
//! - `srr`: the simulation itself.
//! - `explain`: human-readable reasons.

mod explain;
mod history;
mod params;
mod placement;
mod srr;
mod types;
mod weights;

pub use history::served_hours_decayed;
pub use params::{StrategyParams, StrategyPreset};
pub use placement::{insertion_index, insertion_position};
pub use types::{
    FixedFocusHours, FocusHours, HeadInfo, SchedNode, ScheduleFocusHours, SeqInfo, Suggestion,
};
pub use weights::sequence_urgency;

/// Compute the ordered list of suggested work slices.
///
/// `root` is the tree of buckets and sequences (a [`SchedNode::Sequence`] root
/// is wrapped in an implicit bucket). The implicit root bucket always has
/// weight `1`; its children are the top-level nodes ordered by position, and
/// every round visits a bucket's children in that same queue order
/// (spec 04 §Hierarchical surplus round robin).
///
/// `focus` supplies the available focus hours before any deadline date; see
/// [`FocusHours`].
pub fn schedule(
    root: &SchedNode,
    params: &StrategyParams,
    focus: &dyn FocusHours,
) -> Vec<Suggestion> {
    srr::run(root, params, focus)
}
