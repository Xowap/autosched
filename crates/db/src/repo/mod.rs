//! Repositories: the only place that knows SQL.
//!
//! Every function is an async free function taking a connection, and every
//! one returns [`crate::error::Result`]. Rules that the database cannot
//! express (bucket cycles, positions with no room) are enforced here and
//! reported as typed [`crate::error::Error`] variants.

pub mod accounts;
pub mod buckets;
pub mod cursors;
pub mod discards;
pub mod estimates;
pub mod issues;
pub mod jobs;
pub mod logs;
pub mod placements;
pub mod relations;
pub mod settings;
pub mod snoozes;
pub mod tree;
pub(crate) mod util;
pub mod worklog;
