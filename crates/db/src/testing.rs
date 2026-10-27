//! Test helpers (docs/spec/01-data-model.md, docs/spec/09-testing.md).

use sea_orm::DatabaseConnection;

/// A migrated in-memory SQLite connection with the standard pragmas applied.
///
/// Fails only if SQLite or the migrations are broken, which is a test-harness
/// invariant; the helper is meant for tests, so it panics instead of
/// returning a `Result`.
pub async fn memory_db() -> DatabaseConnection {
    crate::connect_url("sqlite::memory:")
        .await
        .expect("in-memory sqlite database with migrations")
}
