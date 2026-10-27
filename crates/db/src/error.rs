//! Error type shared by the connection setup, the repositories and the
//! configuration loader.

/// Result alias for the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong in `autosched-db`.
///
/// Repository functions return this instead of a bare [`sea_orm::DbErr`] so
/// that rule violations (bucket cycles, bad weights, positions with no room
/// left) can be matched on by callers and surfaced to the user.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Any error coming from sea-orm / SQLite.
    #[error(transparent)]
    Db(#[from] sea_orm::DbErr),

    /// Reading, writing or creating a file we own (config, database,
    /// database directory).
    #[error("{path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Parsing a settings section that does not match its model, or a stored
    /// value that is not JSON (see [`Error::Json`] for the latter).
    #[error("{field}: {message}")]
    InvalidSetting {
        /// The field inside its section (`work_hours.start`).
        field: String,
        /// What is wrong with it.
        message: String,
    },

    /// JSON (de)serialization of setting values and JSON payloads.
    #[error("invalid json: {0}")]
    Json(#[from] serde_json::Error),

    /// A cached issue carries a `state_type` outside the six values of
    /// `docs/spec/01-data-model.md`.
    #[error("issue {id}: unknown state type {state_type:?}")]
    UnknownStateType {
        /// Linear UUID of the offending row.
        id: String,
        /// The value found in the `state_type` column.
        state_type: String,
    },

    /// A cached issue carries a priority outside Linear's `0..=4`.
    #[error("issue {id}: priority {priority} is outside 0..=4")]
    InvalidPriority {
        /// Linear UUID of the offending row.
        id: String,
        /// The value found in the `priority` column.
        priority: i32,
    },

    /// A bucket cannot be moved into itself or into one of its descendants.
    #[error("bucket {bucket} cannot be moved into itself or into its descendant {target}")]
    BucketCycle { bucket: i32, target: i32 },

    /// A bucket referenced by id does not exist.
    #[error("bucket {0} does not exist")]
    BucketNotFound(i32),

    /// An account row referenced by id does not exist (`kind` is `linear` or
    /// `everhour`).
    #[error("{kind} account {id} does not exist")]
    AccountNotFound {
        /// Which account table.
        kind: &'static str,
        /// The row id.
        id: i32,
    },

    /// Weight outside `0..=1000`.
    #[error("bucket weight {0} is out of range 0..=1000")]
    InvalidWeight(i32),

    /// Two neighbouring positions leave no room for an insertion; the
    /// siblings must be renumbered with `reorder` first. `None` means "no
    /// neighbour on that side".
    #[error("no room between positions {prev:?} and {next:?}; reorder the siblings first")]
    NoSpaceBetween {
        prev: Option<f64>,
        next: Option<f64>,
    },

    /// A blob of `Vec<f32>` little-endian bytes has a length that is not a
    /// multiple of 4.
    #[error("{bytes} bytes is not a multiple of 4 (f32 little-endian vector)")]
    InvalidVector { bytes: usize },

    /// A lookup by identifier matched several cached issues: the identifier is
    /// unique *per account* (`docs/spec/13-multi-account.md`), so a caller that
    /// cannot say which account must not pick one.
    #[error("the identifier {identifier} is cached for {accounts} accounts: say which one")]
    AmbiguousIdentifier {
        /// The identifier as it was looked up, e.g. `KFF-1`.
        identifier: String,
        /// How many cached issues carry it.
        accounts: usize,
    },
}

impl From<sea_orm::TransactionError<Error>> for Error {
    fn from(error: sea_orm::TransactionError<Error>) -> Self {
        match error {
            sea_orm::TransactionError::Connection(err) => Error::Db(err),
            sea_orm::TransactionError::Transaction(err) => err,
        }
    }
}
