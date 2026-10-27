//! Placement order: where a newly placed sequence lands in a bucket's queue
//! (`docs/spec/04-scheduling.md` §Placement order).
//!
//! The queue of a bucket is the user's order (`position`, spec 04 §Inputs); a
//! sequence that arrives from triage — assigned, or dropped on a bucket row —
//! is the only thing Linear priority still decides: it is inserted by priority
//! among that bucket's sequences, and keeps arrival order among equals.

use crate::issue::priority_rank;

/// The step between two consecutive positions, the convention of
/// `autosched_db::position`.
const STEP: f64 = 1.0;

/// The slot a sequence of `priority` takes among `siblings`: the index it is
/// inserted at.
///
/// `siblings` are the children of one bucket in queue order: the position of
/// each child and, for a placed sequence, the priority of its work sequence
/// (`0` = none, `1` = urgent, spec 04 `SeqInfo::priority`); `None` for a child
/// bucket, which the comparison ignores. The sequence lands just before the
/// first sibling of *strictly lower* priority — Urgent > High > Medium > Low >
/// None — and after every sibling when there is none, so an Urgent ticket goes
/// near the top of the queue, a no-priority one at the bottom, and equal
/// priorities keep arrival order.
///
/// This is the rule itself, and it reads no position: a caller that writes the
/// position of the slot (`autosched_db::position::between` of the neighbours
/// `siblings[index - 1]` and `siblings[index]`, the fallible form of the
/// arithmetic of [`insertion_position`]) needs the *slot*, not a number an
/// `f64` may not be able to tell apart from a neighbour.
pub fn insertion_index(siblings: &[(f64, Option<u8>)], priority: u8) -> usize {
    let rank = priority_rank(priority);
    siblings
        .iter()
        .position(|(_, sibling)| sibling.is_some_and(|sibling| priority_rank(sibling) > rank))
        .unwrap_or(siblings.len())
}

/// Position at which a sequence of `priority` is inserted among `siblings` —
/// the spec's `insertion_position` of 04 §Placement order: the slot
/// [`insertion_index`] picks, in the `position::between` convention.
///
/// The result is a midpoint, a step before the first child or a step after the
/// last. It is a midpoint of numbers, not a position that is known to be free:
/// the children of a bucket share one position space and the gap between two of
/// them can be too small for an `f64` to land in, which is why the caller
/// writes `autosched_db::position::between` of the same two neighbours — the
/// fallible form of the arithmetic here (the caller then renumbers the
/// siblings).
pub fn insertion_position(siblings: &[(f64, Option<u8>)], priority: u8) -> f64 {
    let index = insertion_index(siblings, priority);
    between(
        index.checked_sub(1).map(|before| siblings[before].0),
        siblings.get(index).map(|(position, _)| *position),
    )
}

/// The midpoint convention of `autosched_db::position::between`.
fn between(prev: Option<f64>, next: Option<f64>) -> f64 {
    match (prev, next) {
        (None, None) => STEP,
        (Some(prev), None) => prev + STEP,
        (None, Some(next)) => next - STEP,
        (Some(prev), Some(next)) => prev + (next - prev) / 2.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The position the convention asks for: a midpoint between the neighbours
    /// it lands between, a step before the first child and after the last.
    /// (The ordering rules are the required tests of
    /// `crates/core/tests/schedule.rs`.)
    #[test]
    fn positions_follow_the_between_convention() {
        // An empty bucket: the first position.
        assert_eq!(insertion_position(&[], 3), 1.0);
        // Before the first child: `between(None, Some(first))`.
        assert_eq!(insertion_position(&[(2.0, Some(3))], 1), 1.0);
        // Between two children: the midpoint.
        assert_eq!(
            insertion_position(&[(2.0, Some(1)), (3.0, Some(5))], 3),
            2.5
        );
        // After the last one: a step past it.
        assert_eq!(insertion_position(&[(2.0, Some(1))], 0), 3.0);
    }
}
