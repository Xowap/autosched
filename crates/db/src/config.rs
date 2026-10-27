//! Configuration (docs/spec/00-overview.md §Configuration).
//!
//! Every key is optional; a missing file means "all defaults". Secrets are
//! never stored in the file: the config only *names* the environment
//! variables that hold them.
//!
//! This module never reads the environment: the composition root
//! (`autosched-app`) reads `AUTOSCHED_CONFIG` (default
//! `~/.config/autosched/config.toml`), `AUTOSCHED_DB` and the secret
//! variables, and passes the resulting path/values in.

use std::path::{Path, PathBuf};

use autosched_core::issue::GraphConfig;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The whole configuration file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Who "me" is.
    pub user: UserConfig,
    /// File locations.
    pub paths: PathsConfig,
    /// Linear sync.
    pub linear: LinearConfig,
    /// OpenRouter (chat + embeddings).
    pub openrouter: OpenRouterConfig,
    /// Working hours, used for urgency computation.
    pub work_hours: WorkHoursConfig,
    /// Work-report ingestion.
    pub worklog: WorklogConfig,
    /// WAL shipping to DigitalOcean Spaces.
    pub replication: ReplicationConfig,
}

/// `[user]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserConfig {
    /// Linear user id; auto-detected via the `viewer` query when empty.
    pub linear_user_id: String,
    /// IANA time zone name (e.g. `Europe/Madrid`).
    pub timezone: String,
}

/// `[paths]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PathsConfig {
    /// SQLite database file; `AUTOSCHED_DB` overrides it at the composition
    /// root.
    pub database: String,
}

/// `[linear]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinearConfig {
    /// GraphQL endpoint (`https://api.linear.app/graphql` in production).
    pub base_url: String,
    /// Name of the environment variable holding the Linear API key.
    pub api_key_env: String,
    /// Label marking a strict deadline.
    pub hard_deadline_label: String,
    /// State names treated as "in review".
    pub review_state_names: Vec<String>,
}

/// `[openrouter]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenRouterConfig {
    /// Base URL of the OpenRouter API (`https://openrouter.ai/api/v1` in
    /// production); the estimation pipeline appends `/chat/completions` and
    /// `/embeddings` to it, so tests can point it at a local mock server.
    pub base_url: String,
    /// Name of the environment variable holding the OpenRouter API key.
    pub api_key_env: String,
    /// Chat model used for aspect extraction.
    pub chat_model: String,
    /// Embedding model.
    pub embedding_model: String,
    /// Hard cap on the paid calls (chat + embeddings) of one estimation run
    /// (spec 06 §0). A run that would need more stops with an error instead of
    /// spending the calls.
    pub max_calls_per_run: usize,
}

/// `[work_hours]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkHoursConfig {
    /// Lowercase three-letter day names: `mon`, `tue`, ...
    pub days: Vec<String>,
    /// Local start time, `HH:MM`.
    pub start: String,
    /// Local end time, `HH:MM`.
    pub end: String,
    /// Fraction of the working window lost to meetings, `0.0..=1.0`.
    pub meeting_fraction: f64,
}

/// `[worklog]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorklogConfig {
    /// Gap between two events that ends a run.
    pub idle_gap_minutes: i64,
    /// Padding added after the last event of a run.
    pub trailing_pad_minutes: i64,
    /// Directories whose sessions are not work on a ticket, `~` expanded at
    /// the composition root (spec 05 §6 rule 0): a session running in one of
    /// these trees or under it is ignored at interval derivation.
    /// `~/offworld-nexus/autosched` unless configured otherwise.
    pub exclude_directories: Vec<String>,
    /// Machines whose work reports are pulled over ssh.
    pub remote: Vec<RemoteWorklogConfig>,
}

/// One `[[worklog.remote]]` entry.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteWorklogConfig {
    /// Machine name (matches the `<machine>` directory).
    pub name: String,
    /// ssh destination, passed to the `ssh` binary.
    pub ssh: String,
    /// Directory holding the work reports on that machine.
    pub path: String,
    /// Extra arguments for the `ssh` binary, e.g. `["-p", "2222"]`.
    pub ssh_args: Vec<String>,
}

/// `[replication]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplicationConfig {
    /// WAL shipping on/off.
    pub enabled: bool,
    /// S3 endpoint.
    pub endpoint: String,
    /// S3 region.
    pub region: String,
    /// Bucket name.
    pub bucket: String,
    /// Object key prefix.
    pub prefix: String,
    /// Name of the environment variable holding the access key id.
    pub access_key_env: String,
    /// Name of the environment variable holding the secret.
    pub secret_key_env: String,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            linear_user_id: String::new(),
            timezone: "Europe/Madrid".to_owned(),
        }
    }
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            database: "~/.local/share/autosched/autosched.db".to_owned(),
        }
    }
}

impl Default for LinearConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.linear.app/graphql".to_owned(),
            api_key_env: "LINEAR_API_KEY".to_owned(),
            hard_deadline_label: "Hard Deadline".to_owned(),
            review_state_names: ["In Review", "Review", "To be tested", "QA"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }
}

impl Default for OpenRouterConfig {
    fn default() -> Self {
        Self {
            base_url: "https://openrouter.ai/api/v1".to_owned(),
            api_key_env: "OPENROUTER_API_KEY".to_owned(),
            chat_model: "deepseek/deepseek-v4.1-flash".to_owned(),
            embedding_model: "qwen/qwen3-embedding-8b".to_owned(),
            max_calls_per_run: 500,
        }
    }
}

impl Default for WorkHoursConfig {
    fn default() -> Self {
        Self {
            days: ["mon", "tue", "wed", "thu", "fri"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            start: "09:00".to_owned(),
            end: "18:00".to_owned(),
            meeting_fraction: 0.5,
        }
    }
}

impl Default for WorklogConfig {
    fn default() -> Self {
        Self {
            idle_gap_minutes: 20,
            trailing_pad_minutes: 5,
            // The Autosched repository itself (docs/spec/00-overview.md
            // §Configuration): agents working on Autosched mention tickets
            // without working on them (spec 05 §6 rule 0).
            exclude_directories: vec!["~/offworld-nexus/autosched".to_owned()],
            remote: Vec::new(),
        }
    }
}

impl Default for ReplicationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: "https://ams3.digitaloceanspaces.com".to_owned(),
            region: "ams3".to_owned(),
            bucket: String::new(),
            prefix: "autosched".to_owned(),
            access_key_env: "DO_SPACES_KEY".to_owned(),
            secret_key_env: "DO_SPACES_SECRET".to_owned(),
        }
    }
}

impl Config {
    /// Parse a configuration from a TOML string.
    pub fn from_toml_str(toml: &str) -> Result<Self> {
        Ok(toml::from_str(toml)?)
    }

    /// Load the configuration from `path`, falling back to the defaults when
    /// the file does not exist.
    pub fn load_from(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(contents) => Self::from_toml_str(&contents),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(Error::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// The SQLite database file of `[paths] database`, with `~` expanded
    /// against `home` (`AUTOSCHED_DB` is applied by the composition root).
    pub fn database_path(&self, home: &Path) -> PathBuf {
        expand_path(&self.paths.database, home)
    }

    /// The issue-graph configuration of `autosched-core` (spec 03) built from
    /// this file. `me` is empty until the `viewer` query has filled
    /// `[user] linear_user_id`.
    pub fn graph_config(&self) -> GraphConfig {
        GraphConfig {
            me: self.user.linear_user_id.clone(),
            review_state_names: self.linear.review_state_names.clone(),
            hard_deadline_label: self.linear.hard_deadline_label.clone(),
        }
    }
}

/// Expand a leading `~` against `home`.
pub fn expand_path(path: &str, home: &Path) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if path == "~" {
        home.to_path_buf()
    } else {
        PathBuf::from(path)
    }
}
