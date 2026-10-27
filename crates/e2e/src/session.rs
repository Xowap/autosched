//! The private display session a scenario runs the real window on
//! (`docs/spec/10-e2e.md`).
//!
//! `scripts/lib/private-session.sh` (the same mechanism
//! `scripts/isolated-app.sh` uses) starts an Xvfb display, a `dbus-daemon` of
//! its own, a private AT-SPI bus and a private `XDG_RUNTIME_DIR`, and hands
//! back their values. The user's display, session bus, accessibility bus and
//! `/run/user/<uid>` are never touched; `stop` kills only the PIDs that
//! session started.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail};

use crate::prereq;

/// One private display session.
pub struct Session {
    dir: PathBuf,
    values: BTreeMap<String, String>,
    stopped: bool,
}

impl Session {
    /// Start a session whose state (PID files, logs, runtime directory) lives
    /// in `dir`.
    pub fn start(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let script = prereq::session_script();
        run_script(&script, &["start", &dir.display().to_string()])
            .with_context(|| format!("starting a private session in {}", dir.display()))?;
        let values = run_script(&script, &["values", &dir.display().to_string()])
            .and_then(|out| parse_values(&out))
            .with_context(|| format!("reading the private session of {}", dir.display()))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            values,
            stopped: false,
        })
    }

    /// The display the window runs on (`:90`-ish).
    pub fn display(&self) -> &str {
        &self.values["DISPLAY"]
    }

    /// The private session bus.
    pub fn session_bus(&self) -> &str {
        &self.values["DBUS_SESSION_BUS_ADDRESS"]
    }

    /// The AT-SPI bus GPUI registers its widgets on.
    pub fn at_spi_bus(&self) -> &str {
        &self.values["AT_SPI_BUS_ADDRESS"]
    }

    /// The private runtime directory (never `/run/user/<uid>`).
    pub fn runtime_dir(&self) -> &Path {
        Path::new(&self.values["XDG_RUNTIME_DIR"])
    }

    /// The environment every process of the session gets, as `(name, value)`
    /// pairs.
    pub fn env(&self) -> Vec<(String, String)> {
        self.values
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    /// Stop the session (idempotent).
    pub fn stop(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        run_script(
            &prereq::session_script(),
            &["stop", &self.dir.display().to_string()],
        )
        .map(|_| ())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // A session that outlives a failed test would keep an Xvfb, a D-Bus
        // daemon and an AT-SPI bus running; that is exactly what `stop` is for.
        let _ = self.stop();
    }
}

/// Run the session script and return its stdout.
fn run_script(script: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("bash")
        .arg(script)
        .args(args)
        .output()
        .with_context(|| format!("running {}", script.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() {
        bail!(
            "{} {} failed ({}): {}",
            script.display(),
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(stdout)
}

/// Parse the `KEY=value` lines of the session script.
fn parse_values(out: &str) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for line in out.lines().filter(|line| !line.trim().is_empty()) {
        let (name, value) = line
            .split_once('=')
            .with_context(|| format!("the session script printed {line:?}"))?;
        values.insert(name.to_owned(), value.to_owned());
    }
    for required in [
        "DISPLAY",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "AT_SPI_BUS_ADDRESS",
    ] {
        if !values.contains_key(required) {
            bail!("the session script did not print {required}");
        }
    }
    if values["XDG_RUNTIME_DIR"].starts_with("/run/user/") {
        bail!(
            "the session script returned the user's own runtime directory ({}); \
             an e2e run must never touch it",
            values["XDG_RUNTIME_DIR"]
        );
    }
    Ok(values)
}
