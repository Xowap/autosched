//! An isolated `HOME` for a scenario (`docs/spec/10-e2e.md`).
//!
//! The real app writes under the home directory it is given — its default
//! database path, the work reports under `XDG_DATA_HOME`, anything a plugin
//! writes (`docs/spec/05-work-reports.md`). A scenario therefore runs on a
//! temporary home of its own, never on the user's: `~` in the settings expands
//! inside it, and the OpenCode plugin of spec 05 is enabled in its config.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

/// A temporary home directory with its XDG directories.
pub struct TempHome {
    dir: tempfile::TempDir,
}

impl TempHome {
    /// A fresh home under `parent` (the scenario's own artifact directory, so
    /// what a run wrote survives the test for inspection).
    pub fn create(parent: &Path) -> Result<Self> {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        let dir = tempfile::Builder::new()
            .prefix("home-")
            .tempdir_in(parent)
            .with_context(|| format!("creating a temporary home under {}", parent.display()))?;
        let home = dir.path();
        std::fs::create_dir_all(home.join(".config"))
            .with_context(|| format!("creating {}", home.join(".config").display()))?;
        std::fs::create_dir_all(home.join(".local/share"))
            .with_context(|| format!("creating {}", home.join(".local/share").display()))?;
        Ok(Self { dir })
    }

    /// The home directory itself.
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// `XDG_CONFIG_HOME`.
    pub fn config_home(&self) -> PathBuf {
        self.path().join(".config")
    }

    /// `XDG_DATA_HOME`: where the work reports live
    /// (`docs/spec/05-work-reports.md` §1).
    pub fn data_home(&self) -> PathBuf {
        self.path().join(".local/share")
    }

    /// The environment of this home, for the app process.
    pub fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("HOME", self.path().display().to_string()),
            ("XDG_CONFIG_HOME", self.config_home().display().to_string()),
            ("XDG_DATA_HOME", self.data_home().display().to_string()),
        ]
    }
}
