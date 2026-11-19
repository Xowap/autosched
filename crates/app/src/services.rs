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
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use sea_orm::DatabaseConnection;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, watch};

use autosched_core::clock::Clock;
use autosched_db::Settings;
use autosched_db::secrets::Secrets;

use crate::connections::Connections;
use crate::jobs::runner::{JobDeps, JobRunner, ReopenRequest};
use crate::jobs::{JobClients, Timer};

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
    /// Snoozed tickets (spec 03 §Snoozed tickets).
    Snoozes,
    /// Replication (WAL shipping) state.
    Replication,
    /// The last Linear sync attempt and its result.
    Sync,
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

/// What only the composition root knows about this process: where its files
/// are, which clients its background jobs talk to and where they wait.
///
/// It is built once, in `main.rs` (or by a test's composition root), and
/// injected — the rest of the application never reads an environment variable
/// and never builds a concrete client.
pub struct Process {
    /// The file the database was opened from; `None` for an in-memory
    /// database (the tests). About reports it (spec 12 §2) and the WAL
    /// shipper needs it (spec 07).
    database_path: Option<PathBuf>,
    /// The user's home directory: `~` in the settings is expanded against it.
    home: PathBuf,
    /// The XDG data directory; the work reports live under it (spec 05 §1).
    data_dir: PathBuf,
    /// The XDG config directory (`~/.config`): OpenCode's plugin directory is
    /// under it (spec 05 §3).
    config_dir: PathBuf,
    /// The clients the background jobs run against.
    clients: Arc<dyn JobClients>,
    /// Where the runner waits between two wake-ups.
    timer: Arc<dyn Timer>,
    /// Whether the process should reopen its database (a restore).
    reopen: Arc<ReopenRequest>,
    /// Whether this process is `--demo` (`docs/spec/09-testing.md` §Demo
    /// dataset): what the views may offer then is the demo's business — a
    /// restore cannot reopen a throwaway database, and a machine is never asked
    /// to run anything.
    demo: bool,
}

impl Process {
    /// The process of the running application: the real clients and the real
    /// timer.
    pub fn live(
        database_path: Option<PathBuf>,
        home: PathBuf,
        data_dir: PathBuf,
        config_dir: PathBuf,
    ) -> Self {
        Self {
            database_path,
            home,
            data_dir,
            config_dir,
            clients: Arc::new(crate::jobs::LiveJobClients::live()),
            timer: Arc::new(crate::jobs::SystemTimer),
            reopen: Arc::new(ReopenRequest::new()),
            demo: false,
        }
    }

    /// The process of `--demo`: its database and its directories are the
    /// throwaway ones the composition root made, its keyring is its own, and
    /// its work-report actions run on a machine that runs nothing
    /// (`crate::machines::DemoShell`).
    ///
    /// It names no database file: the demo's database is a temporary one the
    /// user has no reason to open — or to restore, which is why the window
    /// offers neither (spec 09 §Demo dataset).
    pub fn demo(home: PathBuf, data_dir: PathBuf, config_dir: PathBuf) -> Self {
        Self {
            database_path: None,
            home,
            data_dir,
            config_dir,
            clients: Arc::new(crate::jobs::LiveJobClients::demo()),
            timer: Arc::new(crate::jobs::SystemTimer),
            reopen: Arc::new(ReopenRequest::new()),
            demo: true,
        }
    }

    /// A process whose jobs reach local fakes instead of the network (the
    /// tests and the screenshot runs).
    pub fn with_jobs(
        database_path: Option<PathBuf>,
        home: PathBuf,
        data_dir: PathBuf,
        config_dir: PathBuf,
        clients: Arc<dyn JobClients>,
        timer: Arc<dyn Timer>,
    ) -> Self {
        Self {
            database_path,
            home,
            data_dir,
            config_dir,
            clients,
            timer,
            reopen: Arc::new(ReopenRequest::new()),
            demo: false,
        }
    }

    /// The same process, as `--demo` (`docs/spec/09-testing.md` §Demo
    /// dataset): the UI tests drive the demo's own rules — a restore it cannot
    /// reopen, a machine it never asks anything — with their fakes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn as_demo(mut self) -> Self {
        self.demo = true;
        self
    }

    /// The file the database was opened from.
    pub fn database_path(&self) -> Option<&Path> {
        self.database_path.as_deref()
    }

    /// The flag that says the process should reopen its database and start
    /// again (spec 12 §2: a restore "reopens").
    pub fn reopen(&self) -> Arc<ReopenRequest> {
        Arc::clone(&self.reopen)
    }

    /// The user's home directory, which `~` in the settings expands against.
    pub fn home(&self) -> &Path {
        &self.home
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
    jobs: Arc<JobRunner>,
    /// The clients the background jobs reach the outside world through
    /// (`docs/spec/11-everhour-export.md` §3b: the export preview reads what
    /// the export job will post to).
    clients: Arc<dyn JobClients>,
    /// The file the database was opened from; `None` for an in-memory
    /// database (the tests). About reports it (spec 12 §2).
    database_path: Option<PathBuf>,
    /// The user's home directory: `~` in the settings is expanded against it
    /// (the excluded report directories of spec 05 §6 rule 0, the paths
    /// About shows).
    home: PathBuf,
    /// The XDG config directory: OpenCode keeps its plugins under it
    /// (spec 05 §3).
    config_dir: PathBuf,
    /// The XDG data directory: the work reports live under it (spec 05 §1),
    /// and with them the heartbeat a loaded plugin writes (spec 05 §3). The
    /// **Start working** command appends this machine's own manual events
    /// there too (spec 08 §Quick actions).
    data_dir: PathBuf,
    events: broadcast::Sender<DataChanged>,
    /// The configuration generation the background jobs watch (spec 12 §2).
    config: watch::Sender<u64>,
    /// Whether this process is `--demo` (`docs/spec/09-testing.md` §Demo
    /// dataset): what the views may offer then is the demo's business.
    demo: bool,
}

impl Services {
    /// Build the services from an already running tokio runtime and the
    /// implementations the composition root chose.
    ///
    /// The background jobs of spec 12 §5 start here, on the runtime, with the
    /// clients, the timer and the paths the process carries.
    pub fn new(
        runtime: Handle,
        database: DatabaseConnection,
        clock: Arc<dyn Clock>,
        settings: Settings,
        secrets: Arc<dyn Secrets>,
        connections: Arc<dyn Connections>,
        process: Process,
    ) -> Self {
        let (events, _receiver) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (config, config_receiver) = watch::channel(0_u64);
        let settings_store = Arc::new(SettingsStore::new(settings));

        // The same clients the jobs use: the export preview plans against what
        // the export job will post to (spec 11 §3b).
        let clients = Arc::clone(&process.clients);
        let jobs = crate::jobs::runner::start(
            JobDeps {
                database: database.clone(),
                database_path: process.database_path.clone(),
                home: process.home.clone(),
                data_dir: process.data_dir.clone(),
                config_dir: process.config_dir.clone(),
                settings: Arc::clone(&settings_store),
                secrets: Arc::clone(&secrets),
                clock: Arc::clone(&clock),
                changes: events.clone(),
                config: config_receiver,
                clients: process.clients,
                timer: process.timer,
                reopen: Arc::clone(&process.reopen),
            },
            &runtime,
        );

        Self {
            runtime,
            database,
            clock,
            settings: settings_store,
            secrets,
            connections,
            jobs,
            clients,
            database_path: process.database_path,
            home: process.home,
            config_dir: process.config_dir,
            data_dir: process.data_dir,
            events,
            config,
            demo: process.demo,
        }
    }

    /// The user's home directory, which `~` in the settings expands against
    /// (`docs/spec/12-application.md` §2: the excluded report directories of
    /// spec 05 §6 rule 0 are stored with a `~`).
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The file the database was opened from, when it is a file.
    pub fn database_path(&self) -> Option<&Path> {
        self.database_path.as_deref()
    }

    /// Whether this process is `--demo` (`docs/spec/09-testing.md` §Demo
    /// dataset).
    ///
    /// It answers what the views may offer: a demo runs on values of its own —
    /// a throwaway database it could not reopen from a restore, a machine it
    /// never asks to run anything.
    pub fn is_demo(&self) -> bool {
        self.demo
    }

    /// The XDG config directory OpenCode's plugins live under (spec 05 §3).
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// The XDG data directory the work reports live under (spec 05 §1): the
    /// local machine's report tree, where a loaded plugin writes its heartbeat
    /// (spec 05 §3) and where **Start working** appends this machine's manual
    /// events (spec 08 §Quick actions).
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The background jobs of spec 12 §5.
    pub fn jobs(&self) -> &Arc<JobRunner> {
        &self.jobs
    }

    /// The clients the jobs reach the outside world through
    /// (`docs/spec/11-everhour-export.md` §3b).
    pub fn clients(&self) -> Arc<dyn JobClients> {
        Arc::clone(&self.clients)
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
        // A settings save is also the signal the background jobs rebuild their
        // job set on (spec 12 §2: "jobs restart with the new values; no restart
        // of the app"), so it moves a counter of its own rather than making the
        // runner watch the change channel it announces on.
        if kind == DataChanged::Settings {
            self.config
                .send_modify(|generation| *generation = generation.wrapping_add(1));
        }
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
        let process = Process::with_jobs(
            None,
            std::env::temp_dir(),
            std::env::temp_dir(),
            std::env::temp_dir(),
            Arc::new(crate::jobs::FakeJobClients::new(
                "http://127.0.0.1:9/graphql",
                Arc::new(crate::jobs::FakeBackup::new(
                    std::env::temp_dir().join("autosched-services-test.db"),
                    Arc::clone(&clock) as Arc<dyn Clock>,
                )),
            )),
            Arc::new(crate::jobs::ManualTimer::new()),
        );
        Services::new(
            runtime,
            database,
            clock,
            Settings::default(),
            Arc::new(MemorySecrets::new()),
            Arc::new(FakeConnections::default()),
            process,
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
