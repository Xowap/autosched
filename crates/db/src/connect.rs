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
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement,
};

use crate::error::{Error, Result};

/// Pragmas applied to every SQLite connection, in spec order.
pub const PRAGMAS: &[&str] = &[
    "journal_mode=WAL",
    "synchronous=NORMAL",
    "foreign_keys=ON",
    "busy_timeout=5000",
    "wal_autocheckpoint=0",
];

/// `sqlite://<path>?mode=rwc` — SQLite URL of a database file.
pub fn database_url(path: impl AsRef<Path>) -> String {
    format!("sqlite://{}?mode=rwc", path.as_ref().display())
}

/// Open (creating it if needed) the SQLite database at `path`, apply the
/// pragmas and run the migrations.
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
    // One connection: the app is the only writer and the pool must stay
    // predictable for the WAL shipper.
    options.max_connections(1);
    options.map_sqlx_sqlite_opts(apply_pragmas);

    let db = Database::connect(options).await?;
    crate::migration::Migrator::up(&db, None).await?;
    Ok(db)
}

/// Apply [`PRAGMAS`] to the underlying sqlx connection options, so every
/// pooled connection carries them.
pub fn apply_pragmas(options: SqliteConnectOptions) -> SqliteConnectOptions {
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

/// Read a pragma value, for tests and diagnostics. Integer pragmas are
/// rendered as decimal strings; when the column has another name than the
/// pragma itself (e.g. `PRAGMA busy_timeout` returns `timeout`), the single
/// result column is used.
pub async fn pragma(db: &DatabaseConnection, name: &str) -> Result<Option<String>> {
    let stmt = Statement::from_string(DbBackend::Sqlite, format!("PRAGMA {name}"));
    let Some(row) = db.query_one_raw(stmt).await? else {
        return Ok(None);
    };
    if let Ok(text) = row.try_get::<String>("", name) {
        return Ok(Some(text));
    }
    if let Ok(number) = row.try_get::<i64>("", name) {
        return Ok(Some(number.to_string()));
    }
    if let Ok(text) = row.try_get_by_index::<String>(0) {
        return Ok(Some(text));
    }
    Ok(row
        .try_get_by_index::<i64>(0)
        .ok()
        .map(|value| value.to_string()))
}
