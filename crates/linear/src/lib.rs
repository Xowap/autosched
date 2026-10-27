//! `autosched-linear` — the Linear GraphQL client and the sync into the local
//! cache (`docs/spec/02-linear-sync.md`).
//!
//! Read-only: Autosched never writes to Linear.
//!
//! # Layers
//!
//! - [`LinearClient`] is an *Adapter* over `reqwest`: one POST per GraphQL
//!   operation, `Authorization: <api key>` (personal keys are sent bare), and
//!   the exponential backoff of the spec on HTTP 429 or a `RATELIMITED`
//!   GraphQL error. Its base URL is a parameter, so tests point it at a local
//!   mock server; this crate never reads the environment.
//! - [`sync`] pulls what the app needs: the `viewer`, the issues I created or
//!   am assigned (`mine`), the structure closure around them (ancestors,
//!   descendants, blockers) and every relation, then moves that account's
//!   `last_sync` cursor.
//! - [`fetch_by_identifiers`] resolves explicit identifiers (the historical
//!   backfill of 06 §7), recording the ones Linear does not know.
//!
//! Repositories (`Repository` pattern) do all the SQL: issues, relations and
//! settings are written through `autosched-db`.

mod api;
mod client;
mod error;
mod model;
mod sync;

pub use api::{Organization, Viewer};
pub use client::LinearClient;
pub use error::{Error, GraphQlError, Result};
pub use sync::{
    FetchReport, SyncMode, SyncReport, fetch_by_identifiers, last_sync_key, sync,
    unknown_identifiers_key, viewer_key,
};
