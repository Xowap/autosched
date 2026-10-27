//! What the status panel renders and what the shell is told
//! (`docs/spec/12-application.md` §1, §5).
//!
//! The runner owns one [`JobStatus`] per job and publishes the whole set on a
//! `watch` channel: the panel draws every row and the *Sync now* button asks
//! the same value whether the jobs it starts are running, so one subscription
//! keeps the whole chrome in step. Each job still has its own state machine —
//! its own last success, its own failure, its own "not configured" fact.
//!
//! Failures are also published as [`JobEvent`]s, which is what raises the
//! **Notification** with its **Details** action (spec 12 §1).

use chrono::{DateTime, Utc};

use crate::jobs::JobId;
use crate::settings::SettingsSection;

/// What one job is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
    /// The settings this job needs are not complete: it does not run, and the
    /// row links to the section that would fix it (spec 12 §1).
    NotConfigured {
        /// The Settings section that configures it.
        section: SettingsSection,
    },
    /// Waiting for its next run. `last_ok_at` is when it last succeeded
    /// (`None` when it never has).
    Idle {
        /// End of the last successful run.
        last_ok_at: Option<DateTime<Utc>>,
    },
    /// Running right now.
    Running {
        /// Start of the run.
        since: DateTime<Utc>,
    },
    /// The last run failed.
    Failing {
        /// End of the failed run.
        since: DateTime<Utc>,
        /// One line naming what went wrong (spec 12 §4: never raw debug
        /// output).
        message: String,
    },
}

impl JobState {
    /// Whether a run of this job is in flight.
    pub fn is_running(&self) -> bool {
        matches!(self, JobState::Running { .. })
    }
}

/// How one job is doing, as the panel draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobStatus {
    id: JobId,
    label: String,
    state: JobState,
}

impl JobStatus {
    /// The row of `id`, labelled `label`, in `state`.
    pub fn new(id: JobId, label: impl Into<String>, state: JobState) -> Self {
        Self {
            id,
            label: label.into(),
            state,
        }
    }

    /// Which job this is.
    pub fn id(&self) -> JobId {
        self.id
    }

    /// The name the panel shows.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// What it is doing.
    pub fn state(&self) -> &JobState {
        &self.state
    }
}

/// Every job the runner knows, in panel order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusSnapshot {
    rows: Vec<JobStatus>,
}

impl StatusSnapshot {
    /// A snapshot of `rows`.
    pub fn new(rows: Vec<JobStatus>) -> Self {
        Self { rows }
    }

    /// The rows, in the order of the panel.
    pub fn rows(&self) -> &[JobStatus] {
        &self.rows
    }

    /// Whether the panel has anything to draw.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The row of `id`, when the runner knows the job.
    pub fn get(&self, id: JobId) -> Option<&JobStatus> {
        self.rows.iter().find(|row| row.id == id)
    }

    /// Whether any of `ids` is running — what disables *Sync now*
    /// (spec 12 §1).
    pub fn any_running<'a>(&self, ids: impl IntoIterator<Item = &'a JobId>) -> bool {
        ids.into_iter().any(|id| {
            self.get(*id)
                .is_some_and(|row| row.state.is_running())
        })
    }
}

/// What a finished run tells the shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobEvent {
    run_id: i32,
    job: JobId,
    outcome: Outcome,
}

impl JobEvent {
    /// The event of run `run_id` of `job`.
    pub fn new(run_id: i32, job: JobId, outcome: Outcome) -> Self {
        Self {
            run_id,
            job,
            outcome,
        }
    }

    /// The `job_run.id` the event is about (Activity opens it).
    pub fn run_id(&self) -> i32 {
        self.run_id
    }

    /// Which job ran.
    pub fn job(&self) -> JobId {
        self.job
    }

    /// How it went.
    pub fn outcome(&self) -> &Outcome {
        &self.outcome
    }
}

/// How a run went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It succeeded, with the one-line summary Activity shows.
    Ok {
        /// e.g. `synced 12 issues, 3 relations`.
        summary: String,
    },
    /// It failed: one line for the user, plus the hint of spec 12 §4 when the
    /// failure is one we know how to fix.
    Failed {
        /// One line naming what went wrong.
        message: String,
        /// What to do about it, when we know.
        hint: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::JobId;

    fn row(id: JobId, state: JobState) -> JobStatus {
        JobStatus::new(id, "job", state)
    }

    #[test]
    fn a_snapshot_answers_what_the_chrome_asks() {
        let running = JobState::Running {
            since: Utc::now(),
        };
        let snapshot = StatusSnapshot::new(vec![
            row(JobId::LinearSync { account_id: 1 }, running),
            row(JobId::WorkReports, JobState::Idle { last_ok_at: None }),
        ]);

        assert!(snapshot.any_running([&JobId::LinearSync { account_id: 1 }]));
        assert!(snapshot.any_running([
            &JobId::LinearSync { account_id: 1 },
            &JobId::WorkReports,
        ]));
        assert!(
            !snapshot.any_running([&JobId::WorkReports]),
            "Reports is idle"
        );
        assert!(
            !snapshot.any_running([&JobId::Backup]),
            "a job the runner does not know cannot be running"
        );
        assert_eq!(snapshot.get(JobId::WorkReports).map(JobStatus::label), Some("job"));
        assert!(!snapshot.is_empty());
        assert!(StatusSnapshot::default().is_empty());
    }
}
