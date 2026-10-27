//! Fractional ordering helpers used by buckets and placements.
//!
//! Siblings are ordered by an `f64` `position`. Inserting between two
//! neighbours takes the midpoint, so an insertion never has to rewrite the
//! whole list. When the gap is smaller than what an `f64` step can land in (or
//! the two neighbours are out of order) [`between`] fails instead of returning
//! a value one of them already holds, and the caller renumbers the siblings
//! with [`crate::repo::tree::reorder`].

use crate::error::{Error, Result};

/// Distance between two consecutive positions of a freshly renumbered list.
const STEP: f64 = 1.0;

/// Position strictly between `prev` and `next`, mirroring "insert after
/// `prev`" (`next = None`) and "insert before `next`" (`prev = None`).
///
/// Both `None` means the first element of an empty list.
///
/// The result is always *strictly* on the free side of both neighbours: when no
/// `f64` lands there — two neighbours closer than one step apart, an inverted or
/// equal pair, a `prev` at the top of the range — this fails with
/// [`Error::NoSpaceBetween`] rather than return a position a sibling already
/// holds.
pub fn between(prev: Option<f64>, next: Option<f64>) -> Result<f64> {
    let position = match (prev, next) {
        (None, None) => STEP,
        (Some(prev), None) => prev + STEP,
        (None, Some(next)) => next - STEP,
        (Some(prev), Some(next)) if prev < next => prev + (next - prev) / 2.0,
        (Some(_), Some(_)) => return Err(Error::NoSpaceBetween { prev, next }),
    };

    // The arithmetic above rounds: `prev + STEP` is `prev` once the neighbours
    // are closer than an `f64` step, and the midpoint of two adjacent `f64`s is
    // one of them. `is_none_or` also rejects a NaN, which is in no gap.
    let inside = prev.is_none_or(|prev| prev < position) && next.is_none_or(|next| position < next);
    if inside {
        Ok(position)
    } else {
        Err(Error::NoSpaceBetween { prev, next })
    }
}

/// Positions `1.0 ..= len` — used by [`crate::repo::tree::reorder`] to renumber
/// a sibling list when [`between`] runs out of room.
pub fn spaced(len: usize) -> Vec<f64> {
    (1..=len).map(|i| i as f64 * STEP).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn between_two_neighbours() {
        assert_eq!(between(None, None).expect("empty list position"), 1.0);
        assert_eq!(between(Some(2.0), None).expect("append after 2.0"), 3.0);
        assert_eq!(between(None, Some(2.0)).expect("insert before 2.0"), 1.0);
        assert_eq!(
            between(Some(1.0), Some(2.0)).expect("midpoint of 1.0 and 2.0"),
            1.5
        );
    }

    #[test]
    fn between_rejects_inverted_or_empty_gaps() {
        assert!(between(Some(2.0), Some(2.0)).is_err());
        assert!(between(Some(3.0), Some(2.0)).is_err());
        assert!(between(Some(f64::NAN), Some(1.0)).is_err());
        assert!(between(Some(f64::INFINITY), None).is_err());
    }

    #[test]
    fn between_rejects_a_gap_no_f64_lands_in() {
        // The two neighbours are consecutive `f64`s: their midpoint rounds onto
        // one of them, and a position a sibling holds is no position.
        let prev = 1.0_f64;
        let next = f64::from_bits(prev.to_bits() + 1);
        assert!(matches!(
            between(Some(prev), Some(next)),
            Err(Error::NoSpaceBetween { .. })
        ));
        // A step past the last position runs out of room at the top of the
        // range, and before the first one at the bottom.
        assert!(between(Some(f64::MAX), None).is_err());
        assert!(between(None, Some(f64::MIN)).is_err());
    }

    #[test]
    fn renumbering_is_dense_and_ordered() {
        assert_eq!(spaced(0), Vec::<f64>::new());
        assert_eq!(spaced(3), vec![1.0, 2.0, 3.0]);
        // Inserting after a renumber always leaves room.
        assert_eq!(
            between(Some(1.0), Some(2.0)).expect("midpoint of 1.0 and 2.0"),
            1.5
        );
    }
}
