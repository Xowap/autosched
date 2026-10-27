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
//! * [`config`] parses `config.toml`; the environment is read by the
//!   composition root (`autosched-app`), never here.
//! * [`testing::memory_db`] is the migrated in-memory database used by tests.

#[macro_use]
mod macros;

pub mod config;
pub mod connect;
pub mod entity;
pub mod error;
pub mod position;
pub mod repo;
pub mod row;
pub mod testing;
pub mod vector;

/// The migration crate, re-exported so callers can reach [`migration::Migrator`].
pub use autosched_migration as migration;

pub use config::Config;
pub use connect::{checkpoint_truncate, connect, connect_url};
pub use error::{Error, Result};
