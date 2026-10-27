//! Autosched application library: the desktop shell, the command line and the
//! services they share.
//!
//! The binary [`crate::cli`] parses the command line and either runs a
//! subcommand or opens the window that renders [`crate::app_view::AppView`].

pub mod app_view;
pub mod cli;
pub mod clock;
pub mod runtime;
pub mod services;
pub mod views;
pub mod window;

#[cfg(feature = "test-support")]
pub mod shots;
