//! Configuration (docs/spec/00-overview.md §Configuration).
//!
//! Loaded from `AUTOSCHED_CONFIG` or `~/.config/autosched/config.toml`; a
//! missing file means "all defaults". Every key is optional. Secrets are
//! never stored in the file: the config only names the environment variables
//! that hold them, and they are resolved at use time.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Environment variable overriding the config file path.
pub const CONFIG_ENV: &str = "AUTOSCHED_CONFIG";

/// Environment variable overriding `[paths] database`.
pub const DB_ENV: &str = "AUTOSCHED_DB";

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
    /// SQLite database file; `AUTOSCHED_DB` overrides it.
    pub database: String,
}

/// `[linear]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinearConfig {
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
    /// Name of the environment variable holding the OpenRouter API key.
    pub api_key_env: String,
    /// Chat model used for aspect extraction.
    pub chat_model: String,
    /// Embedding model.
    pub embedding_model: String,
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
            api_key_env: "OPENROUTER_API_KEY".to_owned(),
            chat_model: "deepseek/deepseek-v4.1-flash".to_owned(),
            embedding_model: "qwen/qwen3-embedding-8b".to_owned(),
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

    /// Load the configuration from [`CONFIG_ENV`] or the default path.
    ///
    /// A missing file is not an error: the defaults are used instead.
    pub fn load() -> Result<Self> {
        Self::load_from(&config_path())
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

    /// The SQLite database file: [`DB_ENV`] overrides `[paths] database`,
    /// `~` is expanded.
    pub fn database_path(&self) -> PathBuf {
        match std::env::var(DB_ENV) {
            Ok(path) if !path.is_empty() => expand_path(&path),
            _ => expand_path(&self.paths.database),
        }
    }

    /// Linear API key, read from the environment variable named in
    /// `[linear] api_key_env`. `None` when unset or empty.
    pub fn linear_api_key(&self) -> Option<String> {
        env_secret(&self.linear.api_key_env)
    }

    /// OpenRouter API key, read from the environment variable named in
    /// `[openrouter] api_key_env`.
    pub fn openrouter_api_key(&self) -> Option<String> {
        env_secret(&self.openrouter.api_key_env)
    }

    /// DO Spaces access key id, from `[replication] access_key_env`.
    pub fn replication_access_key(&self) -> Option<String> {
        env_secret(&self.replication.access_key_env)
    }

    /// DO Spaces secret, from `[replication] secret_key_env`.
    pub fn replication_secret_key(&self) -> Option<String> {
        env_secret(&self.replication.secret_key_env)
    }
}

/// Default configuration file: `~/.config/autosched/config.toml`.
pub fn config_path() -> PathBuf {
    match std::env::var(CONFIG_ENV) {
        Ok(path) if !path.is_empty() => expand_path(&path),
        _ => home_dir().join(".config/autosched/config.toml"),
    }
}

/// Expand a leading `~` to the user's home directory.
pub fn expand_path(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        home_dir().join(rest)
    } else if path == "~" {
        home_dir()
    } else {
        PathBuf::from(path)
    }
}

/// The user's home directory, from `$HOME` (falling back to `/`).
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn env_secret(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}
