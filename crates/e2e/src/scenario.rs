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
        // The session directory outlives one run: a previous run may have left
        // a session behind, and `session_start` stops it by PID before it
        // starts the new one. Its runtime directory is never deleted (`stop`
        // says so), which is what keeps a stale AT-SPI socket from being
        // removed under a live bus.
        let session_dir = dir.join("session");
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
        self.database_at(&self.db)
    }

    /// A database file of this scenario, migrated and ready to be written or
    /// read.
    ///
    /// A scenario that runs the app on a second database (the fresh path of
    /// `docs/spec/10-e2e.md` §E2E-3 step 3, and the restored file the app
    /// reopens on) reads that one here.
    pub fn database_at(&self, path: &std::path::Path) -> Result<DatabaseConnection> {
        self.runtime
            .block_on(autosched_db::connect(path))
            .with_context(|| format!("opening {}", path.display()))
    }

    /// The database file the app is launched on by default.
    pub fn db_path(&self) -> &std::path::Path {
        &self.db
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

    /// Point the estimation at a [`FakeLlm`] and store the OpenRouter key its
    /// job needs (`docs/spec/06-estimation.md`, `docs/spec/12-application.md`
    /// §5): what `Settings › Estimation` writes, apart from the model names,
    /// which stay the defaults.
    pub fn use_fake_llm(&self, fake: &crate::fake::llm::FakeLlm) -> Result<()> {
        let database = self.database()?;
        let mut settings = self
            .runtime
            .block_on(repo::settings::load_settings(&database))
            .context("reading the settings")?;
        settings.estimation.base_url = fake.base_url();
        self.runtime
            .block_on(repo::settings::save_section(
                &database,
                autosched_db::settings::Section::Estimation,
                &settings,
            ))
            .context("writing the estimation settings")?;
        self.keyring
            .set(autosched_db::settings::secret::OPENROUTER, OPENROUTER_KEY)
    }

    /// Configure the backup of the database at `path` — what `Settings ›
    /// Backup` stores — and store its two keys in the test keyring
    /// (`docs/spec/12-application.md` §2: the credentials are secrets, the rest
    /// is settings).
    ///
    /// The app ships into that configuration as soon as it runs on `path`, so
    /// a scenario can configure the backup of a database it will launch the app
    /// on (the fresh one of a disaster recovery).
    pub fn use_backup(
        &self,
        path: &std::path::Path,
        backup: &autosched_db::settings::Backup,
        access_key: &str,
        secret_key: &str,
    ) -> Result<()> {
        let database = self.database_at(path)?;
        let mut settings = self
            .runtime
            .block_on(repo::settings::load_settings(&database))
            .context("reading the settings")?;
        settings.backup = backup.clone();
        self.runtime
            .block_on(repo::settings::save_section(
                &database,
                autosched_db::settings::Section::Backup,
                &settings,
            ))
            .context("writing the backup settings")?;
        self.keyring.set(
            autosched_db::settings::secret::BACKUP_ACCESS_KEY,
            access_key,
        )?;
        self.keyring.set(
            autosched_db::settings::secret::BACKUP_SECRET_KEY,
            secret_key,
        )?;
        Ok(())
    }

    /// Store the plugin's **upload key** in the test keyring (spec 05 §3a): the
    /// credential `Settings › Work reports` saves and the installer writes on
    /// each machine, so the plugin can upload its live events.
    pub fn use_work_report_upload(
        &self,
        access_key_id: &str,
        secret_access_key: &str,
    ) -> Result<()> {
        self.keyring
            .set(secret::WORK_REPORTS_UPLOAD_ACCESS_KEY, access_key_id)?;
        self.keyring
            .set(secret::WORK_REPORTS_UPLOAD_SECRET_KEY, secret_access_key)?;
        Ok(())
    }

    /// Create a Linear account named `name` pointing at `base_url` with
    /// `api_key` in the test keyring, on a database that was not seeded — how
    /// `docs/spec/10-e2e.md` §E2E-1 step 1 starts ("the app on an empty DB",
    /// the account added in Settings). Returns the account id.
    pub fn create_linear_account(&self, name: &str, base_url: &str, api_key: &str) -> Result<i32> {
        let database = self.database()?;
        let account = self
            .runtime
            .block_on(repo::accounts::create_linear(
                &database,
                name,
                base_url,
                autosched_app::demo::now(),
            ))
            .context("creating the Linear account")?;
        self.keyring.set(&secret::linear(account.id), api_key)?;
        Ok(account.id)
    }

    /// The `XDG_DATA_HOME` of the isolated home: where the work reports of
    /// this machine live (`docs/spec/05-work-reports.md` §1) and where the app
    /// reads them from.
    pub fn home_data_dir(&self) -> PathBuf {
        self.home.data_home()
    }

    /// The scenario's artifact directory (`target/e2e/<scenario>/`): the
    /// screenshots, the app log, and every fixture's own files.
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// The instant the application process is started at (`AUTOSCHED_NOW`,
    /// RFC 3339).
    ///
    /// A scenario of the work-report path needs it: the conversations happen
    /// at the real *now*, and the export of `docs/spec/11-everhour-export.md`
    /// §3 never exports the current day, so the app is started on a later day
    /// for that part of the scenario.
    pub fn set_now(&mut self, now: &str) {
        self.now = now.to_owned();
    }

    /// Create an Everhour account named `name` pointing at `base_url`, store
    /// `api_key` for it in the test keyring, and return its id
    /// (`docs/spec/13-multi-account.md`).
    pub fn use_everhour(&self, name: &str, base_url: &str, api_key: &str) -> Result<i32> {
        let database = self.database()?;
        let account = self
            .runtime
            .block_on(repo::accounts::create_everhour(
                &database,
                name,
                base_url,
                autosched_app::demo::now(),
            ))
            .context("creating the Everhour account")?;
        self.keyring.set(&secret::everhour(account.id), api_key)?;
        Ok(account.id)
    }

    /// Point a [`FakeEverhour`](crate::fake::everhour::FakeEverhour) as the
    /// scenario's Everhour account.
    pub fn use_fake_everhour(&self, fake: &crate::fake::everhour::FakeEverhour) -> Result<i32> {
        self.use_everhour("Fake Everhour", &fake.base_url(), &fake.api_key())
    }

    /// Configure the work reports of `machine` and, when given, the remote
    /// machine they are also read from (`docs/spec/05-work-reports.md` §5).
    ///
    /// The remote machine's `ssh`, `path` and `ssh_args` are written exactly
    /// as the Settings window would write them, so the ingestion job reads
    /// them the way it reads a user's.
    pub fn use_work_reports(
        &self,
        machine: &str,
        remote: Option<autosched_db::settings::RemoteMachine>,
    ) -> Result<()> {
        let database = self.database()?;
        let mut settings = self
            .runtime
            .block_on(repo::settings::load_settings(&database))
            .context("reading the settings")?;
        settings.work_reports.machine_name = machine.to_owned();
        settings.work_reports.remote = remote.into_iter().collect();
        self.runtime
            .block_on(repo::settings::save_section(
                &database,
                autosched_db::settings::Section::WorkReports,
                &settings,
            ))
            .context("writing the work-report settings")
    }

    /// Wait until the database at `path` holds a successful run of `job`
    /// recorded **after** run `after` (`None`: the newest one, whatever it is)
    /// and return it (`docs/spec/12-application.md` §3, §4).
    ///
    /// A scenario waits on what the app *recorded* rather than on its window:
    /// the pages reload when a run announces what it changed, and a run that
    /// has not been recorded yet is a change nobody has seen. The baseline
    /// exists because a seeded database carries runs of its own
    /// (`docs/spec/09-testing.md`): a scenario that clicked something names the
    /// run *that click* produced, and a run that was already there never
    /// answers for it.
    pub fn wait_for_run(
        &self,
        path: &std::path::Path,
        job: &str,
        after: Option<i32>,
        timeout: std::time::Duration,
    ) -> Result<autosched_db::row::JobRunRow> {
        let database = self.database_at(path)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let latest = self
                .block_on(repo::jobs::latest(&database, job))
                .with_context(|| format!("reading the runs of {job}"))?;
            match latest {
                Some(run)
                    if run.status == repo::jobs::OK && after.is_none_or(|after| run.id > after) =>
                {
                    return Ok(run);
                }
                // Only the last run decides: a failed one is the failure the
                // scenario has to see, not something to wait away.
                Some(run) if !run.is_running() && after.is_none_or(|after| run.id > after) => {
                    bail!("the {job} run failed: {run:?}")
                }
                _ => {}
            }
            if std::time::Instant::now() >= deadline {
                bail!("the {job} job did not succeed within {timeout:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }

    /// The id of the newest run of `job` in the database at `path`, or `0` when
    /// it never ran: the baseline a scenario compares a run it causes against
    /// (`docs/spec/12-application.md` §3).
    ///
    /// A seeded database holds runs of its own (`docs/spec/09-testing.md`), so
    /// "after" has to name one.
    pub fn latest_run(&self, path: &std::path::Path, job: &str) -> Result<i32> {
        let database = self.database_at(path)?;
        Ok(self
            .block_on(repo::jobs::latest(&database, job))
            .with_context(|| format!("reading the runs of {job}"))?
            .map(|run| run.id)
            .unwrap_or(0))
    }

    /// Wait until `check` answers about the database at `path`, and return what
    /// it answered.
    ///
    /// What a page shows is what a command *wrote*, and the write lands after
    /// the click: a scenario waits on the effect (a placement, a discard, a
    /// bucket's weight) rather than sleeping and hoping. `check` is polled
    /// until it answers `Some`; a write that never lands is a failure naming
    /// `what` was waited for, never a timeout that hides which one it was.
    pub fn wait_for<T>(
        &self,
        path: &std::path::Path,
        what: &str,
        timeout: std::time::Duration,
        mut check: impl FnMut(&DatabaseConnection) -> Result<Option<T>>,
    ) -> Result<T> {
        let database = self.database_at(path)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(value) = check(&database)? {
                return Ok(value);
            }
            if std::time::Instant::now() >= deadline {
                bail!("{what} did not happen within {timeout:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    /// Launch the real `autosched` binary with `--db <scenario database>` plus
    /// `args`, and wait for its window.
    pub fn launch(&self, args: &[&str]) -> Result<App> {
        self.launch_at(&self.db, args)
    }

    /// Launch the real `autosched` binary on the database at `db`, plus `args`,
    /// and wait for its window.
    ///
    /// `docs/spec/10-e2e.md` §E2E-3 starts the app on a **new** database path
    /// after the crash — the fresh database of a disaster recovery — and the
    /// restore replaces that file (the start that follows swaps the restored one
    /// in, spec 07 §Restore); the scenario reads the path again afterwards, as
    /// the restored database the app reopened on.
    pub fn launch_at(&self, db: &std::path::Path, args: &[&str]) -> Result<App> {
        let binary = prereq::built_binary()?;
        let mut all = vec!["--db".to_owned(), db.display().to_string()];
        all.extend(args.iter().map(|arg| (*arg).to_owned()));
        App::launch(
            Rc::clone(&self.session),
            &self.log_path(db),
            &binary,
            &all,
            &self.env(&self.now)?,
            autosched_app::window::TITLE,
        )
    }

    /// The log file of an app launched on `db`: the scenario keeps the log of
    /// the app it starts by default under the name the other scenarios use, and
    /// names the others after their database, so two processes of one scenario
    /// never mix their lines.
    fn log_path(&self, db: &std::path::Path) -> PathBuf {
        if db == self.db.as_path() {
            return self.dir.join(LOG);
        }
        self.dir.join(format!(
            "app-{}.log",
            db.file_stem().unwrap_or_default().to_string_lossy()
        ))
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

    /// The environment of the app process: the private session, the isolated
    /// home, the test keyring, the frozen clock. Nothing of the user's session
    /// is passed through.
    fn env(&self, now: &str) -> Result<Vec<(String, String)>> {
        let mut env = self.session.env();
        env.extend(
            self.home
                .env()
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value)),
        );
        // The app spawns `opencode`, `git` and `ssh` (`docs/spec/05`, `06`), so
        // it needs the PATH of this process; without one the scenario would
        // test an app that cannot do its work.
        let path = std::env::var("PATH").context("the harness has no PATH to give the app")?;
        env.push(("PATH".to_owned(), path));
        env.push(("XDG_SESSION_TYPE".to_owned(), "x11".to_owned()));
        env.push((
            "AUTOSCHED_TEST_KEYRING".to_owned(),
            self.keyring.path().display().to_string(),
        ));
        env.push(("AUTOSCHED_NOW".to_owned(), now.to_owned()));
        Ok(env)
    }
}

/// The application name of the AT-SPI tree (the window's `app_id`).
const APP_NAME: &str = "autosched";

/// The log file of the application a scenario launches by default
/// (`target/e2e/<scenario>/app.log`).
const LOG: &str = "app.log";

/// The API key a fake Linear endpoint accepts: none — the endpoint is local,
/// and the app only has to have *a* key stored for the sync job to count as
/// configured (`docs/spec/12-application.md` §5).
const LINEAR_KEY: &str = "linear-test-key";

/// The key the estimation job needs to count as configured. The endpoint is
/// local, so the value only has to exist (`docs/spec/12-application.md` §5).
const OPENROUTER_KEY: &str = "openrouter-test-key";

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
