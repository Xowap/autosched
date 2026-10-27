//! Autosched application library: the desktop shell, the command line and the
//! services they share.
//!
//! The binary ([`cli`]) parses the command line and either runs a subcommand or
//! opens the window that renders [`app_view::AppView`]. `main.rs` is the
//! composition root: it builds the tokio runtime, the clock and
//! [`services::Services`] and injects them into the shell, which passes them to
//! its tab views.

pub mod app_view;
pub mod cli;
pub mod runtime;
pub mod services;
pub mod views;
pub mod window;

#[cfg(feature = "test-support")]
pub mod shots;
