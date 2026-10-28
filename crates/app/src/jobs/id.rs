//! The jobs of `docs/spec/12-application.md` §5, named.
//!
//! A [`JobId`] is the stable name of one job: the `job_run.job` column, the
//! element id of its status row, what Activity filters on. The name of an
//! account's sync job carries its account id, so two accounts are two jobs
//! with two rows and two histories (spec 13).

use crate::settings::SettingsSection;

/// One background or manual job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JobId {
    /// Linear sync of one account (spec 02, spec 13).
    LinearSync {
        /// The `linear_account.id` the sync belongs to.
        account_id: i32,
    },
    /// Work-report ingestion: this machine's reports and every remote one
    /// (spec 05 §5).
    WorkReports,
    /// The estimation pipeline, after a sync that changed issues (spec 06 §6).
    Estimates,
    /// WAL shipping and the manual backups (`docs/spec/07-replication.md`).
    Backup,
    /// The Everhour export (`docs/spec/11-everhour-export.md` §3). Manual
    /// only — the preview's **Export N days to Everhour** asks for it — but it
    /// keeps the status row of `docs/spec/12-application.md` §1, where the job
    /// is listed as "Everhour".
    EverhourExport,
    /// A restore from the bucket (spec 12 §2, spec 07 §Restore). Manual only:
    /// it has no status row, but its runs are in Activity.
    Restore,
    /// Installing the OpenCode work-report plugin on one machine (spec 05 §3,
    /// spec 12 §2). Manual only: the Settings window asks for it.
    PluginInstall,
    /// The history backfill of every machine, then ingestion (spec 05 §4).
    /// Manual only, from Settings › Work reports.
    HistoryImport,
    /// The full historical backfill of spec 06 §7: the tickets of confident
    /// markers are fetched from Linear by identifier, then the estimation runs
    /// over everything. Manual only, from Settings › Estimation.
    TrainOnHistory,
}

impl JobId {
    /// The stable name: `job_run.job`, what Activity filters on.
    pub fn key(self) -> String {
        match self {
            JobId::LinearSync { account_id } => format!("linear-sync:{account_id}"),
            JobId::WorkReports => "work-reports".to_owned(),
            JobId::Estimates => "estimates".to_owned(),
            JobId::Backup => "backup".to_owned(),
            JobId::EverhourExport => "everhour-export".to_owned(),
            JobId::Restore => "restore".to_owned(),
            JobId::PluginInstall => "plugin-install".to_owned(),
            JobId::HistoryImport => "history-import".to_owned(),
            JobId::TrainOnHistory => "train-on-history".to_owned(),
        }
    }

    /// Whether the status panel carries a row for this job (spec 12 §1: one
    /// row per background job).
    pub fn has_status_row(self) -> bool {
        // The manual actions are not background jobs: their runs are in
        // Activity, and the panel keeps the rows spec 12 §1 lists.
        !matches!(
            self,
            JobId::Restore | JobId::PluginInstall | JobId::HistoryImport | JobId::TrainOnHistory
        )
    }

    /// The name the status panel and the Activity filter show.
    ///
    /// `account` is the account's display name, for the jobs that belong to
    /// one (`None` when the caller does not know it, e.g. a run of an account
    /// that was since removed).
    pub fn label(self, account: Option<&str>) -> String {
        match self {
            JobId::LinearSync { account_id } => match account {
                Some(name) => format!("Linear · {name}"),
                None => format!("Linear · account {account_id}"),
            },
            JobId::WorkReports => "Work reports".to_owned(),
            JobId::Estimates => "Estimates".to_owned(),
            JobId::Backup => "Backup".to_owned(),
            JobId::EverhourExport => "Everhour".to_owned(),
            JobId::Restore => "Restore".to_owned(),
            JobId::PluginInstall => "Install plugin".to_owned(),
            JobId::HistoryImport => "Import history".to_owned(),
            JobId::TrainOnHistory => "Train on history".to_owned(),
        }
    }

    /// Whether **Sync now** runs this job (spec 12 §1: Linear sync plus the
    /// work-report ingestion).
    pub fn covered_by_sync_now(self) -> bool {
        matches!(self, JobId::LinearSync { .. } | JobId::WorkReports)
    }

    /// The Settings section that configures this job: where a "not
    /// configured" row links to (spec 12 §1).
    pub fn section(self) -> SettingsSection {
        match self {
            JobId::LinearSync { .. } => SettingsSection::Linear,
            JobId::WorkReports => SettingsSection::WorkReports,
            JobId::Estimates => SettingsSection::Estimation,
            JobId::Backup | JobId::Restore => SettingsSection::Backup,
            JobId::EverhourExport => SettingsSection::Everhour,
            JobId::PluginInstall | JobId::HistoryImport => SettingsSection::WorkReports,
            JobId::TrainOnHistory => SettingsSection::Estimation,
        }
    }
}

/// Why a run happened (spec 12 §3: the `trigger` column).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The job's own interval came up.
    Schedule,
    /// The user asked for it (Sync now, Back up now, Restore…, Test).
    Manual,
    /// The first reconcile after the application started.
    Startup,
    /// The job became configured, or the settings that drive it changed.
    Settings,
}

impl Trigger {
    /// The name the column stores.
    pub fn key(self) -> &'static str {
        match self {
            Trigger::Schedule => "schedule",
            Trigger::Manual => "manual",
            Trigger::Startup => "startup",
            Trigger::Settings => "settings",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_of_a_job_is_stable_and_names_its_account() {
        assert_eq!(JobId::LinearSync { account_id: 2 }.key(), "linear-sync:2");
        assert_eq!(JobId::WorkReports.key(), "work-reports");
        assert_eq!(JobId::Estimates.key(), "estimates");
        assert_eq!(JobId::Backup.key(), "backup");
        assert_eq!(JobId::EverhourExport.key(), "everhour-export");
        assert_eq!(JobId::Restore.key(), "restore");
        assert_eq!(JobId::PluginInstall.key(), "plugin-install");
        assert_eq!(JobId::HistoryImport.key(), "history-import");
        assert_eq!(JobId::TrainOnHistory.key(), "train-on-history");
    }

    #[test]
    fn every_job_labels_itself_with_and_without_an_account_name() {
        for id in [
            JobId::LinearSync { account_id: 1 },
            JobId::LinearSync { account_id: 42 },
            JobId::WorkReports,
            JobId::Estimates,
            JobId::Backup,
            JobId::EverhourExport,
            JobId::Restore,
            JobId::PluginInstall,
            JobId::HistoryImport,
            JobId::TrainOnHistory,
        ] {
            assert!(!id.label(None).is_empty());
            assert!(!id.label(Some("work")).is_empty());
        }
        assert_eq!(
            JobId::LinearSync { account_id: 7 }.label(Some("Primagaz")),
            "Linear · Primagaz"
        );
        assert_eq!(
            JobId::LinearSync { account_id: 7 }.label(None),
            "Linear · account 7"
        );
    }

    #[test]
    fn only_the_background_jobs_carry_a_status_row() {
        assert!(JobId::WorkReports.has_status_row());
        assert!(JobId::Backup.has_status_row());
        for action in [
            JobId::Restore,
            JobId::PluginInstall,
            JobId::HistoryImport,
            JobId::TrainOnHistory,
        ] {
            assert!(
                !action.has_status_row(),
                "{action:?} is an action, not a background job"
            );
        }
    }
}
