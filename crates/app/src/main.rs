//! The `autosched` binary: command line entry point and composition root.
//!
//! Without a subcommand the desktop window opens. GPUI owns the main thread, so
//! the tokio runtime that runs database and network work lives on its own
//! thread; this file is the only place that reads the environment, builds the
//! concrete implementations and wires them into `Services` (spec 00, "Runtime
//! model").

use std::sync::Arc;

use anyhow::{Context as _, Result};
use autosched_app::{app_view, cli, runtime, services::Services, window};
use autosched_core::clock::{Clock, FixedClock, SystemClock};
use clap::Parser as _;
use gpui_kit::AppContext as _;
use tracing_subscriber::EnvFilter;

/// Freezes "now" for the whole process (spec 09, `--demo`).
const NOW_ENV: &str = "AUTOSCHED_NOW";

/// Tracing filter directives for the `tracing` subscriber (default `info`).
const LOG_ENV: &str = "AUTOSCHED_LOG";

fn main() {
    if let Err(error) = run() {
        eprintln!("autosched: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    init_tracing()?;

    let cli = cli::Cli::parse();
    match cli.command {
        Some(command) => cli::run(command),
        None => run_ui(&cli.options),
    }
}

/// Open the desktop window on the shell.
fn run_ui(options: &cli::Options) -> Result<()> {
    if options.demo {
        tracing::warn!(
            "--demo: the seeded demo dataset arrives with the app data wiring; \
             starting on an empty database"
        );
    }
    if let Some(path) = &options.db {
        tracing::debug!(path = %path.display(), "database path from --db (not opened yet)");
    }

    let services = build_services()?;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            app_view::bind_keys(cx);

            // A single-window desktop app: closing the window ends the process
            // instead of leaving a running app with nothing on screen.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            gpui_kit::open_window(window::options(), cx, |window, cx| {
                window.set_window_title(window::TITLE);
                cx.new(|cx| app_view::AppView::new(services, window, cx))
            })
            .expect("failed to open the Autosched window");

            cx.activate(true);
        });

    Ok(())
}

/// Build the runtime and the services every view receives.
///
/// The database joins them once the persistence layer exists (`--db` and
/// `AUTOSCHED_DB` are parsed but not opened yet).
fn build_services() -> Result<Services> {
    let handle = runtime::start().context("failed to start the tokio runtime")?;
    Ok(Services::new(handle, None, clock_from_env()?))
}

/// The clock for this process.
fn clock_from_env() -> Result<Arc<dyn Clock>> {
    clock_from(env_optional(NOW_ENV)?.as_deref())
}

/// Build the clock for a `AUTOSCHED_NOW` value: an RFC 3339 timestamp freezes
/// time, an unset variable means the system clock.
fn clock_from(value: Option<&str>) -> Result<Arc<dyn Clock>> {
    let Some(value) = value else {
        return Ok(Arc::new(SystemClock));
    };

    let clock = FixedClock::from_rfc3339(value.trim())
        .with_context(|| format!("{NOW_ENV} must be an RFC 3339 timestamp, got {value:?}"))?;

    Ok(Arc::new(clock))
}

/// Read an optional environment variable; a value that is not UTF-8 is an
/// error, never "unset".
fn env_optional(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("{name} is not valid UTF-8")),
    }
}

/// Log to stderr, filtered by `AUTOSCHED_LOG` (default `info`).
fn init_tracing() -> Result<()> {
    let filter = match env_optional(LOG_ENV)? {
        Some(directives) => EnvFilter::try_new(directives)
            .with_context(|| format!("{LOG_ENV} is not a valid tracing filter"))?,
        None => EnvFilter::new("info"),
    };

    tracing_subscriber::fmt().with_env_filter(filter).init();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone as _, Utc};

    fn instant() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
            .single()
            .expect("a valid instant")
    }

    #[test]
    fn an_offset_timestamp_is_normalised_to_utc() {
        let clock = clock_from(Some("2026-10-27T10:00:00+01:00")).expect("a valid timestamp");
        assert_eq!(clock.now(), instant());
    }

    #[test]
    fn an_unset_now_uses_the_system_clock() {
        let clock = clock_from(None).expect("the system clock");
        assert!(clock.now() <= Utc::now());
    }

    #[test]
    fn an_invalid_now_is_an_error_that_names_the_variable_and_the_value() {
        let error = clock_from(Some("not a date")).err().expect("an error");
        let message = format!("{error:#}");
        assert!(message.contains(NOW_ENV), "message was {message:?}");
        assert!(message.contains("not a date"), "message was {message:?}");
    }
}
