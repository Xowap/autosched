//! Waiting for the next due job, injected (`docs/spec/12-application.md` §5).
//!
//! The runner never calls `tokio::time::sleep` itself: it asks the [`Timer`]
//! it was given. In production that is [`SystemTimer`]; a test injects
//! [`ManualTimer`], which only wakes when the test says so, so a period of
//! "every 5 minutes" is exercised in milliseconds and never races the clock.

use std::time::Duration;

use async_trait::async_trait;

/// Where the runner waits between two wake-ups.
#[async_trait]
pub trait Timer: Send + Sync + 'static {
    /// Wait until the next scheduled wake-up.
    ///
    /// `Some(delay)` is "a job is due in `delay`"; `None` is "nothing is
    /// scheduled" (the caller wakes the future when something is). The caller
    /// cancels the wait when a command arrives, so an implementation may
    /// simply block.
    async fn wait(&self, delay: Option<Duration>);
}

/// The real timer: `tokio::time::sleep`.
pub struct SystemTimer;

#[async_trait]
impl Timer for SystemTimer {
    async fn wait(&self, delay: Option<Duration>) {
        match delay {
            Some(delay) => tokio::time::sleep(delay).await,
            // Nothing is scheduled: a command or a settings change is the only
            // thing that can end this wait, and the runner's `select!` cancels
            // this future when one arrives.
            None => std::future::pending().await,
        }
    }
}

/// A timer the test drives (only compiled for tests and the screenshot runs).
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct ManualTimer {
    /// One permit per released wait; a release with nobody waiting still lets
    /// the next wait through, which keeps a test from racing the runner.
    released: tokio::sync::Notify,
    /// How many waits have started (for a test that wants to be sure the
    /// runner is idle before it releases it).
    waits: std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "test-support"))]
impl ManualTimer {
    /// A timer that never wakes on its own.
    pub fn new() -> Self {
        Self::default()
    }

    /// Wake the runner now.
    pub fn release(&self) {
        self.released.notify_one();
    }

    /// How many waits the runner has started.
    pub fn waits(&self) -> usize {
        self.waits.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Wait until the runner is waiting for the timer.
    pub async fn wait_until_waiting(&self) {
        let target = self.waits() + 1;
        while self.waits() < target {
            tokio::task::yield_now().await;
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl Timer for ManualTimer {
    async fn wait(&self, _delay: Option<Duration>) {
        self.waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.released.notified().await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn the_manual_timer_only_wakes_when_it_is_released() {
        let timer = Arc::new(ManualTimer::new());
        let waiting = {
            let timer = Arc::clone(&timer);
            tokio::spawn(async move { timer.wait(None).await })
        };

        timer.wait_until_waiting().await;
        assert!(!waiting.is_finished(), "nothing released it yet");
        timer.release();
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the released wait ends")
            .unwrap();
    }

    #[tokio::test]
    async fn the_system_timer_wakes_after_the_delay() {
        let start = std::time::Instant::now();
        SystemTimer.wait(Some(Duration::from_millis(10))).await;
        assert!(start.elapsed() >= Duration::from_millis(10));
    }
}
