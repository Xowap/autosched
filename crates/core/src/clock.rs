//! Time source used everywhere `now` is needed (`docs/spec/00-overview.md`
//! §Runtime model).
//!
//! `autosched-core` itself never reads the wall clock: algorithms take `now`
//! as a parameter. The binary injects a [`Clock`] into its services so that
//! `AUTOSCHED_NOW` can freeze time in tests, screenshots and the demo mode.

use std::sync::RwLock;

use chrono::{DateTime, Duration, Utc};

/// The only way the application reads the current time.
pub trait Clock: Send + Sync + 'static {
    /// The current instant, always in UTC.
    fn now(&self) -> DateTime<Utc>;
}

/// The real system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl SystemClock {
    /// A new system clock.
    pub fn new() -> Self {
        Self
    }
}

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// A clock frozen at a given instant; used by tests, screenshots and
/// `AUTOSCHED_NOW`.
#[derive(Debug)]
pub struct FixedClock {
    now: RwLock<DateTime<Utc>>,
}

impl FixedClock {
    /// A clock that always returns `now`.
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            now: RwLock::new(now),
        }
    }

    /// Parses an RFC3339 timestamp (as `AUTOSCHED_NOW` provides it) and
    /// normalises it to UTC.
    pub fn from_rfc3339(value: &str) -> Result<Self, chrono::ParseError> {
        let parsed = DateTime::parse_from_rfc3339(value)?;
        Ok(Self::new(parsed.with_timezone(&Utc)))
    }

    /// Moves the frozen instant.
    pub fn set(&self, now: DateTime<Utc>) {
        *self.write() = now;
    }

    /// Advances the frozen instant.
    pub fn advance(&self, by: Duration) {
        let mut guard = self.write();
        *guard += by;
    }

    fn read(&self) -> DateTime<Utc> {
        *self.now.read().unwrap_or_else(|error| error.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, DateTime<Utc>> {
        self.now.write().unwrap_or_else(|error| error.into_inner())
    }
}

impl From<DateTime<Utc>> for FixedClock {
    fn from(now: DateTime<Utc>) -> Self {
        Self::new(now)
    }
}

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.read()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn instant(year: i32, month: u32, day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, hour, 0, 0)
            .single()
            .expect("valid instant")
    }

    #[test]
    fn fixed_clock_returns_the_frozen_instant() {
        let clock = FixedClock::new(instant(2026, 10, 27, 10));
        assert_eq!(clock.now(), instant(2026, 10, 27, 10));
        // Stable across calls.
        assert_eq!(clock.now(), clock.now());
    }

    #[test]
    fn fixed_clock_can_be_moved() {
        let clock = FixedClock::new(instant(2026, 10, 27, 10));
        clock.advance(Duration::hours(3));
        assert_eq!(clock.now(), instant(2026, 10, 27, 13));
        clock.set(instant(2026, 1, 1, 0));
        assert_eq!(clock.now(), instant(2026, 1, 1, 0));
    }

    #[test]
    fn fixed_clock_parses_rfc3339_with_an_offset() {
        let clock = FixedClock::from_rfc3339("2026-10-27T10:00:00+01:00").expect("valid timestamp");
        assert_eq!(clock.now(), instant(2026, 10, 27, 9));
        assert!(FixedClock::from_rfc3339("not a timestamp").is_err());
    }

    #[test]
    fn fixed_clock_is_usable_behind_a_trait_object() {
        let clock: Box<dyn Clock> = Box::new(FixedClock::new(instant(2026, 10, 27, 10)));
        assert_eq!(clock.now(), instant(2026, 10, 27, 10));
    }

    #[test]
    fn system_clock_returns_plausible_utc_times() {
        let clock = SystemClock::new();
        let before = Utc::now();
        let now = clock.now();
        let after = Utc::now();
        assert!(now >= before && now <= after);
        assert_eq!(now.timezone(), Utc);
    }
}
