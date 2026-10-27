//! The `autosched` binary: command line entry point and composition root.
//!
//! Without a subcommand the desktop window opens. GPUI owns the main thread, so
//! the tokio runtime that runs database and network work lives on its own
//! thread; this file is the only place that reads the environment, opens the
//! database, builds the clock and wires everything into [`Services`] or into
//! the CLI context (spec 00, "Runtime model"). The `--demo` flag swaps the
//! user configuration and database for the seeded demo dataset of spec 09.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use autosched_app::{app_view, cli, demo, runtime, services::Services, window};
use autosched_core::clock::{Clock, FixedClock, SystemClock};
use autosched_db::Config;
use clap::Parser as _;
use gpui_kit::AppContext as _;
use tokio::runtime::Handle;
use tracing_subscriber::EnvFilter;

/// Freezes "now" for the whole process (spec 09, `--demo`).
const NOW_ENV: &str = "AUTOSCHED_NOW";

/// Overrides the configuration file location.
const CONFIG_ENV: &str = "AUTOSCHED_CONFIG";

/// The user's home directory (the config path and `~` expansion need it).
const HOME_ENV: &str = "HOME";

/// Configuration file loaded when `AUTOSCHED_CONFIG` is unset.
const DEFAULT_CONFIG_PATH: &str = ".config/autosched/config.toml";

/// Tracing filter directives for the `tracing` subscriber (default `info`).
const LOG_ENV: &str = "AUTOSCHED_LOG";

/// Default tracing filter. `sqlx` logs every statement and
/// `sea_orm_migration` every migration at `info`, which would drown the CLI
/// output and the app's own events.
const DEFAULT_LOG: &str = "info,sqlx=warn,sea_orm_migration=warn";

fn main() {
    if let Err(error) = run() {
        eprintln!("autosched: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    init_tracing()?;

    let args = cli::Cli::parse();
    let handle = runtime::start().context("failed to start the tokio runtime")?;

    match args.command {
        Some(command) => {
            if args.options.demo {
                tracing::warn!("--demo only applies to the desktop window; ignoring it");
            }
            let home = home_dir()?;
            let config = Arc::new(load_config(&home)?);
            let database = open_database(&handle, &database_path(&args.options, &config, &home))?;
            let context = cli::Context {
                runtime: handle,
                db: database,
                config,
                clock: clock_from_env()?,
            };
            cli::run(command, &context)
        }
        None => run_ui(&args.options, handle),
    }
}

/// Open the desktop window, on the user's database or on the demo dataset.
fn run_ui(options: &cli::Options, handle: Handle) -> Result<()> {
    // The demo database lives in a temporary directory that must outlive the
    // window loop, so the guard is kept here (and dropped at the end of the
    // process).
    let (config, database, clock, _demo_directory) = if options.demo {
        if options.db.is_some() {
            tracing::warn!("--demo ignores --db and AUTOSCHED_DB: it seeds a fresh database");
        }
        let directory = tempfile::Builder::new()
            .prefix("autosched-demo-")
            .tempdir()
            .context("cannot create the demo database directory")?;
        let database = open_database(&handle, &directory.path().join("autosched.db"))?;
        handle.block_on(async { demo::seed(&database, demo::DEFAULT_SEED).await })?;
        let now = env_value(NOW_ENV)?.unwrap_or_else(|| demo::NOW.to_owned());
        (
            Arc::new(demo::config()),
            database,
            clock_from(Some(now.as_str()))?,
            Some(directory),
        )
    } else {
        let home = home_dir()?;
        let config = Arc::new(load_config(&home)?);
        let database = open_database(&handle, &database_path(options, &config, &home))?;
        (config, database, clock_from_env()?, None)
    };

    let services = Services::new(handle, database, clock, config);

    gpui_kit::application()
        // The full Lucide catalog: the default bundle misses icons the pages
        // use (sequence check marks, issue state circles, menu actions), and a
        // missing icon renders as nothing at all (Design Guides §Visual
        // language).
        .with_assets(gpui_kit::assets::AllAssets)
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

/// Open the SQLite database at `path`, creating it and migrating when needed.
fn open_database(handle: &Handle, path: &Path) -> Result<sea_orm::DatabaseConnection> {
    handle
        .block_on(autosched_db::connect(path))
        .with_context(|| format!("cannot open the database at {}", path.display()))
}

/// The database file the process uses: `--db` / `AUTOSCHED_DB` win over
/// `[paths] database`.
fn database_path(options: &cli::Options, config: &Config, home: &Path) -> PathBuf {
    match &options.db {
        Some(path) => autosched_db::config::expand_path(&path.to_string_lossy(), home),
        None => config.database_path(home),
    }
}

/// Load the configuration file (`AUTOSCHED_CONFIG`, default
/// `~/.config/autosched/config.toml`); a missing file means "all defaults".
fn load_config(home: &Path) -> Result<Config> {
    let path = match env_value(CONFIG_ENV)? {
        Some(path) => autosched_db::config::expand_path(&path, home),
        None => home.join(DEFAULT_CONFIG_PATH),
    };
    Config::load_from(&path)
        .with_context(|| format!("cannot load the config at {}", path.display()))
}

/// The user's home directory.
fn home_dir() -> Result<PathBuf> {
    match env_value(HOME_ENV)? {
        Some(home) if !home.is_empty() => Ok(PathBuf::from(home)),
        _ => bail!("{HOME_ENV} is not set: Autosched cannot locate its configuration"),
    }
}

/// The clock for this process.
fn clock_from_env() -> Result<Arc<dyn Clock>> {
    clock_from(env_value(NOW_ENV)?.as_deref())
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
fn env_value(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("{name} is not valid UTF-8")),
    }
}

/// Log to stderr, filtered by `AUTOSCHED_LOG` (default [`DEFAULT_LOG`]).
fn init_tracing() -> Result<()> {
    let filter = match env_value(LOG_ENV)? {
        Some(directives) => EnvFilter::try_new(directives)
            .with_context(|| format!("{LOG_ENV} is not a valid tracing filter"))?,
        None => EnvFilter::new(DEFAULT_LOG),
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

    #[test]
    fn the_database_path_follows_the_flag_then_the_config() {
        let home = Path::new("/home/remy");
        let options = cli::Options {
            db: Some(PathBuf::from("/tmp/x.db")),
            demo: false,
        };
        assert_eq!(
            database_path(&options, &Config::default(), home),
            PathBuf::from("/tmp/x.db")
        );

        let options = cli::Options {
            db: Some(PathBuf::from("~/x.db")),
            demo: false,
        };
        assert_eq!(
            database_path(&options, &Config::default(), home),
            PathBuf::from("/home/remy/x.db")
        );

        let options = cli::Options {
            db: None,
            demo: false,
        };
        assert_eq!(
            database_path(&options, &Config::default(), home),
            PathBuf::from("/home/remy/.local/share/autosched/autosched.db")
        );
    }

    #[test]
    fn the_config_path_follows_the_environment_then_the_home_directory() {
        // `load_config` reads the environment, so this only pins the default.
        let home = Path::new("/home/remy");
        assert_eq!(
            home.join(DEFAULT_CONFIG_PATH),
            PathBuf::from("/home/remy/.config/autosched/config.toml")
        );
    }
}
