//! The services the whole app runs on (spec 00, "Runtime model").
//!
//! `Services` is the single seam between the GPUI thread and everything that
//! must not run on it: the tokio runtime handle, the open database, the clock,
//! and the change-notification channel. The composition root (`main.rs`) and
//! the two test composition roots (`shots`, `testing`) build it and inject it —
//! into `AppView::new` and from there into every child view — so views carry
//! no global state and no `Global` registry.
//!
//! The change channel is an *Observer*: background jobs announce a
//! [`DataChanged`] and every subscribed view reloads.

use std::future::Future;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use sea_orm::DatabaseConnection;
use tokio::runtime::Handle;
use tokio::sync::broadcast;

use autosched_core::clock::Clock;
use autosched_db::Config;

/// What changed in the database, so views know whether to reload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DataChanged {
    /// Linear issues and their relations.
    Issues,
    /// Buckets, placements and their ordering.
    Buckets,
    /// Work reports and derived work intervals.
    Work,
    /// Estimates and model artifacts.
    Estimates,
    /// Replication (WAL shipping) state.
    Replication,
    /// The last Linear sync attempt and its result.
    Sync,
}

/// How many change notifications a slow view may fall behind by.
const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Everything a view needs from the application, injected by its parent.
#[derive(Clone)]
pub struct Services {
    runtime: Handle,
    database: DatabaseConnection,
    clock: Arc<dyn Clock>,
    config: Arc<Config>,
    events: broadcast::Sender<DataChanged>,
}

impl Services {
    /// Build the services from an already running tokio runtime, an open
    /// database, the process clock and the loaded configuration.
    pub fn new(
        runtime: Handle,
        database: DatabaseConnection,
        clock: Arc<dyn Clock>,
        config: Arc<Config>,
    ) -> Self {
        let (events, _receiver) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            runtime,
            database,
            clock,
            config,
            events,
        }
    }

    /// The open database connection.
    pub fn database(&self) -> &DatabaseConnection {
        &self.database
    }

    /// The configuration the process loaded (`docs/spec/00-overview.md`
    /// §Configuration).
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The clock the whole application reads "now" from.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// The current instant, in UTC.
    pub fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }

    /// Run `future` on the tokio runtime and hand its result back to GPUI.
    ///
    /// The caller awaits the returned receiver inside `cx.spawn(...)`; nothing
    /// here blocks the GPUI thread.
    pub fn spawn<F, T>(&self, future: F) -> oneshot::Receiver<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        self.runtime.spawn(async move {
            let _ = sender.send(future.await);
        });
        receiver
    }

    /// Listen for database changes. Call once per view, in its constructor.
    pub fn subscribe(&self) -> broadcast::Receiver<DataChanged> {
        self.events.subscribe()
    }

    /// Announce a database change to every subscriber.
    ///
    /// Sending is best effort: with no subscribers yet (startup, tests) the
    /// notification is simply dropped.
    pub fn notify(&self, kind: DataChanged) {
        let _ = self.events.send(kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime;
    use autosched_core::clock::FixedClock;
    use chrono::TimeZone as _;

    fn fixed_services() -> Services {
        let clock = Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
                .single()
                .expect("a valid instant"),
        ));
        let runtime = runtime::start().expect("a tokio runtime");
        let database = runtime.block_on(autosched_db::testing::memory_db());
        Services::new(runtime, database, clock, Arc::new(Config::default()))
    }

    #[test]
    fn spawn_runs_the_future_on_the_runtime() {
        let services = fixed_services();
        let receiver = services.spawn(async { 6 * 7 });

        let value = futures::executor::block_on(receiver).expect("the task completes");
        assert_eq!(value, 42);
    }

    #[test]
    fn notify_reaches_every_subscriber() {
        let services = fixed_services();
        let mut first = services.subscribe();
        let mut second = services.subscribe();

        services.notify(DataChanged::Buckets);

        assert_eq!(
            futures::executor::block_on(first.recv()).expect("first subscriber hears it"),
            DataChanged::Buckets
        );
        assert_eq!(
            futures::executor::block_on(second.recv()).expect("second subscriber hears it"),
            DataChanged::Buckets
        );
    }

    #[test]
    fn notify_without_subscribers_is_not_an_error() {
        let services = fixed_services();
        services.notify(DataChanged::Estimates);
    }

    #[test]
    fn now_comes_from_the_injected_clock() {
        let services = fixed_services();
        assert_eq!(
            services.now(),
            Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
                .single()
                .expect("a valid instant")
        );
    }
}
