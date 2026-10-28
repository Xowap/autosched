//! Errors of `autosched-replicate`.

/// Result alias for this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong shipping or restoring a database.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The database connection or a statement failed.
    #[error(transparent)]
    Db(#[from] sea_orm::DbErr),

    /// Opening the database (pragmas, migrations) failed.
    #[error(transparent)]
    Database(#[from] autosched_db::Error),

    /// Reading or writing a file of ours (the database, its WAL, the snapshot
    /// or the restore target).
    #[error("{path}: {source}")]
    Io {
        /// The file that could not be read or written.
        path: std::path::PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },

    /// A WAL file (or a shipped WAL object) is malformed.
    #[error(transparent)]
    Wal(#[from] WalError),

    /// The object store refused an operation.
    #[error(transparent)]
    Store(#[from] object_store::Error),

    /// (De)serializing a manifest object.
    #[error("invalid json: {0}")]
    Json(#[from] serde_json::Error),

    /// `latest.json` (or the requested generation) is not in the bucket.
    #[error("no generation to restore: {0}")]
    NoGeneration(String),

    /// A restore was staged (its marker is there) and neither the file it
    /// produced nor a database to open: applying it would leave the process with
    /// nothing.
    #[error("the restore staged for {0} left neither the staged file nor a database")]
    NoStagedRestore(std::path::PathBuf),

    /// The restore target exists and `force` was not given.
    #[error("{0} exists; pass force to replace it (the old file is kept as .bak)")]
    TargetExists(std::path::PathBuf),

    /// A restored file failed `PRAGMA integrity_check`.
    #[error("restored database is corrupt: {0}")]
    Integrity(String),

    /// The database file is not a whole number of pages, so reading it (or
    /// uploading it) while SQLite wrote to it would ship garbage.
    #[error("database file is {bytes} bytes, not a multiple of the {page_size}-byte page size")]
    MisalignedDatabase {
        /// Size of the file we read.
        bytes: usize,
        /// Page size from its header.
        page_size: u32,
    },

    /// A shipped WAL object is not a complete run of verified frames of its
    /// WAL run (bad zstd, header, checksum chain, or no commit frame) — the
    /// chain of objects is broken and transactions would be lost.
    #[error("wal object {key} is invalid: {reason}")]
    InvalidWalObject {
        /// Object key of the offending object.
        key: String,
        /// Why it was rejected.
        reason: String,
    },

    /// (De)compressing a shipped object failed.
    #[error("zstd {operation}: {source}")]
    Compression {
        /// `compress` or `decompress`.
        operation: &'static str,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },

    /// The shipping task is no longer running.
    #[error("the replication task is gone")]
    TaskGone,
}

/// A malformed WAL header or frame.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WalError {
    /// The buffer is shorter than the 32-byte WAL header.
    #[error("wal header: {got} bytes, expected at least {expected}")]
    HeaderTooShort {
        /// Bytes available.
        got: usize,
        /// Bytes needed.
        expected: usize,
    },

    /// The first four bytes are not a known WAL magic number.
    #[error("unknown wal magic {0:#010x} (expected 0x377f0682 or 0x377f0683)")]
    BadMagic(u32),

    /// The file format version is not the one this build knows.
    #[error("unsupported wal file format version {0}")]
    BadVersion(u32),

    /// The page size is not a power of two between 512 and 65536.
    #[error("invalid wal page size {0}")]
    BadPageSize(u32),

    /// The stored checksum does not match the checksum of the first 24 bytes.
    #[error(
        "wal header checksum mismatch: stored ({stored_1:#010x}, {stored_2:#010x}), computed ({computed_1:#010x}, {computed_2:#010x})"
    )]
    HeaderChecksum {
        /// First half of the stored checksum.
        stored_1: u32,
        /// Second half of the stored checksum.
        stored_2: u32,
        /// First half of the computed checksum.
        computed_1: u32,
        /// Second half of the computed checksum.
        computed_2: u32,
    },

    /// Checksums are computed over 32-bit words, so the input must be a
    /// multiple of 8 bytes.
    #[error("{0} bytes is not a multiple of 8; the wal checksum needs whole 32-bit pairs")]
    UnalignedChecksum(usize),

    /// The bytes are not a SQLite database file (no header magic).
    #[error("not a sqlite database ({bytes} bytes)")]
    NotADatabase {
        /// Size of the buffer we looked at.
        bytes: usize,
    },
}
