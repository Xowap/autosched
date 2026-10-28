//! The background jobs of `docs/spec/12-application.md` §5.
//!
//! One task owns them all ([`JobRunner`]): it schedules the periodic ones
//! (Linear sync per account, work-report ingestion), reacts to what they did
//! (the estimation runs after a sync that changed issues), keeps the
//! continuous WAL shipper alive ([`backup`]), and runs the manual ones
//! **Sync now**, **Back up now** and **Restore…** through the same path so
//! they appear in Activity too.
//!
//! What each piece is:
//!
//! * [`id`] — the stable name of a job (`linear-sync:2`, `work-reports`, …)
//!   and why a run happened;
//! * [`status`] — what the status panel draws and what the shell is told when
//!   a run fails;
//! * [`runner`] — the scheduler and the job bodies;
//! * [`clients`] — the port the jobs reach the outside world through (Linear,
//!   OpenRouter, the bucket), so a test runs the real pipeline against local
//!   fakes;
//! * [`backup`] — the WAL shipper behind the *Backup* job (spec 07);
//! * [`restore`] — what the process that opens a restored database does to
//!   finish the **Restore…** of the previous one (spec 07 §Restore);
//! * [`timer`] — waiting, injected, so a five-minute period is testable;
//! * [`logs`] — the `tracing` layer that writes the app's events to
//!   `log_entry` for the Activity page;
//! * [`diagnose`] — the actionable hints of spec 12 §4.

pub mod backup;
pub mod clients;
pub mod diagnose;
pub mod id;
pub mod logs;
pub mod restore;
pub mod runner;
pub mod status;
pub mod timer;

pub use backup::{Backup, BackupSpec, LiveBackup};
pub use clients::{Estimation, JobClients, LiveJobClients};
pub use diagnose::{Hint, diagnose};
pub use id::{JobId, Trigger};
pub use logs::{LogWriter, SqliteLogs};
pub use restore::finish_pending_restore;
pub use runner::{JobDeps, JobRunner, LINEAR_SYNC_INTERVAL, ReopenRequest, WORK_REPORTS_INTERVAL};
pub use status::{JobEvent, JobState, JobStatus, Outcome, StatusSnapshot};
pub use timer::{SystemTimer, Timer};

#[cfg(any(test, feature = "test-support"))]
pub use backup::FakeBackup;
#[cfg(any(test, feature = "test-support"))]
pub use clients::FakeJobClients;
#[cfg(any(test, feature = "test-support"))]
pub use timer::ManualTimer;

pub(crate) use runner::{error_chain, one_line};

#[cfg(test)]
mod tests;
