//! Connection setup: URL, pragmas and migrations (docs/spec/01-data-model.md).
//!
//! Every connection opened through here gets the pragmas of the spec, and
//! [`connect`] additionally runs [`Migrator::up`] so callers never see an
//! unmigrated database. The WAL is never auto-checkpointed
//! (`wal_autocheckpoint=0`): checkpointing is owned by the replicator.

use std::path::Path;
use std::time::Duration;

use autosched_migration::MigratorTrait;
use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous};
use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};

use crate::error::{Error, Result};

/// `sqlite://<path>?mode=rwc` — SQLite URL of a database file.
fn database_url(path: &Path) -> String {
    format!("sqlite://{}?mode=rwc", path.display())
}

/// Open (creating the file and its parent directory if needed) the SQLite
/// database at `path`, apply the pragmas and run the migrations.
pub async fn connect(path: impl AsRef<Path>) -> Result<DatabaseConnection> {
    let path = path.as_ref();
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|source| Error::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    connect_url(&database_url(path)).await
}

/// Like [`connect`], but for an explicit URL (e.g. `sqlite::memory:`).
pub async fn connect_url(url: &str) -> Result<DatabaseConnection> {
    let mut options = ConnectOptions::new(url.to_owned());
    // One connection: the app is the only writer, so the writers serialize at
    // the pool instead of at SQLite, and what must stay serialized — the WAL
    // shipper's checkpoints, spec 07 — keeps its invariants. A reader waits at
    // most for the query in flight; what it must never wait for is a worker
    // busy in sync code, because sqlx hands a released connection back from a
    // *task* of its own: that is why the CPU-bound steps of the estimation run
    // on the blocking pool (spec 06 §6, spec 08 §Async).
    options.max_connections(1);
    options.map_sqlx_sqlite_opts(apply_pragmas);

    let db = Database::connect(options).await?;
    crate::migration::Migrator::up(&db, None).await?;
    Ok(db)
}

/// The pragmas of the spec (`journal_mode=WAL`, `synchronous=NORMAL`,
/// `foreign_keys=ON`, `busy_timeout=5000`, `wal_autocheckpoint=0`), applied to
/// the underlying sqlx connection options so every pooled connection carries
/// them.
fn apply_pragmas(options: SqliteConnectOptions) -> SqliteConnectOptions {
    options
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        .pragma("wal_autocheckpoint", "0")
}

/// `PRAGMA wal_checkpoint(TRUNCATE)` — the replicator calls this on startup
/// (docs/spec/07-replication.md).
pub async fn checkpoint_truncate(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared("PRAGMA wal_checkpoint(TRUNCATE)")
        .await?;
    Ok(())
}
