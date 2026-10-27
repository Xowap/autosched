//! The shipper task (`docs/spec/07-replication.md` §Shipping algorithm).
//!
//! One generation is a full snapshot of the database plus the WAL frames
//! written after it:
//!
//! * every process start (and every generation rollover) begins a new
//!   generation: `PRAGMA wal_checkpoint(TRUNCATE)` moves the live WAL into the
//!   database file, the file is copied, and the copy is uploaded as
//!   `snapshot.db.zst` together with `meta.json` and `latest.json`;
//! * every tick reads the `-wal` file, verifies the frames (salts and the
//!   cumulative checksum chain) and uploads the WAL header plus the frames that
//!   are new since the previous object, up to **and including the last commit
//!   frame**, as the next `wal/<seq>` object. What is already shipped is never
//!   uploaded again, and frames of an open (or torn) transaction are never
//!   shipped. The objects of one WAL run are contiguous byte ranges of the WAL,
//!   so restore replays them in `seq` order, continuing the checksum chain from
//!   one object to the next (see `crate::restore`);
//! * a checkpoint runs when the WAL grew past `checkpoint_bytes` or
//!   `checkpoint_interval` elapsed *and* every committed frame is on S3;
//! * SQLite resets the WAL on a checkpoint (new salts, frames start at offset
//!   32 again): the shipper notices the new header and keeps shipping into the
//!   same generation;
//! * because we own every checkpoint, a change to the database file itself
//!   means somebody else checkpointed the WAL (or rewrote the file): committed
//!   frames may then be in the database file without ever having been in a WAL
//!   we read, so the next cycle starts a new generation instead of continuing
//!   with a snapshot that lost rows;
//! * the generation rolls over after `generation_interval` to bound restore
//!   time, and retention keeps the last `retention_generations`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use autosched_core::clock::{Clock, SystemClock};
use chrono::{DateTime, Utc};
use object_store::ObjectStore;
use sea_orm::DatabaseConnection;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::compress;
use crate::error::{Error, Result};
use crate::layout::{self, GenerationMeta, Latest};
use crate::store;
use crate::wal::{self, WalHeader, WalRun, WalScan};

/// Shipping policy: how often we look at the WAL, when we checkpoint, when
/// the generation rolls over and how much history we keep.
///
/// This is *not* the `[replication]` config of `docs/spec/00-overview.md`
/// (`autosched_db::config::ReplicationConfig`): the endpoint, bucket,
/// credentials and auth are used by the composition root to build the
/// [`ObjectStore`] it injects here.
#[derive(Clone)]
pub struct ReplicationConfig {
    /// The only time source used for generation ids, timestamps and
    /// generation age.
    pub clock: Arc<dyn Clock>,
    /// How often the WAL is inspected.
    pub tick_interval: Duration,
    /// Upper bound between two checkpoints.
    pub checkpoint_interval: Duration,
    /// Checkpoint as soon as the WAL is larger than this.
    pub checkpoint_bytes: u64,
    /// A generation is rolled over after this long.
    pub generation_interval: Duration,
    /// How many generations to keep (the newest ones; at least one).
    pub retention_generations: usize,
    /// First retry delay after a failed cycle; doubles up to `retry_max`.
    pub retry_initial: Duration,
    /// Longest retry delay.
    pub retry_max: Duration,
}

impl Default for ReplicationConfig {
    fn default() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            tick_interval: Duration::from_secs(1),
            checkpoint_interval: Duration::from_secs(600),
            checkpoint_bytes: 4 * 1024 * 1024,
            generation_interval: Duration::from_secs(24 * 60 * 60),
            retention_generations: 7,
            retry_initial: Duration::from_secs(5),
            retry_max: Duration::from_secs(60),
        }
    }
}

/// What the shipper is doing, for the status bar of `docs/spec/08-ui.md`
/// (`Replicated 3s ago` / `Replication failing: <err>`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// The generation being shipped, once the first snapshot is uploaded.
    pub generation: Option<String>,
    /// End of the last cycle that succeeded (even one that shipped nothing).
    pub last_shipped_at: Option<DateTime<Utc>>,
    /// Error of the last failed cycle, cleared by the next successful one.
    pub last_error: Option<String>,
}

/// Factory for the shipping task.
pub struct Replicator;

impl Replicator {
    /// Spawns the shipping task for the database at `db_path`, opened on
    /// `conn`, uploading under `prefix` in `store`.
    ///
    /// The task is the only one that may checkpoint this database (it calls
    /// `PRAGMA wal_checkpoint(TRUNCATE)`), and it does so through `conn`.
    /// Errors are reported through [`ReplicatorHandle::status`] and retried
    /// with backoff, so starting without network never fails.
    pub fn start(
        db_path: impl Into<PathBuf>,
        conn: DatabaseConnection,
        store: Arc<dyn ObjectStore>,
        prefix: impl Into<String>,
        config: ReplicationConfig,
    ) -> ReplicatorHandle {
        let (status_tx, status_rx) = watch::channel(Status::default());
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        let shipper = Shipper {
            db_path: db_path.into(),
            conn,
            store,
            prefix: prefix.into(),
            config,
            generation: None,
            wal: WalState::default(),
            database: None,
            last_checkpoint: Instant::now(),
            backoff: Duration::ZERO,
            next_attempt: Instant::now(),
            status: Status::default(),
        };
        let task = tokio::spawn(shipper.run(commands_rx, status_tx));
        ReplicatorHandle {
            status: status_rx,
            commands: commands_tx,
            task,
        }
    }
}

/// The running shipping task.
pub struct ReplicatorHandle {
    status: watch::Receiver<Status>,
    commands: mpsc::UnboundedSender<Command>,
    task: JoinHandle<()>,
}

impl ReplicatorHandle {
    /// The status channel; `borrow()` gives the current [`Status`], and
    /// `changed()` wakes the UI when it moves.
    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    /// Runs one shipping cycle right now (ignoring the retry backoff) and
    /// returns the resulting status, or the error of that cycle.
    pub async fn ship_now(&self) -> Result<Status> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Ship { reply })
            .map_err(|_| Error::TaskGone)?;
        answer.await.map_err(|_| Error::TaskGone)?
    }

    /// Ships what is pending and stops the task.
    pub async fn shutdown(self) {
        let (reply, answer) = oneshot::channel();
        if self.commands.send(Command::Shutdown { reply }).is_ok() {
            let _ = answer.await;
        }
        let _ = self.task.await;
    }
}

enum Command {
    Ship {
        reply: oneshot::Sender<Result<Status>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// The generation currently being written.
struct Generation {
    id: String,
    created_at: DateTime<Utc>,
    /// Number of the next `wal/<seq>` object.
    seq: u64,
}

/// A generation found in the bucket.
struct StoredGeneration {
    id: String,
    /// When its most recent object was written to.
    written_at: DateTime<Utc>,
}

/// What we know about the WAL file we are following.
#[derive(Debug)]
struct WalState {
    /// The WAL run (page size + salts) we last saw frames of.
    run: Option<WalRun>,
    /// Offset just past the frames already uploaded for `run`.
    shipped_end: u64,
    /// Offset just past the last commit frame we saw in `run`.
    seen_commit_end: u64,
}

impl Default for WalState {
    /// "No WAL: nothing beyond a header exists or is shipped yet", which is
    /// also what a generation start and a checkpoint reset to.
    fn default() -> Self {
        Self {
            run: None,
            shipped_end: wal::HEADER_SIZE as u64,
            seen_commit_end: wal::HEADER_SIZE as u64,
        }
    }
}
struct Shipper {
    db_path: PathBuf,
    conn: DatabaseConnection,
    store: Arc<dyn ObjectStore>,
    prefix: String,
    config: ReplicationConfig,
    generation: Option<Generation>,
    wal: WalState,
    /// State of the database file as of our last checkpoint/snapshot: any
    /// other change to it means somebody else checkpointed the WAL.
    database: Option<DatabaseStamp>,
    last_checkpoint: Instant,
    backoff: Duration,
    next_attempt: Instant,
    status: Status,
}

/// When the live database file was last written and how long it is.
///
/// In WAL mode the main file only changes when the WAL is checkpointed into
/// it, and this task owns every checkpoint: a different stamp therefore means a
/// checkpoint we did not run. That is the one case where committed rows can
/// disappear without a trace — the WAL header check cannot see frames that were
/// written *and* checkpointed away between two ticks — so it must start a new
/// generation. Measured once per tick, on the file only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DatabaseStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

impl Shipper {
    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        status: watch::Sender<Status>,
    ) {
        let mut ticker = tokio::time::interval(self.config.tick_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if Instant::now() >= self.next_attempt {
                        let _ = self.cycle(&status).await;
                    }
                }
                command = commands.recv() => match command {
                    Some(Command::Ship { reply }) => {
                        let result = self.cycle(&status).await;
                        let _ = reply.send(result);
                    }
                    Some(Command::Shutdown { reply }) => {
                        // Ship whatever is still pending before the pool (and
                        // with it the WAL) is closed.
                        let _ = self.cycle(&status).await;
                        let _ = reply.send(());
                        break;
                    }
                    None => {
                        let _ = self.cycle(&status).await;
                        break;
                    }
                },
            }
        }
    }

    /// One cycle: make sure a generation exists, ship the committed frames,
    /// then roll the generation over or checkpoint if it is time.
    async fn cycle(&mut self, status: &watch::Sender<Status>) -> Result<Status> {
        match self.run_cycle().await {
            Ok(()) => {
                self.backoff = self.config.retry_initial;
                self.status.last_shipped_at = Some(self.config.clock.now());
                self.status.last_error = None;
                let _ = status.send(self.status.clone());
                Ok(self.status.clone())
            }
            Err(error) => {
                // Doubling uses the error still on the status: it is cleared by
                // every successful cycle.
                self.backoff = if self.status.last_error.is_some() {
                    self.backoff.saturating_mul(2).min(self.config.retry_max)
                } else {
                    self.config.retry_initial
                };
                self.next_attempt = Instant::now() + self.backoff;
                self.status.last_error = Some(error.to_string());
                tracing::warn!(error = %error, retry_in = ?self.backoff, "replication failed");
                let _ = status.send(self.status.clone());
                Err(error)
            }
        }
    }

    async fn run_cycle(&mut self) -> Result<()> {
        if self.generation.is_none() {
            return self.begin_generation().await;
        }

        let observation = self.observe().await?;
        if observation.needs_new_generation {
            // Committed frames we never uploaded are gone from the WAL (a
            // checkpoint we did not run, or a WAL run that restarted): the
            // snapshot we are about to take is the only safe base.
            tracing::warn!("the wal moved under us; starting a new generation");
            return self.begin_generation().await;
        }
        self.ship(&observation).await?;

        if self.rollover_due() {
            tracing::info!(generation = ?self.status.generation, "rolling the replication generation");
            return self.begin_generation().await;
        }
        if self.checkpoint_due(&observation) {
            self.checkpoint().await?;
        }
        Ok(())
    }

    /// Reads and verifies the WAL, and compares it with what we shipped.
    async fn observe(&mut self) -> Result<Observation> {
        // Checked first and never refreshed here: a write to the database
        // file that we did not do is detected on this tick or the next one.
        let stamp = self.database_stamp().await;
        let file_changed = stamp.is_some() && stamp != self.database;

        let bytes = match tokio::fs::read(self.wal_path()).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(source) => {
                return Err(Error::Io {
                    path: self.wal_path(),
                    source,
                });
            }
        };
        if bytes.len() < wal::HEADER_SIZE {
            // No WAL (yet): SQLite truncated it at a checkpoint, or is
            // creating the file right now.
            let unshipped = self.wal.seen_commit_end > self.wal.shipped_end;
            self.wal = WalState::default();
            return Ok(Observation {
                wal: None,
                needs_new_generation: file_changed || unshipped,
            });
        }

        let header = WalHeader::parse(&bytes)?;
        let run = header.run();
        let mut scan = WalScan::new(header);
        let frames = scan.push(&bytes[wal::HEADER_SIZE..])?;
        let commit_end = frames
            .iter()
            .rev()
            .find(|frame| frame.is_commit())
            .map_or(wal::HEADER_SIZE as u64, |frame| frame.end(header.page_size));

        let run_changed = self.wal.run.is_some_and(|known| known != run);
        let unshipped = run_changed && self.wal.seen_commit_end > self.wal.shipped_end;
        if run_changed || self.wal.run.is_none() {
            // A checkpoint reset the WAL: new salts, frames start at offset
            // 32 again.
            tracing::debug!(?run, "following a new wal run");
            self.wal.shipped_end = wal::HEADER_SIZE as u64;
            self.wal.seen_commit_end = wal::HEADER_SIZE as u64;
        }
        self.wal.run = Some(run);
        self.wal.seen_commit_end = commit_end;

        Ok(Observation {
            wal: Some(ObservationWal {
                header,
                len: bytes.len() as u64,
                commit_end,
                bytes,
            }),
            needs_new_generation: file_changed || unshipped,
        })
    }

    /// Uploads the WAL header plus the frames that are new since the previous
    /// object, up to the last commit frame — the next `wal/<seq>` object.
    async fn ship(&mut self, observation: &Observation) -> Result<()> {
        let Some(observed) = &observation.wal else {
            return Ok(());
        };
        if observed.commit_end <= self.wal.shipped_end {
            return Ok(());
        }
        let generation = self
            .generation
            .as_ref()
            .expect("a generation is started before shipping");

        // Only the bytes the previous object did not carry: both ends are frame
        // boundaries of the same WAL run.
        let start = self.wal.shipped_end as usize;
        let end = observed.commit_end as usize;
        let mut object = Vec::with_capacity(wal::HEADER_SIZE + end - start);
        object.extend_from_slice(&observed.header.bytes);
        object.extend_from_slice(&observed.bytes[start..end]);
        let key = layout::wal_key(&self.prefix, &generation.id, generation.seq);
        let compressed = compress::compress(&object)?;
        store::put(self.store.as_ref(), &key, compressed).await?;
        let generation = self.generation.as_mut().expect("generation");
        generation.seq += 1;
        self.wal.shipped_end = observed.commit_end;
        tracing::debug!(key, bytes = end - start, "shipped a wal object");
        self.update_latest().await
    }

    /// `false` unless the WAL grew past its budget and everything committed
    /// is already on S3.
    fn checkpoint_due(&self, observation: &Observation) -> bool {
        let Some(observed) = &observation.wal else {
            return false;
        };
        if !self.all_committed_shipped() {
            return false;
        }
        observed.len > self.config.checkpoint_bytes
            || self.last_checkpoint.elapsed() >= self.config.checkpoint_interval
    }

    fn all_committed_shipped(&self) -> bool {
        self.wal.seen_commit_end <= self.wal.shipped_end
    }

    /// The generation has been running for longer than `generation_interval`.
    fn rollover_due(&self) -> bool {
        let Some(generation) = &self.generation else {
            return false;
        };
        // A clock that jumped backwards is no reason to roll the generation
        // over, hence `ZERO` rather than an error.
        let age = (self.config.clock.now() - generation.created_at)
            .to_std()
            .unwrap_or(Duration::ZERO);
        age >= self.config.generation_interval
    }

    /// `PRAGMA wal_checkpoint(TRUNCATE)`: everything committed moves into the
    /// database file and the WAL starts over empty (a new run, new salts).
    /// Only this task checkpoints, so the database file is ours right after.
    async fn checkpoint(&mut self) -> Result<()> {
        autosched_db::checkpoint_truncate(&self.conn).await?;
        self.wal = WalState::default();
        self.last_checkpoint = Instant::now();
        self.database = self.database_stamp().await;
        Ok(())
    }

    /// Starts (or rolls to) a generation: checkpoint, snapshot, manifest,
    /// then retention.
    async fn begin_generation(&mut self) -> Result<()> {
        // The snapshot must contain everything committed, and the WAL must
        // start empty so the frames we ship next are all new.
        self.checkpoint().await?;
        let database = self.read_database().await?;
        self.upload_generation(database).await
    }

    /// The bytes of the live database file, taken right after our own
    /// checkpoint.
    ///
    /// The spec used to ask for `VACUUM INTO <tmp>` here, which cannot work:
    /// `VACUUM` *rewrites* the database — its root pages end up on different
    /// page numbers — while the shipped WAL frames address the pages of the
    /// live file, so applying them to a VACUUMed copy overwrites unrelated
    /// pages (`PRAGMA integrity_check` then reports `wrong # of entries in
    /// index …`). Reading the live file is safe in WAL mode: writes go to the
    /// `-wal` file and the main file only changes during our own checkpoints.
    async fn read_database(&mut self) -> Result<Vec<u8>> {
        let database = tokio::fs::read(&self.db_path)
            .await
            .map_err(|source| Error::Io {
                path: self.db_path.clone(),
                source,
            })?;
        let page_size = wal::database_page_size(&database)?;
        if !(database.len() as u64).is_multiple_of(u64::from(page_size)) {
            return Err(Error::MisalignedDatabase {
                bytes: database.len(),
                page_size,
            });
        }
        Ok(database)
    }

    /// The current state of the live database file.
    async fn database_stamp(&self) -> Option<DatabaseStamp> {
        let metadata = tokio::fs::metadata(&self.db_path).await.ok()?;
        Some(DatabaseStamp {
            modified: metadata.modified().ok(),
            len: metadata.len(),
        })
    }

    async fn upload_generation(&mut self, database: Vec<u8>) -> Result<()> {
        let page_size = wal::database_page_size(&database)?;
        let now = self.config.clock.now();
        let gen_id = layout::new_generation_id(now);

        let key = layout::snapshot_key(&self.prefix, &gen_id);
        store::put(self.store.as_ref(), &key, compress::compress(&database)?).await?;

        let meta = GenerationMeta {
            gen_id: gen_id.clone(),
            created_at: now,
            page_size,
            // We checkpointed just before snapshotting, so there is no WAL
            // run to record.
            base_salt: None,
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        store::put(
            self.store.as_ref(),
            &layout::meta_key(&self.prefix, &gen_id),
            serde_json::to_vec(&meta)?,
        )
        .await?;

        self.generation = Some(Generation {
            id: gen_id.clone(),
            created_at: now,
            seq: 0,
        });
        self.status.generation = Some(gen_id.clone());
        // `latest.json` is written last: a reader never sees a generation
        // whose snapshot or manifest is missing.
        self.update_latest().await?;
        self.retention(&gen_id).await
    }

    async fn update_latest(&self) -> Result<()> {
        let generation = self
            .generation
            .as_ref()
            .expect("generation is set before latest.json is written");
        let latest = Latest {
            gen_id: generation.id.clone(),
            updated_at: self.config.clock.now(),
        };
        store::put(
            self.store.as_ref(),
            &layout::latest_key(&self.prefix),
            serde_json::to_vec(&latest)?,
        )
        .await
    }

    /// Keeps the newest `retention_generations` generations (including
    /// `current`) and deletes the rest, oldest first.
    async fn retention(&self, current: &str) -> Result<()> {
        let generations = self.stored_generations().await?;
        let retention = self.config.retention_generations.max(1);
        let mut keep = vec![current.to_owned()];
        for generation in generations.iter().rev() {
            if keep.len() >= retention {
                break;
            }
            if generation.id != current {
                keep.push(generation.id.clone());
            }
        }

        for generation in generations
            .iter()
            .filter(|generation| !keep.contains(&generation.id))
        {
            let prefix = layout::generation_prefix(&self.prefix, &generation.id);
            let mut keys = store::list(self.store.as_ref(), &prefix).await?;
            // Reverse key order: the snapshot goes last, so an interrupted
            // deletion never looks like a complete generation.
            keys.sort();
            keys.reverse();
            for key in keys {
                tracing::info!(key, "deleting a generation past retention");
                store::delete(self.store.as_ref(), &key).await?;
            }
        }
        Ok(())
    }

    /// The generations present in the bucket, oldest first.
    ///
    /// Ordered by the time of their most recent object rather than by id:
    /// two generations can share a second (so their random suffixes decide the
    /// id order), and the order decides what retention deletes.
    async fn stored_generations(&self) -> Result<Vec<StoredGeneration>> {
        let objects = store::list_meta(
            self.store.as_ref(),
            &layout::generations_prefix(&self.prefix),
        )
        .await?;
        let mut generations: Vec<StoredGeneration> = Vec::new();
        for object in objects {
            let key = object.location.to_string();
            let Some(id) = layout::generation_of(&key) else {
                continue;
            };
            match generations.iter_mut().find(|stored| stored.id == id) {
                Some(stored) => stored.written_at = stored.written_at.max(object.last_modified),
                None => generations.push(StoredGeneration {
                    id: id.to_owned(),
                    written_at: object.last_modified,
                }),
            }
        }
        generations.sort_by(|left, right| {
            left.written_at
                .cmp(&right.written_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(generations)
    }

    fn wal_path(&self) -> PathBuf {
        PathBuf::from(format!("{}-wal", self.db_path.display()))
    }
}

/// What one look at the WAL file told us.
#[derive(Default)]
struct Observation {
    wal: Option<ObservationWal>,
    /// Committed data is missing from our snapshot and is not in the WAL any
    /// more (a checkpoint we did not run, or a WAL run that restarted with
    /// frames still unshipped), so only a fresh snapshot is safe.
    needs_new_generation: bool,
}

struct ObservationWal {
    header: WalHeader,
    bytes: Vec<u8>,
    /// Length of the WAL file.
    len: u64,
    /// Offset just past the last commit frame (`HEADER_SIZE` if none).
    commit_end: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::memory::InMemory;
    use sea_orm::ConnectionTrait;

    #[test]
    fn default_config_matches_the_spec() {
        let config = ReplicationConfig::default();
        assert_eq!(config.tick_interval, Duration::from_secs(1));
        assert_eq!(config.checkpoint_bytes, 4 * 1024 * 1024);
        assert_eq!(config.checkpoint_interval, Duration::from_secs(600));
        assert_eq!(config.generation_interval, Duration::from_secs(86_400));
        assert_eq!(config.retention_generations, 7);
        assert_eq!(config.retry_max, Duration::from_secs(60));
    }

    /// Each `wal/<seq>` object is the WAL header plus the frames written since
    /// the previous object. Shipping the whole WAL every tick would re-upload
    /// the same pages again and again (a quadratic amount of traffic: up to
    /// `checkpoint_bytes` per second), so this pins the objects against the WAL
    /// file itself.
    #[tokio::test]
    async fn each_wal_object_is_the_header_plus_the_new_frames() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("app.db");
        let db = autosched_db::connect(&db_path).await.expect("connect");
        db.execute_unprepared("CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT)")
            .await
            .expect("create table");
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let config = ReplicationConfig {
            tick_interval: Duration::from_secs(3600),
            checkpoint_interval: Duration::from_secs(3600),
            checkpoint_bytes: u64::MAX,
            ..ReplicationConfig::default()
        };
        let handle = Replicator::start(&db_path, db.clone(), store.clone(), "p", config);

        // The generation is created first: the WAL starts empty.
        handle.ship_now().await.expect("first cycle");
        let generation = handle
            .status()
            .borrow()
            .generation
            .clone()
            .expect("a generation");

        db.execute_unprepared("INSERT INTO t(v) VALUES ('one')")
            .await
            .expect("insert");
        let first_wal = std::fs::read(wal_path(&db_path)).expect("read wal");
        handle.ship_now().await.expect("second cycle");
        assert_eq!(
            object(&store, &generation, 0).await,
            first_wal,
            "the first object is the header plus every frame written so far"
        );

        db.execute_unprepared("INSERT INTO t(v) VALUES ('two')")
            .await
            .expect("insert");
        let second_wal = std::fs::read(wal_path(&db_path)).expect("read wal");
        handle.ship_now().await.expect("third cycle");
        let mut expected = first_wal[..wal::HEADER_SIZE].to_vec();
        expected.extend_from_slice(&second_wal[first_wal.len()..]);
        assert_eq!(
            object(&store, &generation, 1).await,
            expected,
            "the next object carries the new frames only"
        );

        handle.shutdown().await;
    }

    fn wal_path(db_path: &std::path::Path) -> PathBuf {
        PathBuf::from(format!("{}-wal", db_path.display()))
    }

    /// The decompressed payload of `wal/<seq>`.
    async fn object(store: &Arc<dyn ObjectStore>, generation: &str, seq: u64) -> Vec<u8> {
        let key = layout::wal_key("p", generation, seq);
        compress::decompress(&store::get(store.as_ref(), &key).await.expect("get")).expect("zstd")
    }
}
