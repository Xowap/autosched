//! `autosched-worklog` — work-report ingestion, interval recomputation and
//! reporting (docs/spec/05-work-reports.md §5, §6).
//!
//! The JSONL contract, the interval rules and the report line live in
//! [`autosched_core::worklog`] (pure). This crate is the glue around the
//! outside world:
//!
//! * [`ingest_local`] walks a work-report tree, reads the bytes past each
//!   file's cursor and inserts the events (Repository pattern over
//!   `work_event`).
//! * [`ingest_remote`] does the same on another machine through the
//!   [`RemoteShell`] port — [`SshShell`] in production, a fake in tests.
//! * [`recompute_intervals`] derives `work_interval` from every stored event.
//! * [`report`] renders the `autosched worklog report` lines.
//! * [`backfill_command`] builds the `bun run backfill.ts …` argument vector
//!   of spec 05 §4.
//!
//! Everything the crate touches — the database, the filesystem root, the ssh
//! client and the clock — is passed in by the caller (the composition root);
//! nothing here reads the environment or the home directory. Publishing
//! `DataChanged::Work` after a run (spec 05 §5) belongs to the app, which owns
//! the event bus.

mod backfill;
mod cursor;
mod error;
mod intervals;
mod jsonl;
mod local;
mod remote;
mod report;

pub use backfill::{
    BACKFILL_SCRIPT, BackfillCommand, PLUGIN_DIR_NAME, backfill_command, backfill_script,
};
pub use cursor::{CursorPosition, FileMeta, start_offset};
pub use error::{Error, Result};
pub use intervals::{RecomputeSummary, recompute_intervals};
pub use local::{IngestSummary, LOCAL_SOURCE, ingest_local, work_reports_root};
pub use remote::{
    RemoteFailure, RemoteIngestSummary, RemoteShell, ShellFuture, SshShell, ingest_remote,
    listing_command, tail_command,
};
pub use report::report;
