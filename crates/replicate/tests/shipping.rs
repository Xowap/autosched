//! Shipping and restore against real SQLite WAL files
//! (`docs/spec/07-replication.md` §Tests).
//!
//! Every test drives the shipper with [`ReplicatorHandle::ship_now`] instead
//! of waiting for ticks, so `tick_interval` is an hour everywhere; the
//! checkpoint and generation thresholds are set per test.

mod offline_store;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use autosched_db::connect;
use autosched_replicate::{
    Error, ReplicationConfig, Replicator, ReplicatorHandle, apply_pending, kept_path, marker_path,
    restore, stage_restore, staged_path,
};
use futures::TryStreamExt;
use object_store::local::LocalFileSystem;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use object_store::{ObjectStore, ObjectStoreExt};
use offline_store::OfflineStore;
use sea_orm::{ConnectionTrait, DatabaseConnection, TransactionTrait};
use tempfile::TempDir;

const PREFIX: &str = "autosched";

/// Configuration for tests that drive the shipper by hand.
fn driven() -> ReplicationConfig {
    ReplicationConfig {
        tick_interval: Duration::from_secs(3600),
        checkpoint_interval: Duration::from_secs(3600),
        checkpoint_bytes: 1 << 30,
        ..ReplicationConfig::default()
    }
}

/// Like [`driven`], but with the checkpoint threshold of the spec replaced by
/// "as soon as the WAL holds anything", so a test can exercise the
/// checkpoint path without writing 4 MiB.
fn driven_with_checkpoints() -> ReplicationConfig {
    ReplicationConfig {
        checkpoint_bytes: 1,
        ..driven()
    }
}

struct Harness {
    dir: TempDir,
    db_path: PathBuf,
    db: DatabaseConnection,
    store: Arc<dyn ObjectStore>,
    handle: Option<ReplicatorHandle>,
}

impl Harness {
    async fn new(store: Arc<dyn ObjectStore>, config: ReplicationConfig) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("app.db");
        let db = connect(&db_path).await.expect("connect");
        db.execute_unprepared("CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT)")
            .await
            .expect("create table");
        let handle = Replicator::start(&db_path, db.clone(), store.clone(), PREFIX, config);
        Self {
            dir,
            db_path,
            db,
            store,
            handle: Some(handle),
        }
    }

    async fn ship_now(&self) {
        self.handle
            .as_ref()
            .expect("running")
            .ship_now()
            .await
            .expect("ship");
    }

    async fn shutdown(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown().await;
        }
    }

    /// Inserts `count` rows whose text carries `tag`.
    async fn insert(&self, tag: &str, count: usize) {
        for i in 0..count {
            self.db
                .execute_unprepared(&format!("INSERT INTO t(v) VALUES ('{tag}-{i}')"))
                .await
                .expect("insert");
        }
    }

    fn wal_path(&self) -> PathBuf {
        PathBuf::from(format!("{}-wal", self.db_path.display()))
    }

    fn wal_len(&self) -> u64 {
        std::fs::metadata(self.wal_path()).map_or(0, |meta| meta.len())
    }

    fn restored_path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    async fn restore(&self, name: &str, generation: Option<&str>, force: bool) -> String {
        let target = self.restored_path(name);
        restore(self.store.clone(), PREFIX, generation, &target, force)
            .await
            .expect("restore")
            .generation
    }
}

/// The rows of the test table.
async fn rows(db: &DatabaseConnection) -> Vec<(i64, String)> {
    db.query_all_raw(sea_orm::Statement::from_string(
        sea_orm::DbBackend::Sqlite,
        "SELECT id, v FROM t ORDER BY id".to_owned(),
    ))
    .await
    .expect("select")
    .iter()
    .map(|row| {
        (
            row.try_get::<i64>("", "id").expect("id"),
            row.try_get::<String>("", "v").expect("v"),
        )
    })
    .collect()
}

/// `PRAGMA integrity_check` on `db`.
async fn integrity(db: &DatabaseConnection) -> String {
    db.query_one_raw(sea_orm::Statement::from_string(
        sea_orm::DbBackend::Sqlite,
        "PRAGMA integrity_check".to_owned(),
    ))
    .await
    .expect("integrity_check")
    .expect("a row")
    .try_get("", "integrity_check")
    .expect("the answer")
}

/// Every object key in the store.
async fn objects(store: &Arc<dyn ObjectStore>, prefix: &str) -> Vec<String> {
    let mut objects: Vec<String> = store
        .list(Some(&ObjectPath::from(prefix)))
        .try_collect::<Vec<_>>()
        .await
        .expect("list")
        .into_iter()
        .map(|meta| meta.location.to_string())
        .collect();
    objects.sort();
    objects
}

/// The generation ids present under `<prefix>/generations`.
async fn generations(store: &Arc<dyn ObjectStore>) -> Vec<String> {
    let mut generations: Vec<String> = objects(store, &format!("{PREFIX}/generations"))
        .await
        .iter()
        .filter_map(|key| {
            key.strip_prefix(&format!("{PREFIX}/generations/"))?
                .split('/')
                .next()
                .map(str::to_owned)
        })
        .collect();
    generations.sort();
    generations.dedup();
    generations
}

#[tokio::test]
async fn ship_checkpoint_ship_restore_equals_source() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut harness = Harness::new(store.clone(), driven_with_checkpoints()).await;

    // First generation: a snapshot and nothing else.
    harness.ship_now().await;
    assert!(
        !objects(&store, PREFIX).await.is_empty(),
        "the snapshot is uploaded"
    );

    harness.insert("first", 20).await;
    harness.ship_now().await;
    assert_eq!(harness.wal_len(), 0, "the checkpoint truncated the WAL");

    // Writes after the checkpoint go into a fresh WAL (new salts) of the
    // same generation.
    harness.insert("second", 20).await;
    harness.ship_now().await;
    harness.insert("third", 20).await;
    harness.ship_now().await;

    let keys = objects(&store, PREFIX).await;
    let wal_objects = keys.iter().filter(|key| key.contains("/wal/")).count();
    assert!(wal_objects >= 2, "one object per shipped WAL run: {keys:?}");

    let generation = harness.restore("restored.db", None, false).await;
    let restored = connect(harness.restored_path("restored.db"))
        .await
        .expect("open restored");
    assert_eq!(rows(&restored).await, rows(&harness.db).await);
    assert_eq!(rows(&restored).await.len(), 60);
    assert_eq!(generation, generations(&store).await[0]);

    harness.shutdown().await;
}

#[tokio::test]
async fn restores_from_a_local_file_system_store() {
    let backups = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn ObjectStore> =
        Arc::new(LocalFileSystem::new_with_prefix(backups.path()).expect("local store"));
    let mut harness = Harness::new(store.clone(), driven()).await;

    harness.insert("a", 10).await;
    harness.ship_now().await;
    harness.insert("b", 10).await;
    harness.ship_now().await;

    let target = harness.restored_path("from-files.db");
    restore(store.clone(), PREFIX, None, &target, false)
        .await
        .expect("restore");
    let restored = connect(&target).await.expect("open restored");
    assert_eq!(rows(&restored).await, rows(&harness.db).await);

    harness.shutdown().await;
}

#[tokio::test]
async fn uncommitted_frames_are_never_shipped() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut harness = Harness::new(store.clone(), driven()).await;

    harness.insert("committed", 5).await;
    harness.ship_now().await;
    let before = objects(&store, PREFIX).await;

    // A big transaction spills frames into the WAL long before it commits.
    harness
        .db
        .execute_unprepared("PRAGMA cache_size=-16")
        .await
        .expect("cache size");
    let transaction = harness.db.begin().await.expect("begin");
    let filler = "x".repeat(200);
    for _ in 0..400 {
        transaction
            .execute_unprepared(&format!("INSERT INTO t(v) VALUES ('{filler}')"))
            .await
            .expect("insert");
    }
    assert!(
        harness.wal_len() > 10 * 4096,
        "the transaction really is in the WAL ({} bytes)",
        harness.wal_len()
    );

    // Shipping while the transaction is open must not upload anything: the
    // frames carry no commit marker.
    harness.ship_now().await;
    assert_eq!(
        objects(&store, PREFIX).await,
        before,
        "uncommitted frames are never shipped"
    );

    transaction.rollback().await.expect("rollback");
    harness.insert("after", 1).await;
    harness.ship_now().await;
    assert!(objects(&store, PREFIX).await.len() > before.len());

    harness.restore("restored.db", None, false).await;
    let restored = connect(harness.restored_path("restored.db"))
        .await
        .expect("open restored");
    assert_eq!(rows(&restored).await, rows(&harness.db).await);
    assert_eq!(
        rows(&restored).await.len(),
        6,
        "the rolled back rows are gone"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn generations_roll_over_and_retention_keeps_the_newest() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let config = ReplicationConfig {
        generation_interval: Duration::from_millis(20),
        retention_generations: 2,
        ..driven()
    };
    let mut harness = Harness::new(store.clone(), config).await;

    harness.insert("a", 5).await;
    harness.ship_now().await;
    let first = harness.generation().await;
    assert_eq!(generations(&store).await, vec![first.clone()]);

    // Inside the interval it keeps shipping into the same generation.
    harness.insert("b", 5).await;
    harness.ship_now().await;
    assert_eq!(harness.generation().await, first, "no rollover yet");

    // After the interval the next cycle snapshots a new generation.
    tokio::time::sleep(Duration::from_millis(80)).await;
    harness.insert("c", 5).await;
    harness.ship_now().await;
    let second = harness.generation().await;
    assert_ne!(second, first);
    assert_eq!(generations(&store).await.len(), 2);

    harness.insert("d", 5).await;
    harness.ship_now().await;

    tokio::time::sleep(Duration::from_millis(80)).await;
    harness.ship_now().await;
    let third = harness.generation().await;
    assert_ne!(third, second);

    harness.insert("e", 5).await;
    harness.ship_now().await;

    let remaining = generations(&store).await;
    assert_eq!(remaining.len(), 2, "retention keeps two: {remaining:?}");
    assert!(
        !remaining.contains(&first),
        "the oldest generation was deleted: {remaining:?}"
    );
    assert!(remaining.contains(&second) && remaining.contains(&third));

    // The newest generation restores everything; the older retained one its
    // own point in time (the state when the next one started).
    harness.restore("latest.db", None, false).await;
    let latest = connect(harness.restored_path("latest.db"))
        .await
        .expect("open latest");
    assert_eq!(rows(&latest).await, rows(&harness.db).await);
    assert_eq!(rows(&latest).await.len(), 25);

    let older = harness.restore("older.db", Some(&second), false).await;
    assert_eq!(older, second);
    let older = connect(harness.restored_path("older.db"))
        .await
        .expect("open older");
    assert_eq!(rows(&older).await.len(), 20, "as of the second generation");

    harness.shutdown().await;
}

#[tokio::test]
async fn restore_refuses_to_overwrite_without_force_and_keeps_a_backup() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut harness = Harness::new(store.clone(), driven()).await;
    harness.insert("a", 3).await;
    harness.ship_now().await;

    let target = harness.restored_path("existing.db");
    std::fs::write(&target, b"the previous database").expect("write");

    let error = restore(store.clone(), PREFIX, None, &target, false)
        .await
        .expect_err("refuses to overwrite");
    assert!(matches!(error, Error::TargetExists(_)), "{error}");
    assert_eq!(
        std::fs::read(&target).expect("read"),
        b"the previous database",
        "the target is untouched"
    );
    assert!(!PathBuf::from(format!("{}.restoring", target.display())).exists());

    restore(store.clone(), PREFIX, None, &target, true)
        .await
        .expect("force");
    let backup = PathBuf::from(format!("{}.bak", target.display()));
    assert_eq!(
        std::fs::read(&backup).expect("backup"),
        b"the previous database"
    );
    let restored = connect(&target).await.expect("open restored");
    assert_eq!(rows(&restored).await, rows(&harness.db).await);

    harness.shutdown().await;
}

/// A restore into a database another process is **using** is staged, and applied
/// by the start that follows (`docs/spec/07-replication.md` §Restore).
///
/// The staged file must not inherit the WAL of the file it replaces: SQLite
/// derives a WAL's name from the database path, so a file swapped under a live
/// connection pool leaves *its* WAL beside the restored one, and the next
/// connection recovers that WAL into the restored database — which then holds
/// the replaced database's rows. `PRAGMA integrity_check` says `ok` all the
/// same: the frames are a valid WAL of a valid database, just not of this one.
#[tokio::test]
async fn a_staged_restore_takes_the_replaced_databases_wal_with_it() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut harness = Harness::new(store.clone(), driven()).await;
    harness.insert("lost", 3).await;
    harness.ship_now().await;
    let generation = harness
        .handle
        .as_ref()
        .expect("running")
        .status()
        .borrow()
        .generation
        .clone()
        .expect("a generation");

    // The database a user restores into: its own file, its own connection, its
    // rows committed and still in its WAL — the connection stays open, as the
    // app's pool is while it restores.
    let in_use = harness.restored_path("autosched.db");
    let current = connect(&in_use).await.expect("connect");
    current
        .execute_unprepared("CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT)")
        .await
        .expect("create table");
    current
        .execute_unprepared("INSERT INTO t(v) VALUES ('in use')")
        .await
        .expect("insert");
    assert!(
        PathBuf::from(format!("{}-wal", in_use.display())).is_file(),
        "the database in use holds its rows in its WAL"
    );

    // **Restore…**: staged beside the database in use, which is left alone.
    let started = chrono::Utc::now();
    let pending = stage_restore(
        store.clone(),
        PREFIX,
        Some(&generation),
        &in_use,
        started,
        started,
    )
    .await
    .expect("stage");
    assert_eq!(pending.generation, generation);
    assert!(marker_path(&in_use).is_file(), "the marker waits");
    assert!(staged_path(&in_use).is_file(), "the staged file waits");
    assert_eq!(
        rows(&current).await,
        vec![(1, "in use".to_owned())],
        "staging does not touch the database in use"
    );

    // The start that follows applies it: the database in use (with its WAL) is
    // kept beside it, and the staged file takes its place.
    let applied = apply_pending(&in_use)
        .await
        .expect("apply")
        .expect("a pending restore");
    assert_eq!(applied.report().generation, generation);
    assert!(!marker_path(&in_use).exists(), "the marker is gone");

    let restored = connect(&in_use).await.expect("open restored");
    let values: Vec<String> = rows(&restored).await.into_iter().map(|(_, v)| v).collect();
    assert_eq!(
        values,
        vec!["lost-0", "lost-1", "lost-2"],
        "the restored database is the backed-up one, not the replaced one"
    );
    assert_eq!(integrity(&restored).await, "ok");

    let backup = connect(&kept_path(&in_use, started))
        .await
        .expect("open the kept database");
    assert_eq!(
        rows(&backup).await,
        vec![(1, "in use".to_owned())],
        "the database that was in use is kept, with its WAL"
    );

    harness.shutdown().await;
}

/// The start after a crash *between* the swap's last rename and the marker's
/// removal (`docs/spec/07-replication.md` §Restore).
///
/// The swap moves the staged file onto the database's name **last**, so a marker
/// whose staged file is not there any more is a swap that already happened: the
/// start opens the database instead of refusing to start — a user whose restore
/// was interrupted mid-swap would otherwise be left with an application that
/// never comes back. Nothing tells that state from a staged file somebody
/// removed between the two starts, so both open what is there; a marker whose
/// staged file *and* database are gone is a loud error instead, because there
/// would be nothing at all to open.
#[tokio::test]
async fn a_marker_whose_staged_file_is_gone_starts_instead_of_refusing() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut harness = Harness::new(store.clone(), driven()).await;
    harness.insert("lost", 2).await;
    harness.ship_now().await;
    let generation = harness
        .handle
        .as_ref()
        .expect("running")
        .status()
        .borrow()
        .generation
        .clone()
        .expect("a generation");

    let in_use = harness.restored_path("autosched.db");
    let current = connect(&in_use).await.expect("connect");
    current
        .execute_unprepared("CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT)")
        .await
        .expect("create table");
    current
        .execute_unprepared("INSERT INTO t(v) VALUES ('in use')")
        .await
        .expect("insert");

    let at = chrono::Utc::now();
    stage_restore(store.clone(), PREFIX, Some(&generation), &in_use, at, at)
        .await
        .expect("stage");
    // The swap ran and the staged file is under the database's name; the process
    // died before it took the marker away.
    std::fs::remove_file(staged_path(&in_use)).expect("the staged file moved");

    let applied = apply_pending(&in_use)
        .await
        .expect("open what is there, do not refuse to start")
        .expect("a pending restore");
    assert_eq!(applied.generation, generation);
    assert!(!marker_path(&in_use).exists(), "the marker is taken away");
    assert_eq!(
        rows(&connect(&in_use).await.expect("open")).await,
        vec![(1, "in use".to_owned())],
        "the database under the name is the one to open"
    );

    // A marker whose staged file is gone with no database either: there is
    // nothing to open, and the start says so.
    let gone = harness.restored_path("gone.db");
    stage_restore(store.clone(), PREFIX, Some(&generation), &gone, at, at)
        .await
        .expect("stage");
    std::fs::remove_file(staged_path(&gone)).expect("the staged file moved");
    assert!(matches!(
        apply_pending(&gone).await,
        Err(Error::NoStagedRestore(_))
    ));

    harness.shutdown().await;
}

#[tokio::test]
async fn restore_of_an_empty_bucket_names_the_missing_generation() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("x.db");
    let error = restore(store.clone(), PREFIX, None, &target, false)
        .await
        .expect_err("nothing to restore");
    assert!(matches!(error, Error::NoGeneration(_)), "{error}");

    // A generation that is not in the bucket is named as well.
    let error = restore(
        store,
        PREFIX,
        Some("20260101T000000-deadbeef"),
        &target,
        false,
    )
    .await
    .expect_err("unknown generation");
    assert!(matches!(error, Error::NoGeneration(_)), "{error}");
}

/// The shipper is a task, not just a function: without anyone asking, it
/// starts its generation and ships what the app writes.
#[tokio::test]
async fn the_task_ships_on_its_own_ticks() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let config = ReplicationConfig {
        tick_interval: Duration::from_millis(20),
        ..driven()
    };
    let mut harness = Harness::new(store.clone(), config).await;

    // The first tick creates the generation on its own.
    assert!(
        wait_for(|| async { !objects(&store, PREFIX).await.is_empty() }).await,
        "the task started a generation without being asked"
    );

    // The first assertion is about the task working on its own; the second
    // waits until it has shipped something, and `ship_now` then makes sure the
    // whole WAL is up before the restore.
    harness.insert("tick", 4).await;
    assert!(
        wait_for(|| async {
            objects(&store, PREFIX)
                .await
                .iter()
                .any(|key| key.contains("/wal/"))
        })
        .await,
        "the task shipped the wal on a tick"
    );
    harness.ship_now().await;

    let status = harness
        .handle
        .as_ref()
        .expect("running")
        .status()
        .borrow()
        .clone();
    assert!(status.generation.is_some());
    assert!(status.last_shipped_at.is_some());
    assert_eq!(status.last_error, None, "{status:?}");

    harness.restore("restored.db", None, false).await;
    let restored = connect(harness.restored_path("restored.db"))
        .await
        .expect("open restored");
    assert_eq!(rows(&restored).await, rows(&harness.db).await);

    harness.shutdown().await;
}

#[tokio::test]
async fn restore_stops_loudly_on_a_corrupt_wal_object() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut harness = Harness::new(store.clone(), driven()).await;
    harness.ship_now().await;
    harness.insert("a", 5).await;
    harness.ship_now().await;

    let wal_keys: Vec<String> = objects(&store, PREFIX)
        .await
        .into_iter()
        .filter(|key| key.contains("/wal/"))
        .collect();
    assert!(!wal_keys.is_empty(), "the wal was shipped: {wal_keys:?}");
    let corrupt = wal_keys[0].clone();
    store
        .put(
            &ObjectPath::from(corrupt.as_str()),
            b"corrupt".to_vec().into(),
        )
        .await
        .expect("overwrite");

    let target = harness.restored_path("restored.db");
    let error = restore(store.clone(), PREFIX, None, &target, false)
        .await
        .expect_err("a corrupt object is reported");
    assert!(matches!(error, Error::InvalidWalObject { .. }), "{error}");
    assert!(
        !PathBuf::from(format!("{}.restoring", target.display())).exists(),
        "no half-restored file is left behind"
    );
    assert!(!target.exists());

    // Dropping the damaged tail (what the CLI can do after the error) leaves
    // the snapshot restorable.
    for key in &wal_keys {
        store
            .delete(&ObjectPath::from(key.as_str()))
            .await
            .expect("delete");
    }
    harness.restore("restored.db", None, false).await;
    let restored = connect(&target).await.expect("open restored");
    assert_eq!(rows(&restored).await.len(), 0, "the generation snapshot");

    harness.shutdown().await;
}

/// A checkpoint we did not run means frames that were never uploaded are not
/// in the WAL any more: only a fresh snapshot is safe.
#[tokio::test]
async fn a_checkpoint_we_did_not_run_starts_a_new_generation() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut harness = Harness::new(store.clone(), driven()).await;
    harness.insert("before", 3).await;
    harness.ship_now().await;
    let first = harness.generation().await;

    harness.insert("after", 4).await;
    autosched_db::checkpoint_truncate(&harness.db)
        .await
        .expect("a checkpoint the replicator did not run");
    harness.ship_now().await;

    let second = harness.generation().await;
    assert_ne!(
        second, first,
        "the shipper must not carry on with a snapshot that is missing the checkpointed rows"
    );

    harness.restore("restored.db", None, false).await;
    let restored = connect(harness.restored_path("restored.db"))
        .await
        .expect("open restored");
    assert_eq!(rows(&restored).await, rows(&harness.db).await);
    assert_eq!(rows(&restored).await.len(), 7, "nothing was lost");

    harness.shutdown().await;
}

/// The objects of a generation are contiguous frame ranges of one WAL run: a
/// hole means transactions are missing, so restore must fail instead of
/// returning a database that silently lost them.
#[tokio::test]
async fn restore_refuses_a_wal_chain_with_a_hole() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut harness = Harness::new(store.clone(), driven()).await;
    harness.ship_now().await;
    for tag in ["a", "b", "c"] {
        harness.insert(tag, 5).await;
        harness.ship_now().await;
    }

    // The shipper ships every tick and also when asked, so the exact number of
    // objects depends on when its first tick lands; what matters is that there
    // are several and that dropping one of them is noticed.
    let wal_keys = wal_objects(&store).await;
    assert!(wal_keys.len() >= 3, "several objects: {wal_keys:?}");
    store
        .delete(&ObjectPath::from(wal_keys[1].as_str()))
        .await
        .expect("delete the middle object");

    let target = harness.restored_path("holed.db");
    let error = restore(store.clone(), PREFIX, None, &target, false)
        .await
        .expect_err("the hole is reported");
    assert!(matches!(error, Error::InvalidWalObject { .. }), "{error}");
    assert!(!target.exists(), "no database is left in place");

    harness.shutdown().await;
}

/// The `wal/<seq>` keys of the bucket, in `seq` order.
async fn wal_objects(store: &Arc<dyn ObjectStore>) -> Vec<String> {
    objects(store, PREFIX)
        .await
        .into_iter()
        .filter(|key| key.contains("/wal/"))
        .collect()
}

/// Polls `check` until it is true or the (generous) deadline passes.
async fn wait_for<F, Fut>(check: F) -> bool
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn shipping_failures_are_reported_and_catch_up() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let offline = Arc::new(OfflineStore::new(inner.clone()));
    let mut harness = Harness::new(offline.clone(), driven()).await;

    let handle = harness.handle.as_ref().expect("running");
    let error = handle.ship_now().await.expect_err("offline");
    assert!(error.to_string().contains("no network"), "{error}");
    let status = handle.status().borrow().clone();
    assert!(status.last_error.is_some(), "{status:?}");
    assert!(status.generation.is_none(), "nothing was uploaded");

    // The app keeps working: the WAL just grows.
    harness.insert("offline", 7).await;
    assert!(harness.wal_len() > 0);

    offline.go_online();
    handle.ship_now().await.expect("catch up");
    let status = handle.status().borrow().clone();
    assert_eq!(status.last_error, None, "{status:?}");
    assert!(status.last_shipped_at.is_some());
    assert!(status.generation.is_some());

    harness.restore("restored.db", None, false).await;
    let restored = connect(harness.restored_path("restored.db"))
        .await
        .expect("open restored");
    assert_eq!(rows(&restored).await, rows(&harness.db).await);
    assert_eq!(rows(&restored).await.len(), 7);

    harness.shutdown().await;
}

#[tokio::test]
async fn shutdown_ships_pending_frames() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut harness = Harness::new(store.clone(), driven()).await;
    harness.ship_now().await;
    harness.insert("pending", 10).await;
    assert!(harness.wal_len() > 0);
    let db_path = harness.db_path.clone();
    let target = harness.restored_path("restored.db");

    harness.shutdown().await;

    // Nothing else shipped them: they are in the bucket because shutdown did.
    restore(store.clone(), PREFIX, None, &target, false)
        .await
        .expect("restore");
    let restored = connect(&target).await.expect("open restored");
    // The source database is closed by now; SQLite checkpointed its WAL into
    // the file, but the restore never looked at the source.
    assert_eq!(rows(&restored).await.len(), 10);
    assert!(db_path.exists());
}

impl Harness {
    async fn generation(&self) -> String {
        self.handle
            .as_ref()
            .expect("running")
            .status()
            .borrow()
            .generation
            .clone()
            .expect("a generation is running")
    }
}
