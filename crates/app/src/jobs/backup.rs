//! The continuous backup behind the runner's *Backup* job
//! (`docs/spec/07-replication.md`, `docs/spec/12-application.md` §1, §2).
//!
//! The WAL shipper is not a job that starts and stops: it is a task that ticks
//! every second for as long as the app runs, and the status panel draws *its*
//! status ("shipped 3 s ago" / "replication failing: …"). This module is the
//! seam between that task and the runner: [`Backup`] is the port,
//! [`LiveBackup`] the adapter over `autosched-replicate`, and the manual
//! actions of spec 12 §2 — **Back up now**, **Restore…** — go through it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;
use autosched_core::clock::Clock;
use autosched_db::settings::Backup as BackupSettings;
use autosched_replicate::ReplicationConfig;
use autosched_replicate::{Replicator, RestoreReport, Status, generation_of, generations_prefix};
use chrono::{DateTime, Utc};
use object_store::ObjectStore as _;
use sea_orm::DatabaseConnection;
use tokio::sync::watch;

/// The resolved backup configuration: the stored settings plus the two keys
/// from the secret store (spec 12 §2).
///
/// Resolved once per configuration so a run does not read the keyring again,
/// and compared to decide whether the shipper has to be restarted.
#[derive(Clone, PartialEq)]
pub struct BackupSpec {
    settings: BackupSettings,
    access_key: String,
    secret_key: String,
}

impl BackupSpec {
    /// The configuration of a backup whose keys are `access_key` and
    /// `secret_key`.
    pub fn new(settings: BackupSettings, access_key: String, secret_key: String) -> Self {
        Self {
            settings,
            access_key,
            secret_key,
        }
    }

    /// The stored settings (endpoint, region, bucket, prefix, enabled).
    pub fn settings(&self) -> &BackupSettings {
        &self.settings
    }

    /// The S3 access key id (a secret: never logged).
    pub fn access_key(&self) -> &str {
        &self.access_key
    }

    /// The S3 secret access key (a secret: never logged).
    pub fn secret_key(&self) -> &str {
        &self.secret_key
    }
}

impl std::fmt::Debug for BackupSpec {
    /// The keys are secrets: the spec never prints them, not even in a log
    /// line about the backup that uses them.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupSpec")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// One generation of the bucket, with the facts the listing holds about it
/// (spec 07 §Restore): what **Restore…** offers, and what tells one generation
/// from another.
///
/// The id alone does not: two generations of the same second differ only in the
/// random suffix of [`generation_of`](autosched_replicate::generation_of), so a
/// row that names only the id offers nothing to choose on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Generation {
    /// The generation id (`<UTC yyyymmddThhmmss>-<8 hex random>`).
    pub id: String,
    /// When its newest object was written.
    pub newest_at: DateTime<Utc>,
    /// The size of its snapshot (`snapshot.db.zst`), when the listing holds one:
    /// a generation whose snapshot the bucket does not hold has nothing to
    /// restore, and the row does not invent a size for it.
    pub snapshot_bytes: Option<u64>,
}

impl Generation {
    /// A generation with the facts a test stages.
    pub fn new(
        id: impl Into<String>,
        newest_at: DateTime<Utc>,
        snapshot_bytes: Option<u64>,
    ) -> Self {
        Self {
            id: id.into(),
            newest_at,
            snapshot_bytes,
        }
    }
}

/// The WAL shipper of one configuration.
#[async_trait]
pub trait Backup: Send + Sync + 'static {
    /// Start shipping and hand back the status channel (spec 07 §Shipping).
    ///
    /// Idempotent: a second call returns the running shipper's channel. Errors
    /// are reported through the status, so a start without network never
    /// fails.
    async fn start(&self) -> Result<watch::Receiver<Status>>;

    /// Ship what is pending right now — **Back up now** (spec 12 §2).
    async fn ship_now(&self) -> Result<Status>;

    /// Stop shipping (the backup was turned off): ship what is pending first.
    async fn stop(&self);

    /// The generations in the bucket, newest first, with what the listing knows
    /// about them — what **Restore…** offers (spec 07 §Restore).
    async fn generations(&self) -> Result<Vec<Generation>>;

    /// Restore one generation (the newest when `None`) **beside** the database
    /// in use; the run's own start is `started`
    /// (`docs/spec/07-replication.md` §Restore).
    ///
    /// The database in use is left alone: the process that opens the restored
    /// database finishes the restore ([`crate::jobs::finish_pending_restore`]).
    async fn restore(
        &self,
        generation: Option<String>,
        started: DateTime<Utc>,
    ) -> Result<RestoreReport>;
}

/// The real shipper over `autosched-replicate`.
pub struct LiveBackup {
    database_path: PathBuf,
    database: DatabaseConnection,
    store: Arc<dyn object_store::ObjectStore>,
    prefix: String,
    config: ReplicationConfig,
    /// The running shipper, once it was started.
    running: Mutex<Option<autosched_replicate::ReplicatorHandle>>,
}

impl LiveBackup {
    /// A shipper for the database at `database_path`, opened on `database`,
    /// uploading under `prefix` in `store` (spec 07 §Object layout).
    ///
    /// `tick` is how often the WAL is inspected (spec 07: every second); a
    /// test passes a short one so a cycle is observable.
    pub fn new(
        database_path: impl Into<PathBuf>,
        database: DatabaseConnection,
        store: Arc<dyn object_store::ObjectStore>,
        prefix: impl Into<String>,
        clock: Arc<dyn Clock>,
        tick: Duration,
    ) -> Self {
        Self {
            database_path: database_path.into(),
            database,
            store,
            prefix: prefix.into(),
            config: ReplicationConfig {
                clock,
                tick_interval: tick,
                ..ReplicationConfig::default()
            },
            running: Mutex::new(None),
        }
    }
}

#[async_trait]
impl Backup for LiveBackup {
    async fn start(&self) -> Result<watch::Receiver<Status>> {
        let mut running = self
            .running
            .lock()
            .expect("the shipper lock is not poisoned");
        let handle = match running.as_ref() {
            Some(handle) => handle,
            None => {
                let started = Replicator::start(
                    self.database_path.clone(),
                    self.database.clone(),
                    Arc::clone(&self.store),
                    self.prefix.clone(),
                    self.config.clone(),
                );
                running.insert(started)
            }
        };
        Ok(handle.status())
    }

    async fn ship_now(&self) -> Result<Status> {
        // The handle is taken out for the cycle so the lock is not held across
        // the await (a `std::sync::Mutex` is not an async lock).
        let handle = self
            .running
            .lock()
            .expect("the shipper lock is not poisoned")
            .take()
            .ok_or_else(|| anyhow!("the WAL shipper is not running"))?;
        let shipped = handle.ship_now().await;
        *self
            .running
            .lock()
            .expect("the shipper lock is not poisoned") = Some(handle);
        shipped.map_err(|error| anyhow!("a shipping cycle failed: {error}"))
    }

    async fn stop(&self) {
        let handle = self
            .running
            .lock()
            .expect("the shipper lock is not poisoned")
            .take();
        if let Some(handle) = handle {
            handle.shutdown().await;
        }
    }

    /// The generations in the bucket, newest first, each with the facts the
    /// listing holds: its snapshot's size and the time of its newest object
    /// (spec 07 §Restore — the id alone tells two generations of one second
    /// apart by a random suffix).
    async fn generations(&self) -> Result<Vec<Generation>> {
        use futures::TryStreamExt as _;

        let prefix = object_store::path::Path::from(generations_prefix(&self.prefix));
        let objects: Vec<_> = self
            .store
            .list(Some(&prefix))
            .try_collect()
            .await
            .with_context(|| format!("listing {} in the bucket", self.prefix))?;

        let mut generations: BTreeMap<String, Generation> = BTreeMap::new();
        for object in &objects {
            let key = object.location.as_ref();
            let Some(id) = generation_of(key) else {
                continue;
            };
            let snapshot = key == autosched_replicate::snapshot_key(&self.prefix, id);
            let entry = generations
                .entry(id.to_owned())
                .or_insert_with(|| Generation {
                    id: id.to_owned(),
                    newest_at: object.last_modified,
                    snapshot_bytes: None,
                });
            // The listing is not ordered by time: every object of a generation
            // may carry the newest stamp, and the snapshot may be any of them.
            entry.newest_at = entry.newest_at.max(object.last_modified);
            if snapshot {
                entry.snapshot_bytes = Some(object.size);
            }
        }

        // `gen_id` is `<UTC yyyymmddThhmmss>-<8 hex>`, so lexicographic order
        // is time order: newest first.
        Ok(generations.into_values().rev().collect())
    }

    /// Restore one generation (the newest when `None`) **beside** the database
    /// in use, and leave the swap to the start that follows
    /// ([`crate::jobs::finish_pending_restore`]).
    ///
    /// The restore is staged rather than performed here: this process has the
    /// database open and keeps writing to it until it replaces itself, and a
    /// file swapped out from under a live connection pool takes its WAL with it
    /// — the restored database would recover *that* WAL and silently hold the
    /// replaced database's rows (`docs/spec/07-replication.md` §Restore).
    async fn restore(
        &self,
        generation: Option<String>,
        started: DateTime<Utc>,
    ) -> Result<RestoreReport> {
        let staged = autosched_replicate::stage_restore(
            Arc::clone(&self.store),
            &self.prefix,
            generation.as_deref(),
            &self.database_path,
            started,
            self.config.clock.now(),
        )
        .await
        .with_context(|| format!("staging a restore of {}", self.database_path.display()))?;
        Ok(staged.report())
    }
}

/// A shipper a test drives (only compiled for tests and the screenshot runs).
///
/// It keeps the shape of the real one — a status channel, a manual cycle, a
/// list of generations — without a bucket or a WAL file.
#[cfg(any(test, feature = "test-support"))]
pub struct FakeBackup {
    target: PathBuf,
    clock: Arc<dyn Clock>,
    status: watch::Sender<Status>,
    started: Mutex<bool>,
    generations: Mutex<Vec<Generation>>,
    /// What `restore` does: the generation it reports, or the failure it has.
    restore_outcome: Mutex<std::result::Result<String, String>>,
}

#[cfg(any(test, feature = "test-support"))]
impl FakeBackup {
    /// A shipper of `target` whose clock is `clock`.
    pub fn new(target: impl Into<PathBuf>, clock: Arc<dyn Clock>) -> Self {
        Self {
            target: target.into(),
            clock,
            status: watch::channel(Status::default()).0,
            started: Mutex::new(false),
            generations: Mutex::new(Vec::new()),
            restore_outcome: Mutex::new(Ok("20261027T090000-00000000".to_owned())),
        }
    }

    /// Replace the status the panel would see, as a shipping cycle would.
    pub fn report(&self, status: Status) {
        let _ = self.status.send(status);
    }

    /// A successful cycle right now, as the shipper's clock would stamp it.
    pub fn report_shipped(&self) {
        let mut status = self.status.borrow().clone();
        status.last_shipped_at = Some(self.clock.now());
        status.last_error = None;
        self.report(status);
    }

    /// A failed cycle right now.
    pub fn report_failure(&self, message: &str) {
        let mut status = self.status.borrow().clone();
        status.last_error = Some(message.to_owned());
        self.report(status);
    }

    /// The generations **Restore…** will offer.
    pub fn with_generations(self, generations: &[Generation]) -> Self {
        *self
            .generations
            .lock()
            .expect("the generations lock is not poisoned") = generations.to_vec();
        self
    }

    /// Make the next restore fail with `message`.
    pub fn with_restore_failure(self, message: &str) -> Self {
        *self
            .restore_outcome
            .lock()
            .expect("the restore lock is not poisoned") = Err(message.to_owned());
        self
    }

    /// Whether the shipper was started.
    pub fn is_started(&self) -> bool {
        *self
            .started
            .lock()
            .expect("the started lock is not poisoned")
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl Backup for FakeBackup {
    async fn start(&self) -> Result<watch::Receiver<Status>> {
        *self
            .started
            .lock()
            .expect("the started lock is not poisoned") = true;
        Ok(self.status.subscribe())
    }

    async fn ship_now(&self) -> Result<Status> {
        let mut status = self.status.borrow().clone();
        status.last_shipped_at = Some(self.clock.now());
        status.last_error = None;
        self.report(status.clone());
        Ok(status)
    }

    async fn stop(&self) {
        *self
            .started
            .lock()
            .expect("the started lock is not poisoned") = false;
    }

    async fn generations(&self) -> Result<Vec<Generation>> {
        Ok(self
            .generations
            .lock()
            .expect("the generations lock is not poisoned")
            .clone())
    }

    async fn restore(
        &self,
        generation: Option<String>,
        _started: DateTime<Utc>,
    ) -> Result<RestoreReport> {
        match &*self
            .restore_outcome
            .lock()
            .expect("the restore lock is not poisoned")
        {
            Ok(reported) => Ok(RestoreReport {
                generation: generation.unwrap_or_else(|| reported.clone()),
                wal_objects: 1,
                path: self.target.clone(),
            }),
            Err(message) => Err(anyhow!("{message}")),
        }
    }
}
