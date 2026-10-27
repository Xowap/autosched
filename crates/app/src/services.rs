//! Application-wide services shared through a GPUI global.
//!
//! `Services` is the single seam between the GPUI thread and everything that
//! must not run on it: the tokio runtime handle, the (optional) database
//! connection, the clock, and the change-notification channel that views
//! subscribe to (spec 00, "Runtime model").

use std::future::Future;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use sea_orm::DatabaseConnection;
use tokio::runtime::Handle;
use tokio::sync::broadcast;

use crate::clock::Clock;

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

/// The services every view reads from `cx.global::<Services>()`.
///
/// The database stays `None` until the persistence layer exists; views must
/// handle that case with an empty state rather than assuming data.
pub struct Services {
    runtime: Handle,
    database: Option<DatabaseConnection>,
    clock: Arc<dyn Clock>,
    events: broadcast::Sender<DataChanged>,
}

impl Services {
    /// Build the services from an already running tokio runtime.
    pub fn new(
        runtime: Handle,
        database: Option<DatabaseConnection>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let (events, _receiver) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            runtime,
            database,
            clock,
            events,
        }
    }

    /// Build services with no database, on the process-wide runtime.
    ///
    /// This is the state the app, the headless screenshots and the UI tests
    /// start from: persistence arrives with `connect(...)` in the database
    /// crate, and every view must render a useful empty state until then.
    pub fn without_database(clock: Arc<dyn Clock>) -> anyhow::Result<Self> {
        Ok(Self::new(crate::runtime::shared()?, None, clock))
    }

    /// The tokio runtime every blocking job runs on.
    pub fn runtime(&self) -> &Handle {
        &self.runtime
    }

    /// The database connection, once the persistence layer is wired up.
    pub fn database(&self) -> Option<&DatabaseConnection> {
        self.database.as_ref()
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

impl gpui_kit::Global for Services {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FixedClock;
    use crate::runtime;
    use chrono::TimeZone as _;

    fn fixed_services() -> Services {
        let clock = Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
                .single()
                .expect("a valid instant"),
        ));
        let runtime = runtime::shared().expect("shared runtime");
        Services::new(runtime, None, clock)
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
    fn now_comes_from_the_clock() {
        let services = fixed_services();
        assert_eq!(
            services.now(),
            Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
                .single()
                .expect("a valid instant")
        );
    }

    #[test]
    fn the_database_is_absent_until_wired_up() {
        let services = fixed_services();
        assert!(services.database().is_none());
    }
}
