//! The sections of the Settings window (`docs/spec/12-application.md` §2), in
//! the order the spec lists them.

use autosched_db::settings::Section;
use gpui_kit::{ElementId, SharedString};

/// One section of the Settings window.
///
/// Most sections edit one stored `config.<section>` value
/// ([`SettingsSection::stored`]); *Linear*, *Everhour* and *About* do not:
/// the accounts are rows and About reports what is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    /// The Linear accounts.
    Linear,
    /// Time zone.
    General,
    /// Working week.
    WorkHours,
    /// Work reports.
    WorkReports,
    /// Estimation.
    Estimation,
    /// Scheduling.
    Scheduling,
    /// Backup.
    Backup,
    /// Everhour accounts and the day boundary.
    Everhour,
    /// Database, version, counts.
    About,
}

impl SettingsSection {
    /// Every section, in the order the window shows them.
    pub const ALL: [SettingsSection; 9] = [
        SettingsSection::Linear,
        SettingsSection::General,
        SettingsSection::WorkHours,
        SettingsSection::WorkReports,
        SettingsSection::Estimation,
        SettingsSection::Scheduling,
        SettingsSection::Backup,
        SettingsSection::Everhour,
        SettingsSection::About,
    ];

    /// The name the element ids and the settings use.
    pub fn key(self) -> &'static str {
        match self {
            SettingsSection::Linear => "linear",
            SettingsSection::General => "general",
            SettingsSection::WorkHours => "work-hours",
            SettingsSection::WorkReports => "work-reports",
            SettingsSection::Estimation => "estimation",
            SettingsSection::Scheduling => "scheduling",
            SettingsSection::Backup => "backup",
            SettingsSection::Everhour => "everhour",
            SettingsSection::About => "about",
        }
    }

    /// The name the left list shows.
    pub fn label(self) -> &'static str {
        match self {
            SettingsSection::Linear => "Linear",
            SettingsSection::General => "General",
            SettingsSection::WorkHours => "Work hours",
            SettingsSection::WorkReports => "Work reports",
            SettingsSection::Estimation => "Estimation",
            SettingsSection::Scheduling => "Scheduling",
            SettingsSection::Backup => "Backup",
            SettingsSection::Everhour => "Everhour",
            SettingsSection::About => "About",
        }
    }

    /// The stored section this one edits, when it edits one.
    ///
    /// Everhour has one *as well as* its account list: the day boundary is a
    /// setting (spec 12 §2).
    pub fn stored(self) -> Option<Section> {
        match self {
            SettingsSection::Linear | SettingsSection::About => None,
            SettingsSection::General => Some(Section::General),
            SettingsSection::WorkHours => Some(Section::WorkHours),
            SettingsSection::WorkReports => Some(Section::WorkReports),
            SettingsSection::Estimation => Some(Section::Estimation),
            SettingsSection::Scheduling => Some(Section::Scheduling),
            SettingsSection::Backup => Some(Section::Backup),
            SettingsSection::Everhour => Some(Section::Everhour),
        }
    }

    /// Element id of the section's row in the left list.
    pub fn nav_id(self) -> ElementId {
        (ElementId::from("settings-nav"), self.key().to_owned()).into()
    }

    /// Element id of the section's body.
    pub fn body_id(self) -> ElementId {
        (ElementId::from("settings-section"), self.key().to_owned()).into()
    }

    /// Element id of the section's Save button, when it has one.
    pub fn save_id(self) -> ElementId {
        (ElementId::from("settings-save"), self.key().to_owned()).into()
    }

    /// Element id of the status line under the section's form.
    pub fn status_id(self) -> ElementId {
        (ElementId::from("settings-status"), self.key().to_owned()).into()
    }
}

impl From<Section> for SettingsSection {
    fn from(section: Section) -> Self {
        match section {
            Section::General => SettingsSection::General,
            Section::Scheduling => SettingsSection::Scheduling,
            Section::Estimation => SettingsSection::Estimation,
            Section::WorkHours => SettingsSection::WorkHours,
            Section::WorkReports => SettingsSection::WorkReports,
            Section::Backup => SettingsSection::Backup,
            Section::Everhour => SettingsSection::Everhour,
        }
    }
}

/// The section a persisted `ui.settings_section` value names, or `None` when it
/// names no section at all.
pub fn section_from_key(key: &str) -> Option<SettingsSection> {
    SettingsSection::ALL
        .into_iter()
        .find(|section| section.key() == key)
}

/// The `setting` key the window remembers the last section under.
pub const LAST_SECTION_KEY: &str = "ui.settings_section";

/// The label of a section, as a `SharedString` (the kit's components take one).
pub fn label_of(section: SettingsSection) -> SharedString {
    SharedString::from(section.label())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_has_a_key_a_label_and_a_unique_nav_id() {
        for section in SettingsSection::ALL {
            assert!(!section.key().is_empty());
            assert!(!section.label().is_empty());
            assert_eq!(section_from_key(section.key()), Some(section));
        }

        let ids: Vec<String> = SettingsSection::ALL
            .into_iter()
            .map(|section| section.nav_id().to_string())
            .collect();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(ids.len(), unique.len(), "the ids are {ids:?}");
    }

    #[test]
    fn the_stored_sections_round_trip_through_their_settings_section() {
        // Every stored section has exactly one window section that edits it:
        // a section nothing edits, or two that do, would be a setting the user
        // cannot reach (or can save twice).
        for stored in Section::ALL {
            let editors: Vec<SettingsSection> = SettingsSection::ALL
                .into_iter()
                .filter(|section| section.stored() == Some(stored))
                .collect();
            assert_eq!(editors, [SettingsSection::from(stored)], "{stored:?}");
        }
        assert_eq!(SettingsSection::Linear.stored(), None);
        assert_eq!(SettingsSection::About.stored(), None);
    }

    #[test]
    fn a_key_that_names_no_section_is_not_a_section() {
        assert_eq!(section_from_key("nope"), None);
        assert_eq!(section_from_key(""), None);
    }
}
