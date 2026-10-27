//! Fractional ordering helpers used by buckets and placements.
//!
//! Siblings are ordered by an `f64` `position`. Inserting between two
//! neighbours takes the midpoint, so an insertion never has to rewrite the
//! whole list. When the gap gets too small (or the two neighbours are out of
//! order) [`between`] fails and the caller renumbers the siblings with
//! [`crate::repo::buckets::reorder`] / [`crate::repo::placements::reorder`].

use crate::error::{Error, Result};

/// Distance between two consecutive positions of a freshly renumbered list.
pub const STEP: f64 = 1.0;

/// Position to append an element after `last` (the largest position among the
/// target's children), or the first position when the list is empty.
pub fn append(last: Option<f64>) -> f64 {
    last.map_or(STEP, |last| last + STEP)
}

/// Position strictly between `prev` and `next`, mirroring "insert after
/// `prev`" (`next = None`) and "insert before `next`" (`prev = None`).
///
/// Both `None` means the first element of an empty list.
pub fn between(prev: Option<f64>, next: Option<f64>) -> Result<f64> {
    let position = match (prev, next) {
        (None, None) => STEP,
        (Some(prev), None) => prev + STEP,
        (None, Some(next)) => next - STEP,
        (Some(prev), Some(next)) => {
            if !matches!(prev.partial_cmp(&next), Some(std::cmp::Ordering::Less)) {
                return Err(Error::NoSpaceBetween { prev, next });
            }
            prev + (next - prev) / 2.0
        }
    };

    if position.is_finite() {
        Ok(position)
    } else {
        Err(Error::NoSpaceBetween {
            prev: prev.unwrap_or(f64::NAN),
            next: next.unwrap_or(f64::NAN),
        })
    }
}

/// Positions `1.0 ..= len` — used to renumber a sibling list after a reorder
/// or when [`between`] runs out of room.
pub fn spaced(len: usize) -> Vec<f64> {
    (1..=len).map(|i| i as f64 * STEP).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_after_last() {
        assert_eq!(append(None), 1.0);
        assert_eq!(append(Some(4.0)), 5.0);
    }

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
