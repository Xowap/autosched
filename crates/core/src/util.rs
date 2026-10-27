//! Internal numerical helpers shared by the core algorithms.

use chrono::TimeDelta;

/// `duration` expressed in hours, keeping sub-second precision.
pub(crate) fn hours(duration: TimeDelta) -> f64 {
    duration.num_milliseconds() as f64 / 3_600_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_keeps_sub_second_precision() {
        assert_eq!(hours(TimeDelta::minutes(90)), 1.5);
        assert_eq!(hours(TimeDelta::seconds(1)), 1.0 / 3600.0);
        assert_eq!(hours(TimeDelta::zero()), 0.0);
    }
}
