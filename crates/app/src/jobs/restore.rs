//! Finishing a restore: the half of **Restore…** that the *next* start does
//! (`docs/spec/07-replication.md` §Restore, `docs/spec/12-application.md` §2).
//!
//! The Backup section's **Restore…** downloads a generation and stages it
//! beside the database in use (`autosched_replicate::stage_restore`), then asks
//! the process to reopen. The swap happens here, called by the composition root
//! **before** the database is opened: the staged file takes the place of the
//! one in use, with its WAL (a database and its WAL files are one database, and
//! the replaced file's WAL is derived from its path), and the run is recorded
//! in the database it produced — the one this process is about to read, which is
//! where Activity shows it (spec 12 §3).

use std::path::Path;

use anyhow::{Context as _, Result};
use autosched_db::repo;
use autosched_replicate::RestoreReport;

use crate::jobs::{JobId, Trigger};

/// Apply the staged restore of `database_path`, when one is waiting, and record
/// it in the restored database.
///
/// `Ok(None)` when the database is not the result of a restore. A marker with
/// neither the file it staged nor a database to open is an error: there is
/// nothing to start on, and pretending the restore never happened would hide it
/// (spec 12 §4).
pub async fn finish_pending_restore(database_path: &Path) -> Result<Option<RestoreReport>> {
    let Some(pending) = autosched_replicate::apply_pending(database_path)
        .await
        .with_context(|| format!("applying the restore of {}", database_path.display()))?
    else {
        return Ok(None);
    };

    record(database_path, &pending).await?;
    Ok(Some(pending.report()))
}

/// Write the restore into the database it produced, where the app that reopens
/// on it reads Activity (`docs/spec/12-application.md` §3).
///
/// The instants are the ones of the run that downloaded the generation
/// ([`autosched_replicate::PendingRestore`]): the restore was *that* run, done
/// in two halves, and Activity shows when it happened — not when this process
/// happened to start.
async fn record(database_path: &Path, pending: &autosched_replicate::PendingRestore) -> Result<()> {
    let database = autosched_db::connect(database_path)
        .await
        .with_context(|| format!("opening {} to record the restore", database_path.display()))?;
    let summary = serde_json::json!({
        "text": restored_text(&pending.generation, database_path),
        "generation": pending.generation,
        "wal_objects": pending.wal_objects,
    })
    .to_string();
    let run = repo::jobs::start(
        &database,
        &JobId::Restore.key(),
        Trigger::Manual.key(),
        pending.started_at,
    )
    .await
    .context("recording the start of the restore")?;
    repo::jobs::finish_ok(&database, run, pending.finished_at, Some(&summary))
        .await
        .context("recording the outcome of the restore")?;
    Ok(())
}

/// The line Activity shows for a restore (`docs/spec/12-application.md` §3):
/// the generation, and the database it was restored into.
///
/// The runner's own run and the one recorded here are the same restore, so they
/// say it the same way.
pub(crate) fn restored_text(generation: &str, path: &Path) -> String {
    format!("restored generation {generation} into {}", path.display())
}
