//! `autosched-db` — SQLite persistence for Autosched.
//!
//! * [`connect`] opens a database, applies the pragmas of
//!   `docs/spec/01-data-model.md` and runs the migrations.
//! * [`entity`] holds the sea-orm entities (one module per table).
//! * [`row`] holds the plain row types the repositories return; types that
//!   exist in `autosched-core` are returned as core types instead
//!   (`IssueGraph`, `WorkEvent`, `WorkInterval`).
//! * [`repo`] holds the repositories themselves (Repository pattern: all SQL
//!   lives there).
//! * [`settings`] is the typed configuration model stored in the `setting`
//!   table under `config.<section>` (`docs/spec/12-application.md` §2);
//!   [`secrets`] is the `Secrets` seam the API keys go through (OS keyring, or
//!   the in-memory/file implementations of the tests), and [`paths`] locates
//!   the files Autosched owns.
//! * [`testing::memory_db`] is the migrated in-memory database used by tests.

#[macro_use]
mod macros;

pub mod connect;
pub mod entity;
pub mod error;
pub mod paths;
pub mod position;
pub mod repo;
pub mod row;
pub mod secrets;
pub mod settings;
pub mod testing;
pub mod vector;

/// The migration crate, re-exported so callers can reach [`migration::Migrator`].
pub use autosched_migration as migration;

pub use connect::{checkpoint_truncate, connect, connect_url};
pub use error::{Error, Result};
pub use settings::Settings;
