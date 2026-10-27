//! Autosched application library: the desktop shell, the command line and the
//! services they share.
//!
//! The binary ([`cli`]) parses the command line and either runs a subcommand or
//! opens the window that renders [`app_view::AppView`]. `main.rs` is the
//! composition root: it builds the tokio runtime, the clock, the database and
//! [`services::Services`] and injects them into the shell, which passes them to
//! its page views.
//!
//! - [`data`]: loading the issue graph, the working week and the scheduling
//!   tree from the database for the CLI and the views.
//! - [`demo`]: the deterministic dataset of `docs/spec/09-testing.md`
//!   (`autosched dev seed`, `--demo`).
//! - [`shell`]: the window chrome of `docs/spec/12-application.md` §1 — the
//!   sidebar destinations, the page header and the extension points the later
//!   shell tasks add to.
//! - [`testing`]: the composition root of the UI integration tests.

pub mod app_view;
pub mod cli;
pub mod data;
pub mod demo;
pub mod runtime;
pub mod services;
pub mod shell;
pub mod views;
pub mod window;

#[cfg(feature = "test-support")]
pub mod shots;
#[cfg(feature = "test-support")]
pub mod testing;
