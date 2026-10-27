//! Hierarchical surplus round robin scheduling (spec 04).
//!
//! Pure and deterministic: the same inputs always yield the same output. The
//! module has no IO, no async and no global clock — "now" is hidden behind the
//! [`FocusHours`] trait, so the scheduler can be tested with a fixed map of
//! available hours per deadline date.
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
//! # Modules
//!
//! - [`types`]: inputs ([`SchedNode`], [`SeqInfo`], [`FocusHours`]) and output
//!   ([`Suggestion`]).
//! - [`params`]: [`StrategyParams`] and the [`StrategyPreset`]s.
//! - `weights`: priority factor, urgency, size factor and node weights.
//! - `srr`: the simulation itself.
//! - `explain`: human-readable reasons.

mod explain;
mod params;
mod srr;
mod types;
pub mod weights;

pub use params::{StrategyParams, StrategyPreset};
pub use types::{
    Deadline, FixedFocusHours, FocusHours, HeadInfo, SchedNode, SeqInfo, Suggestion, WorkSchedule,
};

/// Compute the ordered list of suggested work slices.
///
/// `root` is the tree of buckets and sequences (a [`SchedNode::Sequence`] root
/// is wrapped in an implicit bucket). The implicit root bucket always has
/// weight `1`; its children are the top-level nodes ordered by position.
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
