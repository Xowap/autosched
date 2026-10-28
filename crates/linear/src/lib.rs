//! `autosched-linear` — the Linear GraphQL client and the sync into the local
//! cache (`docs/spec/02-linear-sync.md`).
//!
//! Read-only except for one operation: the `issueUpdate` that moves an issue to
//! another workflow state of its team (`docs/spec/02-linear-sync.md`
//! §Mutations), which the pages' "Mark done" and "Mark canceled" commands
//! send.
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
//! - [`LinearClient::set_issue_state`] and [`set_hard_deadline`] are the only
//!   writes: they move an issue to a workflow state of its team, or add/remove
//!   the hard-deadline label and set its due date, and hand back the issue as
//!   Linear now knows it, so the cache is updated from Linear's own answer.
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
pub use model::{TeamStates, WorkflowState, WorkspaceLabel};
pub use sync::{
    FetchReport, HardDeadline, SyncMode, SyncReport, fetch_by_identifiers, label_catalog,
    labels_key, last_sync_key, refresh_labels, set_hard_deadline, set_issue_state, sync,
    team_states, unknown_identifiers_key, viewer_key, workflow_states_key,
};
