//! The application settings (`docs/spec/12-application.md` §2,
//! `docs/spec/00-overview.md` §Configuration).
//!
//! All configuration lives in SQLite: one JSON value per section under the
//! `setting` key `config.<section>` ([`Section`]). There is no configuration
//! file and no environment variable for any of it; secrets never appear here,
//! they live in the OS keyring under the names of [`secret`].
//!
//! The model is plain data ([`Settings`] and its sections) with the defaults of
//! the spec, the bridges to the pure core types it configures
//! ([`Settings::work_schedule`], [`Settings::graph_config`],
//! [`Settings::interval_tuning`]) and field-level validation
//! ([`Settings::validate`]) whose errors name the field the UI must point at.

use std::path::Path;

use autosched_core::day::DayBoundary;
use autosched_core::issue::GraphConfig;
use autosched_core::schedule::StrategyPreset;
use autosched_core::workhours::WorkSchedule;
use autosched_core::worklog::IntervalTuning;
use chrono::{Duration, NaiveTime, Weekday};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Prefix of the `setting` key of every section.
pub const SECTION_PREFIX: &str = "config.";

/// The settings sections stored as `config.<section>` (`docs/spec/12` §2).
///
/// The account lists are *not* sections: Linear and Everhour accounts are rows
/// (`docs/spec/13-multi-account.md`), and About only reports what is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    /// Time zone.
    General,
    /// Deadlines, review states, default strategy.
    Scheduling,
    /// OpenRouter endpoint, models and call budget.
    Estimation,
    /// Working week.
    WorkHours,
    /// This machine, remote machines, report tuning.
    WorkReports,
    /// WAL shipping to S3.
    Backup,
    /// The Everhour day boundary.
    Everhour,
}

impl Section {
    /// Every stored section, in the order `docs/spec/12` §2 lists them.
    pub const ALL: [Section; 7] = [
        Section::General,
        Section::Scheduling,
        Section::Estimation,
        Section::WorkHours,
        Section::WorkReports,
        Section::Backup,
        Section::Everhour,
    ];

    /// The `setting` key the section is stored under.
    pub fn key(self) -> &'static str {
        match self {
            Section::General => "config.general",
            Section::Scheduling => "config.scheduling",
            Section::Estimation => "config.estimation",
            Section::WorkHours => "config.work_hours",
            Section::WorkReports => "config.work_reports",
            Section::Backup => "config.backup",
            Section::Everhour => "config.everhour",
        }
    }

    /// The section a `setting` key names, or `None` for any other key.
    pub fn from_key(key: &str) -> Option<Section> {
        Self::ALL.into_iter().find(|section| section.key() == key)
    }

    /// Prefix of the field paths [`Settings::validate`] reports.
    pub fn field_prefix(self) -> &'static str {
        match self {
            Section::General => "general",
            Section::Scheduling => "scheduling",
            Section::Estimation => "estimation",
            Section::WorkHours => "work_hours",
            Section::WorkReports => "work_reports",
            Section::Backup => "backup",
            Section::Everhour => "everhour",
        }
    }

    /// The name the section is shown under.
    pub fn label(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Scheduling => "Scheduling",
            Section::Estimation => "Estimation",
            Section::WorkHours => "Work hours",
            Section::WorkReports => "Work reports",
            Section::Backup => "Backup",
            Section::Everhour => "Everhour",
        }
    }
}

/// The names the secrets of the application live under in the keyring
/// (`docs/spec/12` §2: service `autosched`, `linear/<account id>`,
/// `everhour/<account id>`).
pub mod secret {
    /// OpenRouter API key (estimation).
    pub const OPENROUTER: &str = "openrouter/api_key";
    /// S3 access key id (backup).
    pub const BACKUP_ACCESS_KEY: &str = "backup/access_key";
    /// S3 secret access key (backup).
    pub const BACKUP_SECRET_KEY: &str = "backup/secret_key";
    /// S3 access key id of the work-report **upload key** (spec 05 §3a): the
    /// credential the plugin on each machine uploads live events with. It is a
    /// key of its own, not the backup key, so it can be revoked on its own.
    pub const WORK_REPORTS_UPLOAD_ACCESS_KEY: &str = "work_reports/upload_access_key";
    /// S3 secret access key of the work-report upload key (spec 05 §3a).
    pub const WORK_REPORTS_UPLOAD_SECRET_KEY: &str = "work_reports/upload_secret_key";

    /// API key of a Linear account (spec 13).
    pub fn linear(account_id: i32) -> String {
        format!("linear/{account_id}")
    }

    /// API key of an Everhour account (spec 13).
    pub fn everhour(account_id: i32) -> String {
        format!("everhour/{account_id}")
    }
}

/// The production Linear GraphQL endpoint.
pub const DEFAULT_LINEAR_BASE_URL: &str = "https://api.linear.app/graphql";
/// The production Everhour REST endpoint.
pub const DEFAULT_EVERHOUR_BASE_URL: &str = "https://api.everhour.com";

/// One field of a section that did not validate (spec 12 §2: "validation
/// methods returning field-level errors shown under each field").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    /// The field, as a dotted path inside its section (`work_hours.start`).
    pub field: String,
    /// What is wrong, in the words the UI shows under the field.
    pub message: String,
}

impl FieldError {
    /// An error on `field`.
    fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }

    /// The error as the crate error type, so a caller that cannot show field
    /// errors (the data loaders) still gets a precise message.
    pub fn into_error(self) -> Error {
        Error::InvalidSetting {
            field: self.field,
            message: self.message,
        }
    }
}

/// The whole configuration of the application.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Time zone and the local day.
    pub general: General,
    /// Deadlines and scheduling strategy.
    pub scheduling: Scheduling,
    /// Estimation pipeline.
    pub estimation: Estimation,
    /// Working week.
    pub work_hours: WorkHours,
    /// Work-report ingestion.
    pub work_reports: WorkReports,
    /// WAL shipping.
    pub backup: Backup,
    /// Everhour export.
    pub everhour: Everhour,
}

/// `config.general` — time zone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// IANA time zone name (e.g. `Europe/Madrid`).
    pub timezone: String,
}

/// `config.scheduling` — what the scheduler treats as a deadline, a review
/// state, and the strategy a page opens on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scheduling {
    /// Label marking a strict deadline.
    pub hard_deadline_label: String,
    /// State names treated as "in review".
    pub review_state_names: Vec<String>,
    /// The strategy the Scheduling page starts on ([`StrategyPreset::label`]).
    pub default_strategy: String,
}

/// `config.estimation` — OpenRouter and the estimation budget.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Estimation {
    /// Base URL of the OpenRouter API; tests point it at a mock server.
    pub base_url: String,
    /// Chat model used for aspect extraction.
    pub chat_model: String,
    /// Embedding model.
    pub embedding_model: String,
    /// Hard cap on the paid calls (chat + embeddings) of one run (spec 06).
    pub max_calls_per_run: usize,
}

/// `config.work_hours` — the working week.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkHours {
    /// Lowercase three-letter day names: `mon`, `tue`, …
    pub days: Vec<String>,
    /// Local start time, `HH:MM`.
    pub start: String,
    /// Local end time, `HH:MM`.
    pub end: String,
    /// Fraction of the working window lost to meetings, `0.0..=1.0`.
    pub meeting_fraction: f64,
}

/// `config.work_reports` — the machines that produce work reports.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkReports {
    /// This machine's name; it is the directory the local reports live in.
    pub machine_name: String,
    /// Gap between two events that ends a run.
    pub idle_gap_minutes: i64,
    /// Padding added after the last event of a run.
    pub trailing_pad_minutes: i64,
    /// Directories whose sessions are not work on a ticket (spec 05 §6 rule 0),
    /// `~` expanded at the composition root.
    pub exclude_directories: Vec<String>,
    /// Machines whose work reports are pulled over ssh.
    pub remote: Vec<RemoteMachine>,
}

/// One remote machine of `work_reports.remote`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteMachine {
    /// Machine name (matches the `<machine>` directory).
    pub name: String,
    /// ssh destination, passed to the `ssh` binary.
    pub ssh: String,
    /// Directory holding the work reports on that machine.
    pub path: String,
    /// Extra arguments for the `ssh` binary, e.g. `["-p", "2222"]`.
    pub ssh_args: Vec<String>,
}

/// `config.backup` — WAL shipping to S3 (the credentials are secrets).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Backup {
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
}

/// `config.everhour` — the export day boundary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Everhour {
    /// Local time the working day starts at (spec 11: `04:00`), `HH:MM`.
    pub day_boundary: String,
}

impl Default for General {
    fn default() -> Self {
        Self {
            timezone: "Europe/Madrid".to_owned(),
        }
    }
}

impl Default for Scheduling {
    fn default() -> Self {
        Self {
            hard_deadline_label: "Hard Deadline".to_owned(),
            review_state_names: ["In Review", "Review", "To be tested", "QA"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            default_strategy: StrategyPreset::Balanced.label().to_owned(),
        }
    }
}

impl Default for Estimation {
    fn default() -> Self {
        Self {
            base_url: "https://openrouter.ai/api/v1".to_owned(),
            chat_model: "deepseek/deepseek-v4.1-flash".to_owned(),
            embedding_model: "openai/text-embedding-3-small".to_owned(),
            max_calls_per_run: 500,
        }
    }
}

impl Default for WorkHours {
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

impl Default for WorkReports {
    fn default() -> Self {
        Self {
            // The hostname is filled by the composition root: no library reads
            // the machine it runs on.
            machine_name: String::new(),
            idle_gap_minutes: 20,
            trailing_pad_minutes: 5,
            // The Autosched repository itself (spec 00 §Configuration): agents
            // working on Autosched mention tickets without working on them.
            exclude_directories: vec!["~/offworld-nexus/autosched".to_owned()],
            remote: Vec::new(),
        }
    }
}

impl Default for Backup {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: "https://ams3.digitaloceanspaces.com".to_owned(),
            region: "ams3".to_owned(),
            bucket: String::new(),
            prefix: "autosched".to_owned(),
        }
    }
}

impl Default for Everhour {
    fn default() -> Self {
        Self {
            day_boundary: "04:00".to_owned(),
        }
    }
}

impl Settings {
    /// The section named by a `setting` key, as JSON.
    pub fn section(&self, section: Section) -> serde_json::Value {
        match section {
            Section::General => serde_json::to_value(&self.general),
            Section::Scheduling => serde_json::to_value(&self.scheduling),
            Section::Estimation => serde_json::to_value(&self.estimation),
            Section::WorkHours => serde_json::to_value(&self.work_hours),
            Section::WorkReports => serde_json::to_value(&self.work_reports),
            Section::Backup => serde_json::to_value(&self.backup),
            Section::Everhour => serde_json::to_value(&self.everhour),
        }
        .expect("a settings section serializes to JSON")
    }

    /// Replace one section with its stored JSON value.
    pub fn set_section(&mut self, section: Section, value: &serde_json::Value) -> Result<()> {
        match section {
            Section::General => self.general = serde_json::from_value(value.clone())?,
            Section::Scheduling => self.scheduling = serde_json::from_value(value.clone())?,
            Section::Estimation => self.estimation = serde_json::from_value(value.clone())?,
            Section::WorkHours => self.work_hours = serde_json::from_value(value.clone())?,
            Section::WorkReports => self.work_reports = serde_json::from_value(value.clone())?,
            Section::Backup => self.backup = serde_json::from_value(value.clone())?,
            Section::Everhour => self.everhour = serde_json::from_value(value.clone())?,
        }
        Ok(())
    }

    /// The fields of every section that are not valid, in section order.
    pub fn validate(&self) -> Vec<FieldError> {
        Section::ALL
            .into_iter()
            .flat_map(|section| self.validate_section(section))
            .collect()
    }

    /// The fields of one section that are not valid.
    pub fn validate_section(&self, section: Section) -> Vec<FieldError> {
        match section {
            Section::General => self.general.validate(),
            Section::Scheduling => self.scheduling.validate(),
            Section::Estimation => self.estimation.validate(),
            Section::WorkHours => self.work_hours.validate(),
            Section::WorkReports => self.work_reports.validate(),
            Section::Backup => self.backup.validate(),
            Section::Everhour => self.everhour.validate(),
        }
    }

    /// Fail with the first invalid field of `section` (the loaders run before
    /// any UI can show the errors under the fields).
    pub fn require_valid(&self, section: Section) -> Result<()> {
        match self.validate_section(section).into_iter().next() {
            Some(error) => Err(error.into_error()),
            None => Ok(()),
        }
    }

    /// The time zone of `config.general` (`docs/spec/12-application.md` §2):
    /// the local time every date and time the UI shows is expressed in.
    ///
    /// Saving a section validates it, so this fails only on a value a
    /// hand-edited database holds.
    pub fn timezone(&self) -> Result<Tz> {
        self.require_valid(Section::General)?;
        Ok(self
            .general
            .timezone
            .parse()
            .expect("a validated time zone parses"))
    }

    /// The local day boundary of `config.everhour` (spec 11 §1, spec 14): the
    /// time of day a working day starts at, `04:00` by default.
    pub fn day_boundary(&self) -> Result<DayBoundary> {
        self.require_valid(Section::Everhour)?;
        Ok(DayBoundary::new(
            parse_clock_time(&self.everhour.day_boundary).expect("a validated day boundary parses"),
        ))
    }

    /// The working week of `config.work_hours` (spec 04 §Work hours).
    pub fn work_schedule(&self) -> Result<WorkSchedule> {
        self.require_valid(Section::WorkHours)?;
        self.require_valid(Section::Scheduling)?;

        let tz = self.timezone()?;
        let days: Vec<Weekday> = self
            .work_hours
            .days
            .iter()
            .map(|day| parse_weekday(day).expect("a validated weekday parses"))
            .collect();

        Ok(WorkSchedule {
            tz,
            days,
            start: parse_clock_time(&self.work_hours.start).expect("a validated start time parses"),
            end: parse_clock_time(&self.work_hours.end).expect("a validated end time parses"),
            meeting_fraction: self.work_hours.meeting_fraction,
        })
    }

    /// The issue-graph configuration of `autosched-core` (spec 03).
    ///
    /// `me` is empty here: the viewers of the connected Linear accounts come
    /// from the `linear_account` rows (spec 13), which the caller adds.
    pub fn graph_config(&self) -> GraphConfig {
        GraphConfig {
            me: Vec::new(),
            review_state_names: self.scheduling.review_state_names.clone(),
            hard_deadline_label: self.scheduling.hard_deadline_label.clone(),
        }
    }

    /// The interval tuning of `config.work_reports` (spec 05).
    ///
    /// `home` expands the `~` of the excluded directories; the composition root
    /// passes the user's home directory in.
    pub fn interval_tuning(&self, home: &Path) -> Result<IntervalTuning> {
        self.require_valid(Section::WorkReports)?;
        Ok(IntervalTuning {
            idle_gap: Duration::minutes(self.work_reports.idle_gap_minutes),
            trailing_pad: Duration::minutes(self.work_reports.trailing_pad_minutes),
            exclude_directories: self
                .work_reports
                .exclude_directories
                .iter()
                .map(|directory| crate::paths::expand_path(directory, home))
                .collect(),
            // The confidence and ticket-count rules are not settings
            // (spec 05 §6): they keep their core defaults.
            ..IntervalTuning::default()
        })
    }

    /// The strategy preset `config.scheduling.default_strategy` names.
    pub fn default_strategy(&self) -> Result<StrategyPreset> {
        self.require_valid(Section::Scheduling)?;
        Ok(strategy_preset(&self.scheduling.default_strategy)
            .expect("a validated strategy label names a preset"))
    }
}

impl General {
    /// `config.general`.
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if self.timezone.parse::<Tz>().is_err() {
            errors.push(FieldError::new(
                "general.timezone",
                format!("{:?} is not an IANA time zone", self.timezone),
            ));
        }
        errors
    }
}

impl Scheduling {
    /// `config.scheduling`.
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if self.hard_deadline_label.trim().is_empty() {
            errors.push(FieldError::new(
                "scheduling.hard_deadline_label",
                "name the Linear label that marks a hard deadline",
            ));
        }
        if self
            .review_state_names
            .iter()
            .any(|name| name.trim().is_empty())
        {
            errors.push(FieldError::new(
                "scheduling.review_state_names",
                "a review state name cannot be empty",
            ));
        }
        if strategy_preset(&self.default_strategy).is_none() {
            errors.push(FieldError::new(
                "scheduling.default_strategy",
                format!("{:?} is not a strategy", self.default_strategy),
            ));
        }
        errors
    }
}

impl Estimation {
    /// `config.estimation`.
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if !is_http_url(&self.base_url) {
            errors.push(FieldError::new(
                "estimation.base_url",
                "the OpenRouter base URL must start with http:// or https://",
            ));
        }
        if self.chat_model.trim().is_empty() {
            errors.push(FieldError::new(
                "estimation.chat_model",
                "name the chat model used to extract aspects",
            ));
        }
        if self.embedding_model.trim().is_empty() {
            errors.push(FieldError::new(
                "estimation.embedding_model",
                "name the embedding model",
            ));
        }
        if self.max_calls_per_run == 0 {
            errors.push(FieldError::new(
                "estimation.max_calls_per_run",
                "a run needs at least one call",
            ));
        }
        errors
    }
}

impl WorkHours {
    /// `config.work_hours`.
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if self.days.is_empty() {
            errors.push(FieldError::new(
                "work_hours.days",
                "no working day is selected",
            ));
        }
        for day in &self.days {
            if parse_weekday(day).is_none() {
                errors.push(FieldError::new(
                    "work_hours.days",
                    format!("{day:?} is not a three-letter weekday name"),
                ));
                break;
            }
        }
        let start = parse_clock_time(&self.start);
        let end = parse_clock_time(&self.end);
        if start.is_none() {
            errors.push(FieldError::new(
                "work_hours.start",
                "the working day starts at HH:MM",
            ));
        }
        if end.is_none() {
            errors.push(FieldError::new(
                "work_hours.end",
                "the working day ends at HH:MM",
            ));
        }
        if let (Some(start), Some(end)) = (start, end)
            && end <= start
        {
            errors.push(FieldError::new(
                "work_hours.end",
                format!("{} must be after {}", self.end, self.start),
            ));
        }
        if !(0.0..=1.0).contains(&self.meeting_fraction) {
            errors.push(FieldError::new(
                "work_hours.meeting_fraction",
                format!(
                    "the meeting fraction must be within 0 and 1, got {}",
                    self.meeting_fraction
                ),
            ));
        }
        errors
    }
}

impl WorkReports {
    /// `config.work_reports`.
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if self.machine_name.trim().is_empty() {
            errors.push(FieldError::new(
                "work_reports.machine_name",
                "name this machine: its reports are read from `<name>/`",
            ));
        }
        if self.idle_gap_minutes <= 0 {
            errors.push(FieldError::new(
                "work_reports.idle_gap_minutes",
                "the idle gap must be at least one minute",
            ));
        }
        if self.trailing_pad_minutes < 0 {
            errors.push(FieldError::new(
                "work_reports.trailing_pad_minutes",
                "the trailing pad cannot be negative",
            ));
        }
        for directory in &self.exclude_directories {
            if !directory.starts_with("~/") && !directory.starts_with('/') {
                errors.push(FieldError::new(
                    "work_reports.exclude_directories",
                    format!("{directory:?} must be an absolute path or start with ~/"),
                ));
                break;
            }
        }
        for (index, machine) in self.remote.iter().enumerate() {
            if machine.name.trim().is_empty() {
                errors.push(FieldError::new(
                    format!("work_reports.remote[{index}].name"),
                    "every remote machine needs a name",
                ));
            }
            if machine.ssh.trim().is_empty() {
                errors.push(FieldError::new(
                    format!("work_reports.remote[{index}].ssh"),
                    "every remote machine needs an ssh destination",
                ));
            }
            if machine.path.trim().is_empty() {
                errors.push(FieldError::new(
                    format!("work_reports.remote[{index}].path"),
                    "every remote machine needs the directory of its reports",
                ));
            }
        }
        errors
    }
}

impl Backup {
    /// `config.backup`.
    fn validate(&self) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if self.enabled {
            if !is_http_url(&self.endpoint) {
                errors.push(FieldError::new(
                    "backup.endpoint",
                    "the endpoint must start with http:// or https://",
                ));
            }
            if self.region.trim().is_empty() {
                errors.push(FieldError::new("backup.region", "name the bucket's region"));
            }
            if self.bucket.trim().is_empty() {
                errors.push(FieldError::new("backup.bucket", "name the bucket"));
            }
        }
        if self.prefix.trim().is_empty() {
            errors.push(FieldError::new(
                "backup.prefix",
                "the object key prefix cannot be empty",
            ));
        }
        errors
    }
}

impl Everhour {
    /// `config.everhour`.
    fn validate(&self) -> Vec<FieldError> {
        if parse_clock_time(&self.day_boundary).is_none() {
            return vec![FieldError::new(
                "everhour.day_boundary",
                "the day boundary is a HH:MM time",
            )];
        }
        Vec::new()
    }
}

/// The strategy preset with the label `label`.
pub fn strategy_preset(label: &str) -> Option<StrategyPreset> {
    StrategyPreset::ALL
        .into_iter()
        .find(|preset| preset.label() == label)
}

/// A `HH:MM` setting value.
pub fn parse_clock_time(value: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(value, "%H:%M").ok()
}

/// A `mon`/`tue`/… setting value.
pub fn parse_weekday(value: &str) -> Option<Weekday> {
    match value.to_ascii_lowercase().as_str() {
        "mon" => Some(Weekday::Mon),
        "tue" => Some(Weekday::Tue),
        "wed" => Some(Weekday::Wed),
        "thu" => Some(Weekday::Thu),
        "fri" => Some(Weekday::Fri),
        "sat" => Some(Weekday::Sat),
        "sun" => Some(Weekday::Sun),
        _ => None,
    }
}

/// Whether `value` is an absolute HTTP(S) URL.
fn is_http_url(value: &str) -> bool {
    let value = value.trim();
    url_with_scheme(value, "http://") || url_with_scheme(value, "https://")
}

/// `value` with `scheme` and something after it.
fn url_with_scheme(value: &str, scheme: &str) -> bool {
    value
        .strip_prefix(scheme)
        .is_some_and(|rest| !rest.trim().is_empty())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_defaults_are_the_spec_defaults_and_they_validate() {
        let settings = Settings::default();
        assert_eq!(settings.general.timezone, "Europe/Madrid");
        assert_eq!(settings.scheduling.hard_deadline_label, "Hard Deadline");
        assert_eq!(settings.scheduling.default_strategy, "Balanced");
        assert_eq!(settings.estimation.base_url, "https://openrouter.ai/api/v1");
        assert_eq!(settings.estimation.max_calls_per_run, 500);
        assert_eq!(
            settings.work_hours.days,
            ["mon", "tue", "wed", "thu", "fri"]
        );
        assert_eq!(settings.work_reports.idle_gap_minutes, 20);
        assert!(!settings.backup.enabled);
        assert_eq!(settings.everhour.day_boundary, "04:00");

        // The one default a library cannot know: this machine's name, which the
        // composition root fills from the hostname.
        let errors = settings.validate();
        assert_eq!(errors.len(), 1, "errors were {errors:?}");
        assert_eq!(errors[0].field, "work_reports.machine_name");
    }

    #[test]
    fn the_default_working_week_is_the_core_default() {
        let mut settings = Settings::default();
        settings.work_reports.machine_name = "zbook".to_owned();
        assert_eq!(
            settings.work_schedule().unwrap(),
            WorkSchedule::default(),
            "the settings and the core describe the same week"
        );
    }

    #[test]
    fn the_time_zone_and_the_day_boundary_come_from_their_sections() {
        let mut settings = Settings::default();
        settings.work_reports.machine_name = "zbook".to_owned();
        assert_eq!(settings.timezone().unwrap(), chrono_tz::Europe::Madrid);
        assert_eq!(
            settings.day_boundary().unwrap(),
            DayBoundary::new(NaiveTime::from_hms_opt(4, 0, 0).expect("04:00 is a valid time"))
        );

        settings.general.timezone = "Europe/Paris".to_owned();
        settings.everhour.day_boundary = "02:30".to_owned();
        assert_eq!(settings.timezone().unwrap(), chrono_tz::Europe::Paris);
        assert_eq!(
            settings.day_boundary().unwrap().time(),
            NaiveTime::from_hms_opt(2, 30, 0).expect("02:30 is a valid time")
        );

        // A value a hand-edited database holds is an error, not a guess.
        settings.everhour.day_boundary = "4".to_owned();
        assert!(settings.day_boundary().is_err());
        settings.everhour.day_boundary = "04:00".to_owned();
        settings.general.timezone = "Mars/Olympus".to_owned();
        assert!(settings.timezone().is_err());
        assert!(settings.work_schedule().is_err(), "and so is the week");
    }

    #[test]
    fn every_section_key_round_trips() {
        for section in Section::ALL {
            assert_eq!(Section::from_key(section.key()), Some(section));
            assert!(section.key().starts_with(SECTION_PREFIX));
        }
        assert_eq!(Section::from_key("ui.last_page"), None);
    }

    #[test]
    fn a_section_value_round_trips_through_json() {
        let mut settings = Settings::default();
        settings.work_hours.days = vec!["sat".to_owned()];
        let value = settings.section(Section::WorkHours);

        let mut reloaded = Settings::default();
        reloaded
            .set_section(Section::WorkHours, &value)
            .expect("the value was written by this model");
        assert_eq!(reloaded.work_hours, settings.work_hours);

        let error = reloaded
            .set_section(Section::WorkHours, &serde_json::json!({"days": 7}))
            .expect_err("a wrong shape is an error");
        assert!(matches!(error, Error::Json(_)), "error was {error:?}");
    }

    #[test]
    fn validation_names_the_field_it_rejects() {
        let mut settings = Settings::default();
        settings.work_reports.machine_name = "zbook".to_owned();

        let mut broken = settings.clone();
        broken.general.timezone = "Mars/Olympus".to_owned();
        broken.work_hours.end = "08:00".to_owned();
        broken.work_hours.meeting_fraction = 1.5;
        broken.work_hours.days = vec!["monday".to_owned()];
        broken.estimation.max_calls_per_run = 0;
        broken.estimation.base_url = "openrouter.ai".to_owned();
        broken.scheduling.default_strategy = "Clever".to_owned();
        broken.everhour.day_boundary = "4".to_owned();
        broken.backup.enabled = true;
        broken.backup.endpoint = "spaces.example.com".to_owned();
        broken.work_reports.remote.push(RemoteMachine::default());

        let fields: Vec<String> = broken
            .validate()
            .into_iter()
            .map(|error| error.field)
            .collect();
        for expected in [
            "general.timezone",
            "scheduling.default_strategy",
            "estimation.base_url",
            "estimation.max_calls_per_run",
            "work_hours.days",
            "work_hours.end",
            "work_hours.meeting_fraction",
            "work_reports.remote[0].name",
            "work_reports.remote[0].ssh",
            "work_reports.remote[0].path",
            "backup.endpoint",
            "backup.bucket",
            "everhour.day_boundary",
        ] {
            assert!(
                fields.iter().any(|field| field == expected),
                "{expected} is missing from {fields:?}"
            );
        }
    }

    #[test]
    fn an_unparseable_time_names_its_own_field() {
        let mut settings = Settings::default();
        settings.work_reports.machine_name = "zbook".to_owned();
        settings.work_hours.start = "9h".to_owned();
        let fields: Vec<String> = settings
            .validate()
            .into_iter()
            .map(|error| error.field)
            .collect();
        assert_eq!(fields, ["work_hours.start"]);
    }

    #[test]
    fn a_disabled_backup_does_not_need_an_endpoint() {
        let mut settings = Settings::default();
        settings.work_reports.machine_name = "zbook".to_owned();
        settings.backup.endpoint = String::new();
        settings.backup.region = String::new();
        settings.backup.bucket = String::new();
        assert_eq!(settings.validate(), Vec::new());
        assert!(settings.require_valid(Section::Backup).is_ok());
    }

    #[test]
    fn an_invalid_section_is_the_first_error_it_holds() {
        let mut settings = Settings::default();
        settings.work_hours.end = "08:00".to_owned();
        let error = settings
            .require_valid(Section::WorkHours)
            .expect_err("the week is invalid");
        assert!(matches!(
            error,
            Error::InvalidSetting { ref field, .. } if field == "work_hours.end"
        ));
    }

    #[test]
    fn the_interval_tuning_expands_the_excluded_directories() {
        let mut settings = Settings::default();
        settings.work_reports.machine_name = "zbook".to_owned();
        settings.work_reports.exclude_directories =
            vec!["~/dev/scratch".to_owned(), "/srv/work".to_owned()];

        let tuning = settings
            .interval_tuning(Path::new("/home/remy"))
            .expect("valid");
        assert_eq!(tuning.idle_gap, Duration::minutes(20));
        assert_eq!(tuning.trailing_pad, Duration::minutes(5));
        assert_eq!(
            tuning.exclude_directories,
            vec![
                std::path::PathBuf::from("/home/remy/dev/scratch"),
                std::path::PathBuf::from("/srv/work")
            ]
        );
    }

    #[test]
    fn the_graph_config_carries_the_deadline_and_review_vocabulary() {
        let settings = Settings::default();
        let config = settings.graph_config();
        assert!(config.me.is_empty(), "the viewers come from the accounts");
        assert_eq!(config.hard_deadline_label, "Hard Deadline");
        assert!(config.is_review_state("in review"));
    }

    #[test]
    fn secret_names_name_the_service_and_the_account() {
        assert_eq!(secret::linear(7), "linear/7");
        assert_eq!(secret::everhour(3), "everhour/3");
        assert_eq!(secret::OPENROUTER, "openrouter/api_key");
        assert_eq!(
            secret::WORK_REPORTS_UPLOAD_ACCESS_KEY,
            "work_reports/upload_access_key"
        );
        assert_eq!(
            secret::WORK_REPORTS_UPLOAD_SECRET_KEY,
            "work_reports/upload_secret_key"
        );
    }

    #[test]
    fn the_default_strategy_names_a_preset() {
        let settings = Settings::default();
        assert_eq!(
            settings.default_strategy().unwrap(),
            StrategyPreset::Balanced
        );
        assert_eq!(
            strategy_preset("Quick wins"),
            Some(StrategyPreset::QuickWins)
        );
        assert_eq!(strategy_preset("quick wins"), None);
    }
}
