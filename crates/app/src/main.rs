//! The `autosched` binary: the desktop application and its composition root.
//!
//! There is no command line for the user (`docs/spec/12-application.md`):
//! everything (configuration, sync status, errors, diagnostics) is visible and
//! operable in the UI, and all state lives in SQLite except the secrets, which
//! live in the OS keyring. The binary accepts the two developer flags of the
//! spec, `--db <path>` and `--demo`.
//!
//! GPUI owns the main thread, so the tokio runtime that runs database and
//! network work lives on its own thread. This file is the only place that reads
//! the environment, opens the database, builds the clock, the settings, the
//! secret store and the clients, and wires everything into
//! [`Services`] (spec 00, "Runtime model").

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use autosched_app::connections::LiveConnections;
use autosched_app::jobs::SqliteLogs;
use autosched_app::secrets::KeyringSecrets;
use autosched_app::services::Process;
use autosched_app::{app_view, demo, runtime, services::Services, window};
use autosched_core::clock::{Clock, FixedClock, SystemClock};
use autosched_db::paths::default_database_path;
use autosched_db::repo;
use autosched_db::secrets::{FileSecrets, MemorySecrets, Secrets};
use autosched_db::settings::Settings;
use clap::Parser;
use gpui_kit::AppContext as _;
use sea_orm::DatabaseConnection;
use tokio::runtime::Handle;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

/// Freezes "now" for the whole process (spec 09, `--demo`).
const NOW_ENV: &str = "AUTOSCHED_NOW";

/// The user's home directory: the default database path and the `~` expansion
/// of the excluded directories need it.
const HOME_ENV: &str = "HOME";

/// The XDG data directory (`docs/spec/05-work-reports.md` §1: the work reports
/// live under `$XDG_DATA_HOME/autosched/work-reports`).
const DATA_HOME_ENV: &str = "XDG_DATA_HOME";

/// The XDG config directory (`docs/spec/05-work-reports.md` §3: OpenCode's
/// plugins live under `$XDG_CONFIG_HOME/opencode/plugins`).
const CONFIG_HOME_ENV: &str = "XDG_CONFIG_HOME";

/// Names the file of the test keyring (`docs/spec/10-e2e.md`): the app then
/// stores its secrets there instead of in the user's keyring.
const TEST_KEYRING_ENV: &str = "AUTOSCHED_TEST_KEYRING";

/// Tracing filter directives for the `tracing` subscriber (default `info`).
const LOG_ENV: &str = "AUTOSCHED_LOG";

/// Default tracing filter. `sqlx` logs every statement and
/// `sea_orm_migration` every migration at `info`, which would drown the app's
/// own events.
const DEFAULT_LOG: &str = "info,sqlx=warn,sea_orm_migration=warn";

/// The developer flags of `docs/spec/12-application.md`: nothing else is on the
/// command line.
#[derive(Debug, Parser)]
#[command(
    name = "autosched",
    version,
    about = "What should I work on next?",
    long_about = "Autosched reads your Linear tickets, your past working time and your \
                  deadlines, and suggests the next ticket to pick up. Everything is \
                  configured in the app's Settings window; --db and --demo are developer \
                  flags."
)]
struct Args {
    /// Path of the SQLite database (`AUTOSCHED_DB` is the environment
    /// equivalent); the default is `~/.local/share/autosched/autosched.db`.
    #[arg(long, global = true, value_name = "PATH", env = "AUTOSCHED_DB")]
    db: Option<PathBuf>,

    /// Start on a freshly seeded demo database with a fixed "now", and a
    /// throwaway keyring.
    #[arg(long, global = true)]
    demo: bool,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("autosched: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = Args::parse();
    let handle = runtime::start().context("failed to start the tokio runtime")?;
    let home = home_dir()?;
    if args.demo && env_value(TEST_KEYRING_ENV)?.is_some() {
        tracing::warn!("--demo ignores {TEST_KEYRING_ENV}: it uses a throwaway secret store");
    }
    let secrets = secrets(&home, args.demo)?;

    // The demo database lives in a temporary directory that must outlive the
    // window loop, so the guard is kept here (and dropped at the end of the
    // process). The demo's work reports live *inside* that directory: a demo
    // reads (and writes) nothing of the machine it runs on.
    let (settings, database, clock, path, data_dir, config_dir, _demo_directory) = if args.demo {
        if args.db.is_some() {
            tracing::warn!("--demo ignores --db and AUTOSCHED_DB: it seeds a fresh database");
        }
        let directory = tempfile::Builder::new()
            .prefix("autosched-demo-")
            .tempdir()
            .context("cannot create the demo database directory")?;
        let path = directory.path().join("autosched.db");
        let database = open_database(&handle, &path)?;
        handle.block_on(async { demo::seed(&database, demo::DEFAULT_SEED).await })?;
        let now = env_value(NOW_ENV)?.unwrap_or_else(|| demo::NOW.to_owned());
        (
            demo::settings(),
            database,
            clock_from(Some(now.as_str()))?,
            None,
            // The demo's reports and the plugin it installs live *inside* its
            // own temporary directory: a demo never touches the user's data or
            // config directory.
            directory.path().to_path_buf(),
            directory.path().join("config"),
            Some(directory),
        )
    } else {
        let path = database_path(&args, &home);
        // A restore of a previous run is finished here, before the database is
        // opened: the file it staged takes the place of the one in use, with its
        // WAL, and the run is recorded in the restored database
        // (`docs/spec/07-replication.md` §Restore, spec 12 §2).
        handle
            .block_on(autosched_app::jobs::finish_pending_restore(&path))
            .context("cannot finish the restore of the previous run")?;
        let database = open_database(&handle, &path)?;
        let settings = handle
            .block_on(async { load_settings(&database).await })
            .context("cannot read the settings")?;
        (
            settings,
            database,
            clock_from_env()?,
            Some(path),
            data_dir(&home)?,
            config_dir(&home)?,
            None,
        )
    };

    // Logging needs the database (the Activity page's log viewer, spec 12 §3),
    // so it starts once the database is open.
    init_tracing(&handle, &database, Arc::clone(&clock))?;

    let process = if args.demo {
        // A demo runs on its own temporary directories and never asks the
        // machine it is shown on to run anything (spec 09 §Demo dataset).
        Process::demo(home.clone(), data_dir, config_dir)
    } else {
        Process::live(path.clone(), home.clone(), data_dir, config_dir)
    };
    let reopen = process.reopen();
    let services = Services::new(
        handle,
        database,
        clock,
        settings,
        secrets,
        Arc::new(LiveConnections),
        process,
    );

    gpui_kit::application()
        // The full Lucide catalog: the default bundle misses icons the pages
        // use (issue state circles, menu actions), and a missing icon renders
        // as nothing at all (Design Guides §Visual language).
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            app_view::bind_keys(cx);

            // A single-window desktop app: closing every window ends the
            // process instead of leaving a running app with nothing on screen.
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

    // A restore replaced the database file (spec 12 §2: "restores to a new
    // file and reopens"): start again on it.
    if reopen.is_requested() {
        if args.demo {
            tracing::warn!("--demo cannot reopen a restored database: it seeds a fresh one");
        } else {
            let path = path.context("a restored database has a path")?;
            return reopen_process(&path);
        }
    }

    Ok(())
}

/// Replace this process with a fresh one on the restored database.
///
/// The database is reopened by starting the application again on it — the same
/// binary, the same `--db`, the same display — which is what "reopens" means
/// for a process that owns its connection pool.
#[cfg(unix)]
fn reopen_process(path: &Path) -> Result<()> {
    use std::os::unix::process::CommandExt as _;

    let executable = std::env::current_exe().context("the path of this executable")?;
    let error = std::process::Command::new(executable)
        .arg("--db")
        .arg(path)
        .exec();
    Err(anyhow::Error::from(error).context("cannot start again on the restored database"))
}

/// Windows and wasm have no `exec`: a restore there needs a manual restart.
#[cfg(not(unix))]
fn reopen_process(path: &Path) -> Result<()> {
    bail!("restored {}; start Autosched again", path.display())
}

/// The XDG config directory OpenCode keeps its plugins under (spec 05 §3).
fn config_dir(home: &Path) -> Result<PathBuf> {
    match env_value(CONFIG_HOME_ENV)? {
        Some(value) if !value.trim().is_empty() => {
            Ok(autosched_db::paths::expand_path(value.trim(), home))
        }
        _ => Ok(home.join(".config")),
    }
}

/// The XDG data directory the work reports live under.
fn data_dir(home: &Path) -> Result<PathBuf> {
    match env_value(DATA_HOME_ENV)? {
        Some(value) if !value.trim().is_empty() => {
            Ok(autosched_db::paths::expand_path(value.trim(), home))
        }
        _ => Ok(home.join(".local/share")),
    }
}

/// Open the SQLite database at `path`, creating it and migrating when needed.
fn open_database(handle: &Handle, path: &Path) -> Result<sea_orm::DatabaseConnection> {
    handle
        .block_on(autosched_db::connect(path))
        .with_context(|| format!("cannot open the database at {}", path.display()))
}

/// The stored settings, with the defaults only this process can fill: the name
/// of the machine it runs on (`docs/spec/00-overview.md` §Configuration).
async fn load_settings(database: &sea_orm::DatabaseConnection) -> Result<Settings> {
    let mut settings = repo::settings::load_settings(database).await?;
    if settings.work_reports.machine_name.trim().is_empty()
        && let Some(machine) = machine_name()
    {
        settings.work_reports.machine_name = machine;
    }
    Ok(settings)
}

/// The file the process uses: `--db` / `AUTOSCHED_DB` win over the default
/// path.
fn database_path(args: &Args, home: &Path) -> PathBuf {
    match &args.db {
        Some(path) => autosched_db::paths::expand_path(&path.to_string_lossy(), home),
        None => default_database_path(home),
    }
}

/// The secret store of this process.
///
/// `AUTOSCHED_TEST_KEYRING` (spec 10) names a file-backed store, so the e2e
/// harness and a live check never touch the user's keyring. `--demo` comes
/// first and wins over it: a demo runs on a throwaway store, so it can read no
/// real secret — and so no job of it is configured from a key that is not the
/// demo's own (`docs/spec/09-testing.md`: the demo dataset is "no network").
fn secrets(home: &Path, demo: bool) -> Result<Arc<dyn Secrets>> {
    if demo {
        return Ok(Arc::new(MemorySecrets::new()));
    }
    if let Some(path) = env_value(TEST_KEYRING_ENV)? {
        let path = autosched_db::paths::expand_path(&path, home);
        let store = FileSecrets::open(&path)
            .with_context(|| format!("cannot open the test keyring at {}", path.display()))?;
        tracing::warn!(path = %path.display(), "using the test keyring");
        return Ok(Arc::new(store));
    }
    Ok(Arc::new(KeyringSecrets::new()))
}

/// The user's home directory.
fn home_dir() -> Result<PathBuf> {
    match env_value(HOME_ENV)? {
        Some(home) if !home.is_empty() => Ok(PathBuf::from(home)),
        _ => bail!("{HOME_ENV} is not set: Autosched cannot locate its database"),
    }
}

/// The name of the machine this process runs on, when it can be read.
fn machine_name() -> Option<String> {
    let hostname = std::fs::read_to_string("/etc/hostname")
        .ok()
        .and_then(|name| name.lines().next().map(str::trim).map(str::to_owned))
        .filter(|name| !name.is_empty());
    match hostname {
        Some(name) => Some(name),
        None => env_value("HOSTNAME")
            .ok()
            .flatten()
            .filter(|name| !name.trim().is_empty()),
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

/// Log to stderr, filtered by `AUTOSCHED_LOG` (default [`DEFAULT_LOG`]), and
/// the app's own `INFO`+ events into the database
/// (`docs/spec/12-application.md` §3: the Activity page's log viewer).
///
/// The database writes happen on the tokio runtime: the layer only formats the
/// event and hands it on, so logging never blocks the thread that emitted it.
fn init_tracing(
    handle: &Handle,
    database: &DatabaseConnection,
    clock: Arc<dyn Clock>,
) -> Result<()> {
    let filter = match env_value(LOG_ENV)? {
        Some(directives) => EnvFilter::try_new(directives)
            .with_context(|| format!("{LOG_ENV} is not a valid tracing filter"))?,
        None => EnvFilter::new(DEFAULT_LOG),
    };

    let (logs, writer) = SqliteLogs::new(clock);
    handle.spawn(writer.run(database.clone()));

    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(logs)
        .init();
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use autosched_db::settings::Section;
    use autosched_db::testing;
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
    fn the_database_path_follows_the_flag_then_the_default() {
        let home = Path::new("/home/remy");

        let args = Args {
            db: Some(PathBuf::from("/tmp/x.db")),
            demo: false,
        };
        assert_eq!(database_path(&args, home), PathBuf::from("/tmp/x.db"));

        let args = Args {
            db: Some(PathBuf::from("~/x.db")),
            demo: false,
        };
        assert_eq!(database_path(&args, home), PathBuf::from("/home/remy/x.db"));

        let args = Args {
            db: None,
            demo: false,
        };
        assert_eq!(
            database_path(&args, home),
            PathBuf::from("/home/remy/.local/share/autosched/autosched.db")
        );
    }

    #[test]
    fn the_flags_are_the_only_command_line() {
        use clap::CommandFactory as _;
        Args::command().debug_assert();

        let args = Args::parse_from(["autosched", "--demo"]);
        assert!(args.demo);
        assert!(args.db.is_none());

        // There is no subcommand: an operation on the command line is a usage
        // error, not something that silently does nothing
        // (`docs/spec/12-application.md`: the binary takes developer flags
        // only).
        assert!(Args::try_parse_from(["autosched", "sync"]).is_err());
        assert!(Args::try_parse_from(["autosched", "dev", "seed"]).is_err());
    }

    #[tokio::test]
    async fn the_process_uses_the_stored_settings_and_names_this_machine() {
        let database = testing::memory_db().await;
        let mut stored = Settings::default();
        stored.general.timezone = "Europe/Paris".to_owned();
        repo::settings::save_section(&database, Section::General, &stored)
            .await
            .expect("a valid section");

        let settings = load_settings(&database).await.expect("the settings");
        assert_eq!(settings.general.timezone, "Europe/Paris");
        // A database that does not name its machine gets this one's: no
        // library reads the host it runs on.
        assert_eq!(
            settings.work_reports.machine_name,
            machine_name().unwrap_or_default()
        );
    }
}
