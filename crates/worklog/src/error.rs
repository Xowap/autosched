//! Errors of the work-report ingestion library.

use std::path::PathBuf;

/// Result alias for the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong while ingesting, installing or reporting work
/// events.
///
/// A remote *command* that failed is not an [`Error`] of its own: spec 05 §5
/// requires ingestion failures to be logged and surfaced without killing the
/// run, so they travel back inside the ingestion summary as
/// [`crate::RemoteFailure`]. Where a command's failure must stop the caller
/// (a machine that cannot be reached or written to, a plugin install that did
/// not take), it is wrapped in [`Error::Remote`]. The rest — IO on the local
/// tree, a corrupt cursor, the database, a plugin that does not describe
/// itself — lives here too.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Database or repository failure.
    #[error(transparent)]
    Db(#[from] autosched_db::Error),

    /// A command on a machine failed.
    #[error(transparent)]
    Remote(#[from] crate::RemoteFailure),

    /// The OpenCode plugin cannot be installed, or what is installed is not
    /// the plugin we know (spec 05 §3).
    #[error("the work-report plugin: {0}")]
    Plugin(String),

    /// The OpenCode configuration file cannot be read or edited (spec 05 §3):
    /// it is not plain JSON, or what it holds is not a plugin list.
    #[error("the OpenCode config: {0}")]
    Config(String),

    /// The history backfill script did not run, or did not report what it did
    /// (spec 05 §4).
    #[error("the work-report backfill: {0}")]
    Backfill(String),

    /// A manual event (the application's own Start working / Stop working,
    /// spec 08 §Quick actions) could not be turned into a contract line.
    #[error("the manual work event: {message}")]
    Manual {
        /// What went wrong.
        message: String,
    },

    /// Reading or walking the work-report tree.
    #[error("{path}: {source}")]
    Io {
        /// Path being read.
        path: PathBuf,
        /// Underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// Talking to the backup bucket (spec 05 §5: the live events on S3).
    #[error("the S3 bucket: {0}")]
    ObjectStore(#[from] object_store::Error),

    /// The `position` of an `ingest_cursor` row is not the JSON map of file
    /// offsets this crate writes. Cursors are never guessed at: an unreadable
    /// cursor is a bug or a foreign writer, not something to reset silently.
    #[error("ingest cursor {cursor:?} is not a map of file offsets: {message}")]
    Cursor {
        /// `ingest_cursor.source` of the offending row.
        cursor: String,
        /// Why it could not be read.
        message: String,
    },
}
