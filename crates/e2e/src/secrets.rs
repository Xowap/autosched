//! The test keyring (`docs/spec/10-e2e.md`).
//!
//! Secrets never reach SQLite, so a scenario stores the API keys of its fake
//! accounts where the app reads them: through the `Secrets` implementation of
//! `AUTOSCHED_TEST_KEYRING`, a file store in the scenario's own directory. The
//! user's keyring is never read or written.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use autosched_db::secrets::{FileSecrets, Secrets as _};

/// The file store the app is started with.
pub struct TestKeyring {
    path: PathBuf,
    secrets: FileSecrets,
}

impl TestKeyring {
    /// Open (or start) the keyring file of a scenario.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let secrets = FileSecrets::open(&path)
            .with_context(|| format!("opening the test keyring at {}", path.display()))?;
        Ok(Self { path, secrets })
    }

    /// The file the app is pointed at with `AUTOSCHED_TEST_KEYRING`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Store `value` under `name` (e.g. `linear/1`), the way the Settings
    /// window would when the user types an API key.
    pub fn set(&self, name: &str, value: &str) -> Result<()> {
        futures::executor::block_on(self.secrets.set(name, value))
            .with_context(|| format!("storing the secret {name}"))?;
        Ok(())
    }

    /// Whether `name` holds a secret.
    pub fn has(&self, name: &str) -> Result<bool> {
        let found = futures::executor::block_on(self.secrets.has(name))
            .with_context(|| format!("reading the secret {name}"))?;
        Ok(found)
    }
}
