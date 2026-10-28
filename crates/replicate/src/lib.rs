//! WAL shipping to S3-compatible storage and restore
//! (`docs/spec/07-replication.md`).
//!
//! Litestream-like continuous backup, in-process: the app is the only writer,
//! so the shipper reads the SQLite `-wal` file itself instead of hooking into
//! SQLite.
//!
//! * [`Replicator::start`] spawns the shipping task; [`ReplicatorHandle`]
//!   exposes its [`Status`] (a `watch` channel), `ship_now()` and a `shutdown()`
//!   that ships what is pending.
//! * [`restore`] rebuilds a database from a snapshot plus the shipped WAL
//!   objects.
//! * the WAL format parser (`wal.rs`) is pure and unit-tested on WAL files
//!   written by real SQLite.
//!
//! Everything is injected: the database connection, the
//! [`object_store::ObjectStore`], the key prefix and the [`Clock`]. The
//! composition root (`autosched-app`) builds them; this crate never reads the
//! environment and never talks to S3 itself.
//!
//! [`Clock`]: autosched_core::clock::Clock

mod compress;
mod error;
mod layout;
mod restore;
mod ship;
mod store;
mod wal;

pub use error::{Error, Result, WalError};
pub use layout::{generation_of, generations_prefix, snapshot_key};
pub use restore::{
    PendingRestore, RestoreReport, apply_pending, kept_path, marker_path, restore, stage_restore,
    staged_path,
};
pub use ship::{ReplicationConfig, Replicator, ReplicatorHandle, Status};
