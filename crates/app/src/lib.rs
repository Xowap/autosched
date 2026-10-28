//! Autosched application library: the desktop shell, its windows and the
//! services they share.
//!
//! `main.rs` is the composition root: it builds the tokio runtime, the clock,
//! the database, the settings, the secret store and the clients, and injects
//! them as [`services::Services`] into the shell, which passes them to its
//! views. There is no command line for the user (`docs/spec/12-application.md`):
//! the binary only takes the developer flags `--db` and `--demo`.
//!
//! - [`data`]: loading the issue graph, the working week and the scheduling
//!   tree from the database for the views.
//! - [`demo`]: the deterministic dataset of `docs/spec/09-testing.md`
//!   (`--demo`).
//! - [`issue_state`]: the "Mark done" / "Mark canceled" write of
//!   `docs/spec/02-linear-sync.md` §Mutations and their controls.
//! - [`export`]: the Export to Everhour preview window of
//!   `docs/spec/11-everhour-export.md` §3b.
//! - [`shell`]: the window chrome of `docs/spec/12-application.md` §1 — the
//!   sidebar destinations, the page header and the title bar.
//! - [`jobs`]: the background jobs of `docs/spec/12-application.md` §5 — the
//!   runner, its clients, its status and the log layer.
//! - [`machines`]: the machines the work-report actions run on
//!   (`docs/spec/05-work-reports.md` §3, §4).
//! - [`settings`]: the Settings window of `docs/spec/12-application.md` §2.
//! - [`secrets`]: the OS keyring behind the `Secrets` seam.
//! - [`text`]: the short text the pages and the job summaries share (a day
//!   count, a day's name, a local time).
//! - [`clients`]: the one place the clients of every service are built.
//! - [`connections`]: the clients the Settings window tests.
//! - [`testing`]: the composition root of the UI integration tests.

pub mod app_view;
pub mod clients;
pub mod connections;
pub mod data;
pub mod demo;
pub mod export;
pub mod issue_state;
pub mod jobs;
pub mod machines;
pub mod quick_actions;
pub mod runtime;
pub mod secrets;
pub mod services;
pub mod settings;
pub mod shell;
pub mod text;
pub mod views;
pub mod window;

#[cfg(feature = "test-support")]
pub mod shots;
#[cfg(feature = "test-support")]
pub mod testing;
