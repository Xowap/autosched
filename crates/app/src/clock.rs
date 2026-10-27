//! The wall clock the application reads "now" from.
//!
//! Everything time-dependent goes through [`Clock`] so tests can freeze time
//! and the app can replay a fixed instant with `AUTOSCHED_NOW` (spec 09,
//! `--demo`). `autosched-core` gets the canonical clock abstraction in a later
//! task; `app` only needs the trait, so it lives here until then.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use chrono::{DateTime, Utc};

/// The environment variable that freezes "now" for the whole process.
pub const NOW_ENV: &str = "AUTOSCHED_NOW";

/// Reads the current instant.
///
/// Implementations are shared through `Arc<dyn Clock>` inside
/// `Services`, so they must be `Send + Sync`.
pub trait Clock: Send + Sync + 'static {
    /// The current instant, always in UTC.
    fn now(&self) -> DateTime<Utc>;
}

/// The real system clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// A clock frozen at one instant.
#[derive(Clone, Copy, Debug)]
pub struct FixedClock {
    now: DateTime<Utc>,
}

impl FixedClock {
    /// Freeze the clock at `now`.
    pub fn new(now: DateTime<Utc>) -> Self {
        Self { now }
    }
}

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.now
    }
}

/// Build the clock for the given `AUTOSCHED_NOW` value.
///
/// `None` (the variable is unset) means the system clock; anything else must be
/// an RFC 3339 timestamp, with or without a local offset.
pub fn clock_from(value: Option<&str>) -> Result<Arc<dyn Clock>> {
    let Some(value) = value else {
        return Ok(Arc::new(SystemClock));
    };

    let parsed = DateTime::parse_from_rfc3339(value.trim())
        .with_context(|| format!("{NOW_ENV} must be an RFC 3339 timestamp, got {value:?}"))?;

    Ok(Arc::new(FixedClock::new(parsed.with_timezone(&Utc))))
}

/// Build the clock from the process environment.
pub fn clock_from_env() -> Result<Arc<dyn Clock>> {
    match std::env::var(NOW_ENV) {
        Ok(value) => clock_from(Some(&value)),
        Err(std::env::VarError::NotPresent) => clock_from(None),
        Err(error) => Err(error).with_context(|| format!("{NOW_ENV} is not valid UTF-8")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    #[test]
    fn system_clock_reports_the_current_instant() {
        let before = Utc::now();
        let now = SystemClock.now();
        let after = Utc::now();
        assert!(before <= now && now <= after);
    }

    #[test]
    fn fixed_clock_always_reports_the_same_instant() {
        let instant = Utc
            .with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
            .single()
            .expect("a valid instant");
        let clock = FixedClock::new(instant);
        assert_eq!(clock.now(), instant);
        assert_eq!(clock.now(), instant);
    }

    #[test]
    fn offset_timestamps_are_normalised_to_utc() {
        let clock =
            clock_from(Some("2026-10-27T10:00:00+01:00")).expect("a valid RFC 3339 timestamp");
        assert_eq!(
            clock.now(),
            Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
                .single()
                .expect("a valid instant")
        );
    }

    #[test]
    fn unset_now_uses_the_system_clock() {
        let clock = clock_from(None).expect("the system clock");
        assert!(clock.now() <= Utc::now());
    }

    #[test]
    fn invalid_now_is_an_error_that_names_the_variable() {
        let error = clock_from(Some("not a date"))
            .err()
            .expect("an invalid timestamp is an error");
        let message = format!("{error:#}");
        assert!(message.contains(NOW_ENV), "message was {message:?}");
        assert!(message.contains("not a date"), "message was {message:?}");
    }
}
