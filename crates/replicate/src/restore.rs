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

use std::path::{Path, PathBuf};
use std::sync::Arc;

use object_store::ObjectStore;
use sea_orm::{ConnectionTrait, Database, DbBackend, QueryResult, Statement};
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

/// Restores `generation` (or the latest one) of `store`/`prefix` into `to`.
///
/// Refuses to replace an existing file unless `force` is set; in that case the
/// old file is renamed to `<to>.bak` first.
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

    if tokio::fs::try_exists(to)
        .await
        .map_err(|source| Error::Io {
            path: to.to_path_buf(),
            source,
        })?
    {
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
    tokio::fs::rename(target, to)
        .await
        .map_err(|source| Error::Io {
            path: to.to_path_buf(),
            source,
        })?;
    Ok(wal_objects)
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

/// `<to>.restoring`.
fn restoring_path(to: &Path) -> PathBuf {
    PathBuf::from(format!("{}.restoring", to.display()))
}

/// `<to>.bak`.
fn backup_path(to: &Path) -> PathBuf {
    PathBuf::from(format!("{}.bak", to.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_paths_are_derived_from_the_target() {
        let to = Path::new("/tmp/autosched/app.db");
        assert_eq!(
            restoring_path(to),
            Path::new("/tmp/autosched/app.db.restoring")
        );
        assert_eq!(backup_path(to), Path::new("/tmp/autosched/app.db.bak"));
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
