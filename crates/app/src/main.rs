//! The `autosched` binary: command line entry point and GPUI startup.
//!
//! Without a subcommand the desktop window opens. GPUI owns the main thread,
//! so the tokio runtime that runs database and network work lives on its own
//! thread and is reached through the `Services` global (spec 00).

use anyhow::Result;
use autosched_app::{app_view, cli, clock, services::Services, window};
use clap::Parser as _;
use gpui_kit::AppContext as _;
use tracing_subscriber::EnvFilter;

fn main() {
    if let Err(error) = run() {
        eprintln!("autosched: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    init_tracing();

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

    let services = Services::without_database(clock::clock_from_env()?)?;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.set_global(services);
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
                cx.new(|cx| app_view::AppView::new(window, cx))
            })
            .expect("failed to open the Autosched window");

            cx.activate(true);
        });

    Ok(())
}

/// Log to stderr, filtered by `AUTOSCHED_LOG` (default `info`).
fn init_tracing() {
    let filter =
        EnvFilter::try_from_env("AUTOSCHED_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}
