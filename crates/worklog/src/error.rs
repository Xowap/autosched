//! Errors of the work-report ingestion library.

use std::path::PathBuf;

/// Result alias for the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong while ingesting or reporting work events.
///
/// Remote failures are **not** an [`Error`]: spec 05 §5 requires them to be
/// logged and surfaced without killing the run, so they travel back inside the
/// ingestion summary. This type is reserved for problems that must stop the
/// caller (IO on the local tree, a corrupt cursor, the database).
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Database or repository failure.
    #[error(transparent)]
    Db(#[from] autosched_db::Error),

    /// Reading or walking the work-report tree.
    #[error("{path}: {source}")]
    Io {
        /// Path being read.
        path: PathBuf,
        /// Underlying IO error.
        #[source]
        source: std::io::Error,
    },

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

    /// A command run through a [`crate::RemoteShell`] failed (spawn failure or
    /// non-zero exit status).
    #[error("ssh command {command:?} failed: {message}")]
    Remote {
        /// The command that was run on the remote host.
        command: String,
        /// Exit status or stderr of the failed command.
        message: String,
    },
}
