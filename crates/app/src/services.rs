//! The services the whole app runs on (spec 00, "Runtime model").
//!
//! `Services` is the single seam between the GPUI thread and everything that
//! must not run on it: the tokio runtime handle, the open database, the clock,
//! the settings, the secret store, the clients the Settings window tests, and
//! the change-notification channel. The composition root (`main.rs`) and the
//! three test composition roots (`shots`, `testing`, the unit tests) build it
//! and inject it — into `AppView::new` and from there into every child view —
//! so views carry no global state and no `Global` registry.
//!
//! The change channel is an *Observer*: background jobs announce a
//! [`DataChanged`] and every subscribed view reloads.

use std::future::Future;
use std::path::Path;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use sea_orm::DatabaseConnection;
use tokio::runtime::Handle;
use tokio::sync::broadcast;

use autosched_core::clock::Clock;
use autosched_db::Settings;
use autosched_db::secrets::Secrets;

use crate::connections::Connections;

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
    /// Linear or Everhour accounts were added, edited or removed.
    Accounts,
    /// A settings section was saved (spec 12 §2: applied live).
    Settings,
}

/// How many change notifications a slow view may fall behind by.
const EVENT_CHANNEL_CAPACITY: usize = 64;

/// The settings the whole application runs on, shared and replaceable.
///
/// The Settings window saves a section, the store holds the new value and
/// every view reads the current one on its next load: "applied live (jobs
/// restart with the new values; no restart of the app)",
/// `docs/spec/12-application.md` §2.
pub struct SettingsStore {
    current: RwLock<Arc<Settings>>,
}

impl SettingsStore {
    /// A store holding `settings`.
    pub fn new(settings: Settings) -> Self {
        Self {
            current: RwLock::new(Arc::new(settings)),
        }
    }

    /// The settings as they are now.
    ///
    /// The caller gets a snapshot: a save that lands while it works cannot
    /// change the value under it half way through a load.
    pub fn current(&self) -> Arc<Settings> {
        Arc::clone(
            &self
                .current
                .read()
                .expect("the settings lock is not poisoned"),
        )
    }

    /// Replace the settings with `settings`.
    pub fn replace(&self, settings: Settings) {
        *self
            .current
            .write()
            .expect("the settings lock is not poisoned") = Arc::new(settings);
    }
}

impl std::fmt::Debug for SettingsStore {
    /// The settings are not secrets, but they are long; the store names
    /// nothing of them.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SettingsStore")
    }
}

/// Everything a view needs from the application, injected by its parent.
#[derive(Clone)]
pub struct Services {
    runtime: Handle,
    database: DatabaseConnection,
    clock: Arc<dyn Clock>,
    settings: Arc<SettingsStore>,
    secrets: Arc<dyn Secrets>,
    connections: Arc<dyn Connections>,
    /// The file the database was opened from; `None` for an in-memory
    /// database (the tests). About reports it (spec 12 §2).
    database_path: Option<std::path::PathBuf>,
    events: broadcast::Sender<DataChanged>,
}

impl Services {
    /// Build the services from an already running tokio runtime and the
    /// implementations the composition root chose.
    pub fn new(
        runtime: Handle,
        database: DatabaseConnection,
        clock: Arc<dyn Clock>,
        settings: Settings,
        secrets: Arc<dyn Secrets>,
        connections: Arc<dyn Connections>,
    ) -> Self {
        let (events, _receiver) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            runtime,
            database,
            clock,
            settings: Arc::new(SettingsStore::new(settings)),
            secrets,
            connections,
            database_path: None,
            events,
        }
    }

    /// Record where the database was opened from (the composition root knows;
    /// nothing else does).
    pub fn with_database_path(mut self, path: Option<&Path>) -> Self {
        self.database_path = path.map(Path::to_path_buf);
        self
    }

    /// The file the database was opened from, when it is a file.
    pub fn database_path(&self) -> Option<&Path> {
        self.database_path.as_deref()
    }

    /// The open database connection.
    pub fn database(&self) -> &DatabaseConnection {
        &self.database
    }

    /// The settings as they are now (`docs/spec/12-application.md` §2).
    pub fn settings(&self) -> Arc<Settings> {
        self.settings.current()
    }

    /// The store the Settings window saves into.
    pub fn settings_store(&self) -> &Arc<SettingsStore> {
        &self.settings
    }

    /// The secret store: the OS keyring, or a test store in tests.
    pub fn secrets(&self) -> &Arc<dyn Secrets> {
        &self.secrets
    }

    /// The clients the Settings window's Test buttons run.
    pub fn connections(&self) -> &Arc<dyn Connections> {
        &self.connections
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
    use crate::connections::FakeConnections;
    use crate::runtime;
    use autosched_core::clock::FixedClock;
    use autosched_db::secrets::MemorySecrets;
    use chrono::TimeZone as _;

    fn fixed_services() -> Services {
        let clock = Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
                .single()
                .expect("a valid instant"),
        ));
        let runtime = runtime::start().expect("a tokio runtime");
        let database = runtime.block_on(autosched_db::testing::memory_db());
        Services::new(
            runtime,
            database,
            clock,
            Settings::default(),
            Arc::new(MemorySecrets::new()),
            Arc::new(FakeConnections::default()),
        )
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

    #[test]
    fn the_settings_store_hands_out_snapshots() {
        let services = fixed_services();
        let before = services.settings();
        assert_eq!(before.general.timezone, "Europe/Madrid");

        let mut changed = Settings::default();
        changed.general.timezone = "Europe/Paris".to_owned();
        services.settings_store().replace(changed);

        assert_eq!(
            services.settings().general.timezone,
            "Europe/Paris",
            "the new value is what the app runs on"
        );
        assert_eq!(
            before.general.timezone, "Europe/Madrid",
            "a snapshot already handed out does not change under its holder"
        );
    }
}
