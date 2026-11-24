//! The editable fields of the settings sections.
//!
//! Every field knows how it is read from [`Settings`], how a text edit writes
//! back into it (the pure conversion the form needs), the path its validation
//! errors are reported under, and how it is labelled and rendered. Keeping
//! that in one place is what lets the window render nine sections from one
//! loop, and lets the conversions be tested without a window.

use autosched_db::settings::{Section, Settings, secret};
use gpui_kit::ElementId;

/// How a field is edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// A single line of text.
    Text,
    /// A number, edited with a number input.
    Number,
    /// A comma-separated list of short values.
    List,
    /// A secret: never read back from the keyring, only written.
    Secret,
    /// A setting that takes effect at once, edited with a `Switch`.
    Switch,
    /// One of a short visible set, edited with a `Select`.
    Select,
}

impl FieldKind {
    /// Whether the field is edited by a text control of its own.
    ///
    /// A `Switch` and a `Select` are built by the renderer of their field: the
    /// form keeps no text state for them.
    pub fn has_input(self) -> bool {
        !matches!(self, FieldKind::Switch | FieldKind::Select)
    }
}

/// One editable field of a stored settings section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    /// `general.timezone`.
    Timezone,
    /// `scheduling.hard_deadline_label`.
    HardDeadlineLabel,
    /// `scheduling.review_state_names`.
    ReviewStateNames,
    /// `scheduling.default_strategy`.
    DefaultStrategy,
    /// `estimation.base_url`.
    EstimationBaseUrl,
    /// `estimation.chat_model`.
    ChatModel,
    /// `estimation.embedding_model`.
    EmbeddingModel,
    /// `estimation.max_calls_per_run`.
    MaxCallsPerRun,
    /// `work_hours.days`.
    WorkDays,
    /// `work_hours.start`.
    WorkStart,
    /// `work_hours.end`.
    WorkEnd,
    /// `work_hours.meeting_fraction`.
    MeetingFraction,
    /// `work_reports.machine_name`.
    MachineName,
    /// `work_reports.idle_gap_minutes`.
    IdleGapMinutes,
    /// `work_reports.trailing_pad_minutes`.
    TrailingPadMinutes,
    /// `work_reports.exclude_directories`.
    ExcludeDirectories,
    /// The plugin upload key's access key id (keyring; spec 05 §3a).
    UploadAccessKey,
    /// The plugin upload key's secret access key (keyring; spec 05 §3a).
    UploadSecretKey,
    /// `backup.enabled`.
    BackupEnabled,
    /// `backup.endpoint`.
    BackupEndpoint,
    /// `backup.region`.
    BackupRegion,
    /// `backup.bucket`.
    BackupBucket,
    /// `backup.prefix`.
    BackupPrefix,
    /// `everhour.day_boundary`.
    EverhourDayBoundary,
    /// The OpenRouter API key (keyring).
    OpenRouterKey,
    /// The backup access key id (keyring).
    BackupAccessKey,
    /// The backup secret access key (keyring).
    BackupSecretKey,
}

impl Field {
    /// The section the field belongs to.
    pub fn section(self) -> Section {
        match self {
            Field::Timezone => Section::General,
            Field::HardDeadlineLabel | Field::ReviewStateNames | Field::DefaultStrategy => {
                Section::Scheduling
            }
            Field::EstimationBaseUrl
            | Field::ChatModel
            | Field::EmbeddingModel
            | Field::MaxCallsPerRun
            | Field::OpenRouterKey => Section::Estimation,
            Field::WorkDays | Field::WorkStart | Field::WorkEnd | Field::MeetingFraction => {
                Section::WorkHours
            }
            Field::MachineName
            | Field::IdleGapMinutes
            | Field::TrailingPadMinutes
            | Field::ExcludeDirectories
            | Field::UploadAccessKey
            | Field::UploadSecretKey => Section::WorkReports,
            Field::BackupEnabled
            | Field::BackupEndpoint
            | Field::BackupRegion
            | Field::BackupBucket
            | Field::BackupPrefix
            | Field::BackupAccessKey
            | Field::BackupSecretKey => Section::Backup,
            Field::EverhourDayBoundary => Section::Everhour,
        }
    }

    /// Every field of `section`, in the order its form shows them.
    pub fn of(section: Section) -> Vec<Field> {
        Self::ALL
            .into_iter()
            .filter(|field| field.section() == section)
            .collect()
    }

    /// Every field, in section order.
    pub const ALL: [Field; 27] = [
        Field::Timezone,
        Field::HardDeadlineLabel,
        Field::ReviewStateNames,
        Field::DefaultStrategy,
        Field::EstimationBaseUrl,
        Field::ChatModel,
        Field::EmbeddingModel,
        Field::MaxCallsPerRun,
        Field::OpenRouterKey,
        Field::WorkDays,
        Field::WorkStart,
        Field::WorkEnd,
        Field::MeetingFraction,
        Field::MachineName,
        Field::IdleGapMinutes,
        Field::TrailingPadMinutes,
        Field::ExcludeDirectories,
        Field::UploadAccessKey,
        Field::UploadSecretKey,
        Field::BackupEnabled,
        Field::BackupEndpoint,
        Field::BackupRegion,
        Field::BackupBucket,
        Field::BackupPrefix,
        Field::BackupAccessKey,
        Field::BackupSecretKey,
        Field::EverhourDayBoundary,
    ];

    /// The path the field's errors are reported under (`work_hours.start`),
    /// the same spelling [`Settings::validate_section`] uses.
    pub fn path(self) -> &'static str {
        match self {
            Field::Timezone => "general.timezone",
            Field::HardDeadlineLabel => "scheduling.hard_deadline_label",
            Field::ReviewStateNames => "scheduling.review_state_names",
            Field::DefaultStrategy => "scheduling.default_strategy",
            Field::EstimationBaseUrl => "estimation.base_url",
            Field::ChatModel => "estimation.chat_model",
            Field::EmbeddingModel => "estimation.embedding_model",
            Field::MaxCallsPerRun => "estimation.max_calls_per_run",
            Field::OpenRouterKey => "estimation.api_key",
            Field::WorkDays => "work_hours.days",
            Field::WorkStart => "work_hours.start",
            Field::WorkEnd => "work_hours.end",
            Field::MeetingFraction => "work_hours.meeting_fraction",
            Field::MachineName => "work_reports.machine_name",
            Field::IdleGapMinutes => "work_reports.idle_gap_minutes",
            Field::TrailingPadMinutes => "work_reports.trailing_pad_minutes",
            Field::ExcludeDirectories => "work_reports.exclude_directories",
            Field::UploadAccessKey => "work_reports.upload_access_key",
            Field::UploadSecretKey => "work_reports.upload_secret_key",
            Field::BackupEnabled => "backup.enabled",
            Field::BackupEndpoint => "backup.endpoint",
            Field::BackupRegion => "backup.region",
            Field::BackupBucket => "backup.bucket",
            Field::BackupPrefix => "backup.prefix",
            Field::BackupAccessKey => "backup.access_key",
            Field::BackupSecretKey => "backup.secret_key",
            Field::EverhourDayBoundary => "everhour.day_boundary",
        }
    }

    /// The label the form shows.
    pub fn label(self) -> &'static str {
        match self {
            Field::Timezone => "Time zone",
            Field::HardDeadlineLabel => "Hard deadline label",
            Field::ReviewStateNames => "Review state names",
            Field::DefaultStrategy => "Default strategy",
            Field::EstimationBaseUrl => "OpenRouter base URL",
            Field::ChatModel => "Chat model",
            Field::EmbeddingModel => "Embedding model",
            Field::MaxCallsPerRun => "Max calls per run",
            Field::OpenRouterKey => "OpenRouter API key",
            Field::WorkDays => "Working days",
            Field::WorkStart => "Starts at",
            Field::WorkEnd => "Ends at",
            Field::MeetingFraction => "Meeting fraction",
            Field::MachineName => "This machine",
            Field::IdleGapMinutes => "Idle gap (minutes)",
            Field::TrailingPadMinutes => "Trailing pad (minutes)",
            Field::ExcludeDirectories => "Excluded directories",
            Field::UploadAccessKey => "Upload access key",
            Field::UploadSecretKey => "Upload secret key",
            Field::BackupEnabled => "Back up to S3",
            Field::BackupEndpoint => "Endpoint",
            Field::BackupRegion => "Region",
            Field::BackupBucket => "Bucket",
            Field::BackupPrefix => "Prefix",
            Field::BackupAccessKey => "Access key",
            Field::BackupSecretKey => "Secret key",
            Field::EverhourDayBoundary => "Day boundary",
        }
    }

    /// Help text under the field, when the value needs explaining.
    pub fn help(self) -> Option<&'static str> {
        match self {
            Field::Timezone => Some("IANA name, e.g. Europe/Madrid"),
            Field::ReviewStateNames => Some("Comma separated; case-insensitive"),
            Field::WorkDays => Some("Comma separated: mon, tue, …"),
            Field::ExcludeDirectories => {
                Some("Comma separated; a session under one of these is not work on a ticket")
            }
            Field::MeetingFraction => Some("Share of the working window lost to meetings, 0 to 1"),
            Field::MachineName => Some("Work reports of this machine live in `<name>/`"),
            Field::UploadAccessKey => {
                Some("The bucket's key id; a limited-access Spaces key is recommended")
            }
            Field::BackupPrefix => Some("Object key prefix in the bucket"),
            Field::EverhourDayBoundary => Some("Local time the working day starts at"),
            _ => None,
        }
    }

    /// How the field is edited.
    pub fn kind(self) -> FieldKind {
        match self {
            Field::DefaultStrategy => FieldKind::Select,
            Field::BackupEnabled => FieldKind::Switch,
            Field::MaxCallsPerRun
            | Field::IdleGapMinutes
            | Field::TrailingPadMinutes
            | Field::MeetingFraction => FieldKind::Number,
            Field::ReviewStateNames | Field::WorkDays | Field::ExcludeDirectories => {
                FieldKind::List
            }
            Field::OpenRouterKey
            | Field::BackupAccessKey
            | Field::BackupSecretKey
            | Field::UploadAccessKey
            | Field::UploadSecretKey => FieldKind::Secret,
            _ => FieldKind::Text,
        }
    }

    /// The keyring name of a secret field.
    pub fn secret_name(self) -> Option<&'static str> {
        match self {
            Field::OpenRouterKey => Some(secret::OPENROUTER),
            Field::BackupAccessKey => Some(secret::BACKUP_ACCESS_KEY),
            Field::BackupSecretKey => Some(secret::BACKUP_SECRET_KEY),
            Field::UploadAccessKey => Some(secret::WORK_REPORTS_UPLOAD_ACCESS_KEY),
            Field::UploadSecretKey => Some(secret::WORK_REPORTS_UPLOAD_SECRET_KEY),
            _ => None,
        }
    }

    /// Element id of the field's control.
    pub fn input_id(self) -> ElementId {
        (ElementId::from("settings-field"), self.path().to_owned()).into()
    }

    /// The value the form shows for the non-secret fields.
    ///
    /// A secret has no readable value: the form shows an empty control with a
    /// placeholder that says whether the keyring holds one.
    pub fn value(self, settings: &Settings) -> String {
        match self {
            Field::Timezone => settings.general.timezone.clone(),
            Field::HardDeadlineLabel => settings.scheduling.hard_deadline_label.clone(),
            Field::ReviewStateNames => settings.scheduling.review_state_names.join(", "),
            Field::DefaultStrategy => settings.scheduling.default_strategy.clone(),
            Field::EstimationBaseUrl => settings.estimation.base_url.clone(),
            Field::ChatModel => settings.estimation.chat_model.clone(),
            Field::EmbeddingModel => settings.estimation.embedding_model.clone(),
            Field::MaxCallsPerRun => settings.estimation.max_calls_per_run.to_string(),
            Field::WorkDays => settings.work_hours.days.join(", "),
            Field::WorkStart => settings.work_hours.start.clone(),
            Field::WorkEnd => settings.work_hours.end.clone(),
            Field::MeetingFraction => format_number(settings.work_hours.meeting_fraction),
            Field::MachineName => settings.work_reports.machine_name.clone(),
            Field::IdleGapMinutes => settings.work_reports.idle_gap_minutes.to_string(),
            Field::TrailingPadMinutes => settings.work_reports.trailing_pad_minutes.to_string(),
            Field::ExcludeDirectories => settings.work_reports.exclude_directories.join(", "),
            Field::BackupEnabled => settings.backup.enabled.to_string(),
            Field::BackupEndpoint => settings.backup.endpoint.clone(),
            Field::BackupRegion => settings.backup.region.clone(),
            Field::BackupBucket => settings.backup.bucket.clone(),
            Field::BackupPrefix => settings.backup.prefix.clone(),
            Field::EverhourDayBoundary => settings.everhour.day_boundary.clone(),
            Field::OpenRouterKey
            | Field::BackupAccessKey
            | Field::BackupSecretKey
            | Field::UploadAccessKey
            | Field::UploadSecretKey => String::new(),
        }
    }

    /// Write the text of an edit into `settings`.
    ///
    /// Only a value the field cannot parse is refused; whether the value is
    /// *sensible* is the settings model's validation, so the two never
    /// disagree about who rejects what.
    pub fn write(self, settings: &mut Settings, text: &str) -> Result<(), String> {
        match self {
            Field::Timezone => settings.general.timezone = text.trim().to_owned(),
            Field::HardDeadlineLabel => {
                settings.scheduling.hard_deadline_label = text.trim().to_owned()
            }
            Field::ReviewStateNames => {
                settings.scheduling.review_state_names = list(text);
            }
            Field::DefaultStrategy => settings.scheduling.default_strategy = text.trim().to_owned(),
            Field::EstimationBaseUrl => settings.estimation.base_url = text.trim().to_owned(),
            Field::ChatModel => settings.estimation.chat_model = text.trim().to_owned(),
            Field::EmbeddingModel => settings.estimation.embedding_model = text.trim().to_owned(),
            Field::MaxCallsPerRun => {
                settings.estimation.max_calls_per_run = whole_number(text, "a whole number")?
            }
            Field::WorkDays => {
                settings.work_hours.days = list(text)
                    .into_iter()
                    .map(|day| day.to_lowercase())
                    .collect()
            }
            Field::WorkStart => settings.work_hours.start = text.trim().to_owned(),
            Field::WorkEnd => settings.work_hours.end = text.trim().to_owned(),
            Field::MeetingFraction => settings.work_hours.meeting_fraction = number(text)?,
            Field::MachineName => settings.work_reports.machine_name = text.trim().to_owned(),
            Field::IdleGapMinutes => {
                settings.work_reports.idle_gap_minutes =
                    whole_number(text, "a number of minutes")? as i64
            }
            Field::TrailingPadMinutes => {
                settings.work_reports.trailing_pad_minutes =
                    whole_number(text, "a number of minutes")? as i64
            }
            Field::ExcludeDirectories => {
                settings.work_reports.exclude_directories = list(text);
            }
            Field::BackupEnabled => settings.backup.enabled = text == "true",
            Field::BackupEndpoint => settings.backup.endpoint = text.trim().to_owned(),
            Field::BackupRegion => settings.backup.region = text.trim().to_owned(),
            Field::BackupBucket => settings.backup.bucket = text.trim().to_owned(),
            Field::BackupPrefix => settings.backup.prefix = text.trim().to_owned(),
            Field::EverhourDayBoundary => settings.everhour.day_boundary = text.trim().to_owned(),
            // Secrets have no place in the settings model: they live in the
            // keyring (the window keeps the typed text until Save).
            Field::OpenRouterKey
            | Field::BackupAccessKey
            | Field::BackupSecretKey
            | Field::UploadAccessKey
            | Field::UploadSecretKey => {}
        }
        Ok(())
    }
}

/// A comma-separated list of short values, trimmed, empty entries dropped.
fn list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A whole number, with the field's own wording of what it should be.
fn whole_number(text: &str, what: &str) -> Result<usize, String> {
    text.trim()
        .parse::<usize>()
        .map_err(|_| format!("{what} is expected, got {:?}", text.trim()))
}

/// A finite number.
fn number(text: &str) -> Result<f64, String> {
    match text.trim().parse::<f64>() {
        Ok(value) if value.is_finite() => Ok(value),
        _ => Err(format!("a number is expected, got {:?}", text.trim())),
    }
}

/// A number as the form shows it: no trailing zeros (`0.5`, not `0.500`).
fn format_number(value: f64) -> String {
    let text = format!("{value:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn every_field_of_a_section_round_trips_its_value() {
        let settings = Settings::default();
        for field in Field::ALL {
            let value = field.value(&settings);
            match field.kind() {
                FieldKind::Secret => assert!(value.is_empty(), "{field:?} shows a value"),
                _ => {
                    let mut written = Settings::default();
                    field
                        .write(&mut written, &value)
                        .unwrap_or_else(|error| panic!("{field:?} refused its own value: {error}"));
                }
            }
        }
    }

    #[test]
    fn a_written_value_is_what_the_field_reads_back() {
        let mut settings = Settings::default();
        Field::Timezone
            .write(&mut settings, "  Europe/Paris  ")
            .unwrap();
        assert_eq!(Field::Timezone.value(&settings), "Europe/Paris");

        Field::ReviewStateNames
            .write(&mut settings, "QA, Review ,, ")
            .unwrap();
        assert_eq!(settings.scheduling.review_state_names, ["QA", "Review"]);

        Field::WorkDays.write(&mut settings, "Mon, TUE").unwrap();
        assert_eq!(settings.work_hours.days, ["mon", "tue"]);

        Field::IdleGapMinutes.write(&mut settings, "30").unwrap();
        assert_eq!(settings.work_reports.idle_gap_minutes, 30);
        assert_eq!(Field::IdleGapMinutes.value(&settings), "30");

        Field::MeetingFraction.write(&mut settings, "0.25").unwrap();
        assert_eq!(settings.work_hours.meeting_fraction, 0.25);
        assert_eq!(Field::MeetingFraction.value(&settings), "0.25");
    }

    #[test]
    fn a_value_a_field_cannot_parse_is_refused_and_changes_nothing() {
        let mut settings = Settings::default();
        let error = Field::IdleGapMinutes
            .write(&mut settings, "soon")
            .expect_err("not a number");
        assert!(error.contains("soon"), "error was {error}");
        assert_eq!(settings.work_reports.idle_gap_minutes, 20);

        assert!(Field::MeetingFraction.write(&mut settings, "0,5").is_err());
        assert!(Field::MaxCallsPerRun.write(&mut settings, "-1").is_err());
        assert!(Field::MeetingFraction.write(&mut settings, "NaN").is_err());
    }

    #[test]
    fn every_field_names_the_section_it_belongs_to() {
        for section in Section::ALL {
            let fields = Field::of(section);
            assert!(!fields.is_empty(), "{section:?} has no field");
            for field in fields {
                assert_eq!(field.section(), section);
                assert!(
                    field.path().starts_with(section.field_prefix()),
                    "{field:?} reports under {}, not {}",
                    field.path(),
                    section.field_prefix()
                );
            }
        }
    }

    #[test]
    fn only_the_secret_fields_name_a_secret() {
        for field in Field::ALL {
            let secret = field.secret_name();
            assert_eq!(
                secret.is_some(),
                field.kind() == FieldKind::Secret,
                "{field:?} disagrees about being a secret"
            );
        }
        assert_eq!(
            Field::OpenRouterKey.secret_name(),
            Some("openrouter/api_key")
        );
    }

    #[test]
    fn a_field_id_is_unique_and_derived_from_its_path() {
        let ids: Vec<String> = Field::ALL
            .into_iter()
            .map(|field| field.input_id().to_string())
            .collect();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(ids.len(), unique.len(), "the ids are {ids:?}");
        assert_eq!(
            Field::WorkStart.input_id().to_string(),
            "settings-field-work_hours.start"
        );
    }
}
