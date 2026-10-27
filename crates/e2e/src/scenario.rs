//! One end-to-end scenario: its artifacts, its isolated home, its database and
//! its private display session (`docs/spec/10-e2e.md`).
//!
//! ```text
//! let linear = FakeLinear::start()?;
//! let scenario = Scenario::new("smoke")?;
//! scenario.seed_demo()?;
//! scenario.use_fake_linear(&linear)?;
//! let mut app = scenario.launch(&[])?;
//! let ui = scenario.ui();
//! ```
//!
//! Everything a scenario needs is created here and thrown away with it: the
//! artifact directory under `target/e2e/<scenario>/` (kept on purpose, it holds
//! the screenshots and the app log), a temporary `HOME`, the SQLite file, the
//! test keyring file and the private session. Nothing is shared between two
//! scenarios, and nothing reaches the user's session, home, keyring or
//! database.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use autosched_db::repo;
use autosched_db::settings::secret;
use sea_orm::DatabaseConnection;

use crate::app::App;
use crate::fake::linear::FakeLinear;
use crate::home::TempHome;
use crate::prereq;
use crate::secrets::TestKeyring;
use crate::session::Session;
use crate::ui::UiDriver;

/// A scenario's own world.
pub struct Scenario {
    dir: PathBuf,
    session: Rc<Session>,
    home: TempHome,
    db: PathBuf,
    keyring: TestKeyring,
    runtime: tokio::runtime::Runtime,
    /// `AUTOSCHED_NOW` of the app process: the demo instant by default, so
    /// deadlines and work history are the ones the fixture describes.
    now: String,
}

impl Scenario {
    /// Create (or re-create) the scenario called `name`.
    pub fn new(name: &str) -> Result<Self> {
        let dir = prereq::artifacts_root().join(name);
        // A previous run may have left a session behind: stop it by PID before
        // anything else. Its runtime directory is never deleted (`stop` says
        // so), which is what keeps a stale AT-SPI socket from being removed
        // under a live bus.
        let session_dir = dir.join("session");
        if session_dir.is_dir() {
            let _ = std::process::Command::new("bash")
                .arg(prereq::session_script())
                .arg("stop")
                .arg(&session_dir)
                .output();
        }
        clear_dir(&dir)?;

        let session = Rc::new(Session::start(&session_dir)?);
        let home = TempHome::create(&dir)?;
        let db = dir.join("autosched.db");
        let keyring = TestKeyring::open(dir.join("keyring.json"))?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .context("starting the scenario runtime")?;

        Ok(Self {
            dir,
            session,
            home,
            db,
            keyring,
            runtime,
            now: autosched_app::demo::NOW.to_owned(),
        })
    }

    /// Run `future` on the scenario's runtime (the fixtures and the SQL
    /// assertions are synchronous).
    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// The scenario's database, migrated and ready to be written or read.
    ///
    /// A scenario uses it *outside* the app's lifetime: to set state up before
    /// the app starts, and to assert what the app wrote after it exited.
    pub fn database(&self) -> Result<DatabaseConnection> {
        self.runtime
            .block_on(autosched_db::connect(&self.db))
            .with_context(|| format!("opening {}", self.db.display()))
    }

    /// Seed the demo dataset — the same workspace `--demo` opens — so the
    /// pages have real content to show.
    pub fn seed_demo(&self) -> Result<()> {
        let database = self.database()?;
        let summary = self
            .runtime
            .block_on(autosched_app::demo::seed(
                &database,
                autosched_app::demo::DEFAULT_SEED,
            ))
            .context("seeding the demo dataset")?;
        if summary.issues == 0 {
            bail!("the demo seed wrote no issue");
        }
        Ok(())
    }

    /// Point the seeded Linear account at `base_url` and store `api_key` for
    /// it in the test keyring, so its sync job is configured and runs against
    /// that endpoint. Returns the account id.
    pub fn use_linear(&self, base_url: &str, api_key: &str) -> Result<i32> {
        let database = self.database()?;
        let account = self
            .runtime
            .block_on(repo::accounts::linear(&database))
            .context("reading the Linear accounts")?
            .into_iter()
            .next()
            .context("the scenario has no Linear account: seed the demo dataset first")?;
        self.runtime
            .block_on(repo::accounts::update_linear(
                &database,
                account.id,
                &account.name,
                base_url,
                true,
            ))
            .context("pointing the Linear account at the scenario's endpoint")?;
        self.keyring.set(&secret::linear(account.id), api_key)?;
        Ok(account.id)
    }

    /// Point the seeded Linear account at a [`FakeLinear`] and store the key
    /// it accepts.
    pub fn use_fake_linear(&self, fake: &FakeLinear) -> Result<i32> {
        self.use_linear(&fake.base_url(), LINEAR_KEY)
    }

    /// Launch the real `autosched` binary with `--db <scenario database>` plus
    /// `args`, and wait for its window.
    pub fn launch(&self, args: &[&str]) -> Result<App> {
        let binary = prereq::built_binary()?;
        let mut all = vec!["--db".to_owned(), self.db.display().to_string()];
        all.extend(args.iter().map(|arg| (*arg).to_owned()));
        App::launch(
            Rc::clone(&self.session),
            &self.dir,
            &binary,
            &all,
            &self.env(),
            autosched_app::window::TITLE,
        )
    }

    /// The accessibility driver of the application this scenario launched: it
    /// reaches the window through the private AT-SPI bus of the session.
    pub fn ui(&self) -> UiDriver {
        UiDriver::new(Rc::clone(&self.session), APP_NAME)
    }

    /// Save a screenshot of the app's window as
    /// `target/e2e/<scenario>/NN-<step>.png` and return its path.
    pub fn screenshot(&self, app: &App, step: u32, what: &str, window: u32) -> Result<PathBuf> {
        let path = self.dir.join(format!("{step:02}-{what}.png"));
        app.screenshot(window, &path)?;
        Ok(path)
    }

    /// Wait for a window of the app whose title is `title` (e.g. the Settings
    /// window).
    pub fn window(&self, app: &App, title: &str, timeout: Duration) -> Result<u32> {
        app.window_titled(title, timeout)
    }

    /// The environment of the app process: the private session, the isolated
    /// home, the test keyring, the frozen clock. Nothing of the user's session
    /// is passed through.
    fn env(&self) -> Vec<(String, String)> {
        let mut env = self.session.env();
        env.extend(
            self.home
                .env()
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value)),
        );
        env.push(("PATH".to_owned(), std::env::var("PATH").unwrap_or_default()));
        env.push(("XDG_SESSION_TYPE".to_owned(), "x11".to_owned()));
        env.push((
            "AUTOSCHED_TEST_KEYRING".to_owned(),
            self.keyring.path().display().to_string(),
        ));
        env.push(("AUTOSCHED_NOW".to_owned(), self.now.clone()));
        env
    }
}

/// The application name of the AT-SPI tree (the window's `app_id`).
const APP_NAME: &str = "autosched";

/// The API key a fake Linear endpoint accepts: none — the endpoint is local,
/// and the app only has to have *a* key stored for the sync job to count as
/// configured (`docs/spec/12-application.md` §5).
const LINEAR_KEY: &str = "linear-test-key";

/// Empty a scenario's artifact directory, keeping a session directory that may
/// still be in use (its `runtime` holds live sockets until its PIDs are gone).
fn clear_dir(dir: &std::path::Path) -> Result<()> {
    if !dir.exists() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        return Ok(());
    }
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        let path = entry.path();
        if path == dir.join("session") {
            continue;
        }
        if path.is_dir() {
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("removing {}", path.display()))?;
        } else {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(())
}
