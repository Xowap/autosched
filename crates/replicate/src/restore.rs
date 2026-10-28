//! Restore a database from the bucket (`docs/spec/07-replication.md` §Restore).
//!
//! 1. resolve the generation (`latest.json` unless one is named);
//! 2. download and decompress the snapshot to `<to>.restoring`;
//! 3. download the WAL objects in `seq` order and apply the committed
//!    transactions — the frames' pages, then the committed database size. The
//!    objects of one WAL run are contiguous frame ranges, so each one is
//!    verified against the checksum chain of the run (the object's own header
//!    starts the chain when it carries new salts, i.e. after a checkpoint) and
//!    a missing or damaged object stops the restore instead of silently
//!    dropping transactions;
//! 4. `PRAGMA integrity_check`, then move the file into place (the previous
//!    file is kept as `<to>.bak`).
//!
//! A **staged** restore ([`stage_restore`]) stops one step earlier on purpose:
//! it produces the file *beside* the database in use and leaves the swap to
//! [`apply_pending`], which the next process does **before it opens the
//! database**. Replacing the file of a database another process has open is not
//! safe: SQLite derives the WAL's name from the database path, so the replaced
//! file's WAL stays beside the restored one and the next connection *recovers
//! it* — the restored database would silently hold the replaced one's rows
//! (`PRAGMA integrity_check` still says `ok`: the frames are a valid WAL of a
//! valid database, just not of this one). The database that was in use keeps its
//! WAL and its name with it, as `<db>.bak-<stamp>`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use object_store::ObjectStore;
use sea_orm::{ConnectionTrait, Database, DbBackend, QueryResult, Statement};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use crate::compress;
use crate::error::{Error, Result};
use crate::layout::{self, Latest};
use crate::store;
use crate::wal::{self, WalHeader, WalRun, WalScan};

/// What a restore did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// The generation that was restored.
    pub generation: String,
    /// How many `wal/<seq>` objects were applied.
    pub wal_objects: usize,
    /// The file that now holds the database.
    pub path: PathBuf,
}

/// A restore that has been staged and not applied yet ([`stage_restore`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRestore {
    /// The generation that was restored.
    pub generation: String,
    /// How many `wal/<seq>` objects were applied.
    pub wal_objects: usize,
    /// When the run that staged it started.
    pub started_at: DateTime<Utc>,
    /// When that run finished.
    pub finished_at: DateTime<Utc>,
    /// The database the staged file is for (the file in use, once applied).
    pub path: PathBuf,
}

impl PendingRestore {
    /// The staged restore as the report of the run that would have applied it.
    pub fn report(&self) -> RestoreReport {
        RestoreReport {
            generation: self.generation.clone(),
            wal_objects: self.wal_objects,
            path: self.path.clone(),
        }
    }
}

/// Where a staged restore waits: `<db>.restored`, beside the database in use.
pub fn staged_path(db: &Path) -> PathBuf {
    sidecar(db, ".restored")
}

/// The marker that says a staged restore waits for the next start:
/// `<db>.restore.json`.
pub fn marker_path(db: &Path) -> PathBuf {
    sidecar(db, ".restore.json")
}

/// Where the swap keeps the database that was in use:
/// `<db>.bak-<UTC yyyymmddThhmmss>`.
///
/// The instant is the staging run's, so retrying one restore names the same file
/// again, and a restore that follows keeps its own copy beside the one before it
/// instead of overwriting it.
pub fn kept_path(db: &Path, at: DateTime<Utc>) -> PathBuf {
    sidecar(db, &format!(".bak-{}", at.format("%Y%m%dT%H%M%SZ")))
}

/// `<path><suffix>`: how SQLite names a database's WAL and shared-memory files,
/// and how a restore names its own siblings.
fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.display()))
}

/// Download `generation` (the latest when `None`) and stage it beside `db`,
/// writing the marker that makes the next start swap it in.
///
/// The database in use is **not** touched: it belongs to the process that has
/// it open, WAL and all (see the module comment). `started_at` and `finished_at`
/// are the instants of the run that staged it, so the process that applies it
/// records the restore as the run it was.
pub async fn stage_restore(
    store: Arc<dyn ObjectStore>,
    prefix: &str,
    generation: Option<&str>,
    db: &Path,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
) -> Result<PendingRestore> {
    let staged = staged_path(db);
    // What an earlier attempt left is replaced, not kept: a staged file still
    // waiting is a restore that never applied (the start that applies one takes
    // its marker away), and the temporary file it is built in is worth nothing
    // on its own.
    remove(&staged).await?;
    remove(&restoring_path(&staged)).await?;
    let report = restore(Arc::clone(&store), prefix, generation, &staged, true).await?;
    let marker = Marker {
        generation: report.generation.clone(),
        wal_objects: report.wal_objects,
        started_at,
        finished_at,
    };
    write_marker(db, &marker).await?;
    Ok(PendingRestore {
        generation: report.generation,
        wal_objects: report.wal_objects,
        started_at,
        finished_at,
        path: db.to_path_buf(),
    })
}

/// Apply the staged restore of `db`, when one is waiting: the database in use
/// (with its WAL and shared-memory files, which are part of it) is kept beside it
/// as [`kept_path`], the staged file takes its place, and the marker goes away.
///
/// `Ok(None)` when no restore is waiting. Call this **before** opening `db`: it
/// is the file the next start replaces, so nothing may hold it.
///
/// The two renames are ordered so that a crash anywhere leaves a state this
/// function finishes on the next start: the database in use is moved aside
/// first, the staged file takes its name last — so a marker whose staged file is
/// gone is a swap that already happened, and the start opens the restored
/// database instead of refusing to start. A marker with neither the staged file
/// nor a database is an error: there would be nothing to open.
pub async fn apply_pending(db: &Path) -> Result<Option<PendingRestore>> {
    let marker_path = marker_path(db);
    let bytes = match tokio::fs::read(&marker_path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::Io {
                path: marker_path,
                source,
            });
        }
    };
    let marker: Marker = serde_json::from_slice(&bytes)?;

    let staged = staged_path(db);
    if exists(&staged).await? {
        // The database in use and its WAL files are one database: they travel
        // together, under the names SQLite derives from the path (a `.bak` stays
        // a usable database, checked against its own WAL).
        let kept = kept_path(db, marker.finished_at);
        for (from, to) in [
            (db.to_path_buf(), kept.clone()),
            (sidecar(db, "-wal"), sidecar(&kept, "-wal")),
            (sidecar(db, "-shm"), sidecar(&kept, "-shm")),
        ] {
            match tokio::fs::rename(&from, &to).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(Error::Io { path: from, source }),
            }
        }

        tokio::fs::rename(&staged, db)
            .await
            .map_err(|source| Error::Io {
                path: staged,
                source,
            })?;
    } else if !exists(db).await? {
        return Err(Error::NoStagedRestore(staged));
    }

    remove(&marker_path).await?;

    Ok(Some(PendingRestore {
        generation: marker.generation,
        wal_objects: marker.wal_objects,
        started_at: marker.started_at,
        finished_at: marker.finished_at,
        path: db.to_path_buf(),
    }))
}

/// The marker's content: the staged file is derived from the database path.
#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    generation: String,
    wal_objects: usize,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
}

/// Write the marker of a staged restore.
async fn write_marker(db: &Path, marker: &Marker) -> Result<()> {
    let path = marker_path(db);
    tokio::fs::write(&path, serde_json::to_vec(marker)?)
        .await
        .map_err(|source| Error::Io { path, source })
}

/// Restores `generation` (or the latest one) of `store`/`prefix` into `to`.
///
/// Refuses to replace an existing file unless `force` is set; in that case the
/// old file is renamed to `<to>.bak` first. A restore *into the database a
/// running app has open* is a staged restore instead ([`stage_restore`]).
pub async fn restore(
    store: Arc<dyn ObjectStore>,
    prefix: &str,
    generation: Option<&str>,
    to: &Path,
    force: bool,
) -> Result<RestoreReport> {
    let generation = match generation {
        Some(generation) => generation.to_owned(),
        None => latest_generation(store.as_ref(), prefix).await?,
    };

    if exists(to).await? {
        if !force {
            return Err(Error::TargetExists(to.to_path_buf()));
        }
        let backup = backup_path(to);
        tokio::fs::rename(to, &backup)
            .await
            .map_err(|source| Error::Io {
                path: backup,
                source,
            })?;
    }

    let restoring = restoring_path(to);
    match restore_into(store.as_ref(), prefix, &generation, &restoring, to).await {
        Ok(wal_objects) => Ok(RestoreReport {
            generation,
            wal_objects,
            path: to.to_path_buf(),
        }),
        Err(error) => {
            // Never leave a half-applied database behind for the next run.
            let _ = tokio::fs::remove_file(&restoring).await;
            Err(error)
        }
    }
}

/// Applies the generation to `target`, checks it and moves it into `to`.
async fn restore_into(
    store: &dyn ObjectStore,
    prefix: &str,
    generation: &str,
    target: &Path,
    to: &Path,
) -> Result<usize> {
    let wal_objects = apply(store, prefix, generation, target).await?;
    check_integrity(target).await?;
    // Opening the file as a database leaves SQLite's WAL and shared-memory files
    // beside the *temporary* one: the restored database is the file itself, and
    // nothing that opens it later may find a WAL the integrity check left.
    remove_sidecars(target).await?;
    tokio::fs::rename(target, to)
        .await
        .map_err(|source| Error::Io {
            path: to.to_path_buf(),
            source,
        })?;
    Ok(wal_objects)
}

/// Remove `path`'s WAL and shared-memory files, when they are there.
async fn remove_sidecars(path: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm"] {
        remove(&sidecar(path, suffix)).await?;
    }
    Ok(())
}

/// Whether `path` is there: anything but "not found" is an error.
async fn exists(path: &Path) -> Result<bool> {
    tokio::fs::try_exists(path)
        .await
        .map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })
}

/// Remove `path`, when it is there: anything but "not found" is an error.
async fn remove(path: &Path) -> Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// The generation `restore` picks when none is named.
pub(crate) async fn latest_generation(store: &dyn ObjectStore, prefix: &str) -> Result<String> {
    let key = layout::latest_key(prefix);
    let bytes = store::get(store, &key).await.map_err(|error| match error {
        Error::Store(object_store::Error::NotFound { .. }) => Error::NoGeneration(key.clone()),
        other => other,
    })?;
    let latest: Latest = serde_json::from_slice(&bytes)?;
    Ok(latest.gen_id)
}

/// Writes the snapshot and every WAL object of `generation` to `target`.
async fn apply(
    store: &dyn ObjectStore,
    prefix: &str,
    generation: &str,
    target: &Path,
) -> Result<usize> {
    let snapshot_key = layout::snapshot_key(prefix, generation);
    let snapshot = store::get(store, &snapshot_key)
        .await
        .map_err(|error| match error {
            Error::Store(object_store::Error::NotFound { .. }) => {
                Error::NoGeneration(snapshot_key.clone())
            }
            other => other,
        })?;
    let database = compress::decompress(&snapshot)?;
    let snapshot_page_size = wal::database_page_size(&database)?;
    tokio::fs::write(target, &database)
        .await
        .map_err(|source| Error::Io {
            path: target.to_path_buf(),
            source,
        })?;

    let mut keys = store::list(
        store,
        &format!("{}/wal", layout::generation_prefix(prefix, generation)),
    )
    .await?;
    // The fixed-width sequence number makes the key order the shipping order.
    keys.sort();

    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(target)
        .await
        .map_err(|source| Error::Io {
            path: target.to_path_buf(),
            source,
        })?;
    let mut chain = Chain::default();
    let mut applied = 0;
    for key in keys {
        let object = compress::decompress(&store::get(store, &key).await?).map_err(|error| {
            Error::InvalidWalObject {
                key: key.clone(),
                reason: error.to_string(),
            }
        })?;
        // Verified before anything is written: an object is applied whole or
        // not at all.
        let (page_size, frames) = verify(&key, &object, &mut chain)?;
        if page_size != snapshot_page_size {
            return Err(Error::InvalidWalObject {
                key: key.clone(),
                reason: format!(
                    "page size {page_size} does not match the snapshot's {snapshot_page_size}"
                ),
            });
        }
        for frame in &frames {
            let page = &object[frame.page_range(page_size)];
            // The scanner rejects page number 0, so the offset cannot wrap.
            let offset = u64::from(frame.page_number - 1) * u64::from(page_size);
            file.seek(std::io::SeekFrom::Start(offset))
                .await
                .map_err(|source| Error::Io {
                    path: target.to_path_buf(),
                    source,
                })?;
            file.write_all(page).await.map_err(|source| Error::Io {
                path: target.to_path_buf(),
                source,
            })?;
        }
        // Past the last commit frame the database is exactly this long.
        let commit = frames.last().expect("verified objects end with a commit");
        file.set_len(u64::from(commit.db_size) * u64::from(page_size))
            .await
            .map_err(|source| Error::Io {
                path: target.to_path_buf(),
                source,
            })?;
        applied += 1;
    }
    file.flush().await.map_err(|source| Error::Io {
        path: target.to_path_buf(),
        source,
    })?;
    Ok(applied)
}

/// The checksum chain of one WAL run, carried from each `wal/<seq>` object to
/// the next: the objects are contiguous frame ranges of the same WAL file, so
/// only the first one of a run starts the chain at its own header.
#[derive(Default)]
struct Chain {
    run: Option<WalRun>,
    state: (u32, u32),
}

impl Chain {
    /// A scanner for the frames of `header`, continuing the chain of the
    /// previous object when it belongs to the same WAL run (a checkpoint
    /// between two objects changes the run and starts the chain over).
    fn scan(&self, header: WalHeader) -> WalScan {
        match self.run {
            Some(run) if run == header.run() => WalScan::resume(header, self.state),
            _ => WalScan::new(header),
        }
    }

    /// Remembers where the frames of `header` left the chain.
    fn advance(&mut self, header: WalHeader, scan: &WalScan) {
        self.run = Some(header.run());
        self.state = scan.state();
    }
}

/// Parses `object` (a WAL header plus the frames shipped after the previous
/// object) against `chain` and rejects it unless it is a complete sequence of
/// verified frames ending in a commit frame. Returns the page size and the
/// frames to apply.
fn verify(key: &str, object: &[u8], chain: &mut Chain) -> Result<(u32, Vec<wal::Frame>)> {
    let invalid = |reason: String| Error::InvalidWalObject {
        key: key.to_owned(),
        reason,
    };
    let header = WalHeader::parse(object).map_err(|error| invalid(error.to_string()))?;
    let mut scan = chain.scan(header);
    let frames = scan
        .push(&object[wal::HEADER_SIZE..])
        .map_err(|error| invalid(error.to_string()))?;
    if frames.is_empty() {
        return Err(invalid("no frames".to_owned()));
    }
    if scan.next_offset() as usize != object.len() {
        return Err(invalid(format!(
            "only {} of {} bytes are valid frames",
            scan.next_offset(),
            object.len()
        )));
    }
    if !frames.last().is_some_and(wal::Frame::is_commit) {
        return Err(invalid("does not end with a commit frame".to_owned()));
    }
    chain.advance(header, &scan);
    Ok((header.page_size, frames))
}

/// `PRAGMA integrity_check` on `path`, opened read-only.
async fn check_integrity(path: &Path) -> Result<()> {
    let url = format!("sqlite://{}?mode=ro", path.display());
    let db = Database::connect(url).await?;
    let statement = Statement::from_string(DbBackend::Sqlite, "PRAGMA integrity_check".to_owned());
    let row: QueryResult = db
        .query_one_raw(statement)
        .await?
        .ok_or_else(|| Error::Integrity("integrity_check returned no rows".to_owned()))?;
    let result: String = row.try_get("", "integrity_check")?;
    if result != "ok" {
        return Err(Error::Integrity(format!("{path:?}: {result}")));
    }
    Ok(())
}

/// `<to>.restoring`: where a restore builds the file before it moves it into
/// place.
fn restoring_path(to: &Path) -> PathBuf {
    sidecar(to, ".restoring")
}

/// `<to>.bak`: what a restore that replaces a file of its own choosing keeps
/// (spec 07 §Restore step 4).
fn backup_path(to: &Path) -> PathBuf {
    sidecar(to, ".bak")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    #[test]
    fn sibling_paths_are_derived_from_the_target() {
        let to = Path::new("/tmp/autosched/app.db");
        assert_eq!(
            restoring_path(to),
            Path::new("/tmp/autosched/app.db.restoring")
        );
        assert_eq!(backup_path(to), Path::new("/tmp/autosched/app.db.bak"));
        assert_eq!(staged_path(to), Path::new("/tmp/autosched/app.db.restored"));
        assert_eq!(
            marker_path(to),
            Path::new("/tmp/autosched/app.db.restore.json")
        );
        assert_eq!(
            kept_path(to, Utc.with_ymd_and_hms(2026, 10, 28, 1, 30, 45).unwrap()),
            Path::new("/tmp/autosched/app.db.bak-20261028T013045Z")
        );
    }

    #[test]
    fn verify_rejects_a_truncated_object() {
        let mut object = vec![0u8; 4096];
        object[..16].copy_from_slice(b"SQLite format 3\0");
        assert!(matches!(
            verify("k", &object, &mut Chain::default()),
            Err(Error::InvalidWalObject { .. })
        ));
    }
}
