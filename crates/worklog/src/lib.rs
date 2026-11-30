//! `autosched-worklog` — work-report ingestion, interval recomputation and
//! reporting (docs/spec/05-work-reports.md §5, §6), plus the two actions that
//! produce those reports: installing the OpenCode plugin (§3) and rebuilding
//! the history from OpenCode's database (§4).
//!
//! The JSONL contract, the interval rules and the report line live in
//! [`autosched_core::worklog`] (pure). This crate is the glue around the
//! outside world:
//!
//! * [`ingest_local`] walks a work-report tree, reads the bytes past each
//!   file's cursor and inserts the events (Repository pattern over
//!   `work_event`).
//! * [`ingest_s3`] reads the live events of every machine that uploads them to
//!   the backup bucket (spec 05 §5): the machines are discovered by a delimiter
//!   listing, and each machine's cursor is the timestamp of the newest key
//!   ingested.
//! * [`ingest_remote`] does the same on another machine through the
//!   [`Shell`] port — [`SshShell`] in production, [`LocalShell`] for this
//!   machine, a fake in tests.
//! * [`recompute_intervals`] derives `work_interval` from every stored event.
//! * [`forget_reports`] replaces what a report tree produced before it is read
//!   again: the events of the sessions the tree covers are dropped and its
//!   cursor reset, which is how **Import history** applies a new detector to
//!   already-ingested history (spec 05 §4).
//! * [`ManualEvent`] is the application's own **Start working** / **Stop
//!   working**: a `manual` marker or an `end` appended to this machine's live
//!   report file (spec 08 §Quick actions), which the ordinary ingestion then
//!   picks up like any captured event.
//! * [`report`] renders the `autosched worklog report` lines.
//! * [`backfill_command`] builds the `bun run backfill.ts …` argument vector of
//!   spec 05 §4 and [`run_backfill`] runs it on a machine.
//! * [`plugin`] enables the OpenCode plugin on a machine (spec 05 §3): the
//!   entry in its `opencode.json(c)` (edited by [`opencode_config`]), the
//!   backfill sources this build carries, and the heartbeat the loaded plugin
//!   writes — the two answers that tell "configured" from "loaded".
//! * [`write_upload_credentials`] writes the plugin's S3 upload credentials on
//!   a machine over the shell's **stdin** (spec 05 §3a), reported only under a
//!   redacted label so the secret never reaches a failure, a log or Activity.
//!
//! Everything the crate touches — the database, the filesystem root, the shells
//! and the clock — is passed in by the caller (the composition root); nothing
//! here reads the environment or the home directory. Publishing
//! `DataChanged::Work` after a run (spec 05 §5) belongs to the app, which owns
//! the event bus.

mod backfill;
mod cursor;
mod error;
mod intervals;
mod jsonl;
mod local;
mod manual;
mod opencode_config;
mod plugin;
mod reimport;
mod remote;
mod report;
mod s3;
mod shell;
mod upload;

pub use backfill::{
    BackfillCommand, BackfillRun, backfill_command, backfill_command_line, backfill_script,
    run_backfill,
};
pub use error::{Error, Result};
pub use intervals::{RecomputeSummary, recompute_intervals};
pub use local::{IngestSummary, LOCAL_SOURCE, covered_sessions, ingest_local, work_reports_root};
pub use manual::{ManualEvent, event_path};
pub use opencode_config::{PLUGIN_PACKAGE, PluginOptions};
pub use plugin::{
    CONFIG_FILE, CONFIG_FILE_JSONC, HEARTBEAT_FILE, Heartbeat, InstallReport, LoadedPlugin,
    NO_HEARTBEAT_MARKER, NO_PLUGIN_MARKER, PLUGIN_DIR_NAME, PLUGIN_GONE_MARKER, PluginSource,
    PluginStatus, REMOTE_BACKFILL_ROOT, REMOTE_PLUGIN_BACKUP_ROOT, REMOTE_PLUGIN_DIR, UploadStatus,
    backfill_root, configured_plugin, install_plugin, installed_plugin_version, plugin_backup_root,
    plugin_dir, plugin_running, read_heartbeat, read_plugin, write_sources,
};
pub use reimport::{ReplaceSummary, forget_reports};
pub use remote::{
    RemoteIngestSummary, ingest_remote, list_reports, listing_command, remote_covered_sessions,
    remote_source, tail_command,
};
pub use report::report;
pub use s3::{S3IngestSummary, ingest_s3};
pub use shell::{
    CommandOutput, LocalShell, RemoteFailure, Shell, ShellFuture, SshShell, format_ssh_args,
    parse_ssh_args,
};
pub use upload::{
    REMOTE_UPLOAD_CREDENTIALS_PATH, UploadCredentials, upload_credentials_path,
    write_upload_credentials,
};
