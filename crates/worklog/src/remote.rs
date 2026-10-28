//! Remote work-report ingestion over ssh (spec 05 §5).
//!
//! The remote side is reached through [`crate::Shell`]: one method that runs a
//! command on the host and returns what it printed. [`SshShell`] is the real
//! implementation (the system `ssh` binary with `-o BatchMode=yes
//! -o ConnectTimeout=10` and the `ssh_args` of the `[[worklog.remote]]`
//! entry); tests use a fake.
//!
//! Remote failures never kill a run (spec 05 §5): they are logged with
//! `tracing` and returned in the summary so the app can show them in its
//! status bar, while the files that did work keep their new cursors. A listing
//! that cannot be read is such a failure too — the whole run is a remote
//! operation, nothing remote is fatal.

use std::collections::HashSet;

use autosched_core::worklog::WorkEvent;
use autosched_db::settings::RemoteMachine;
use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;

use crate::cursor::{self, FileMeta};
use crate::error::Result;
use crate::jsonl;
use crate::shell::{RemoteFailure, Shell, shell_path};

/// What one remote ingestion run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteIngestSummary {
    /// `[[worklog.remote]]` name this run came from.
    pub name: String,
    /// `ingest_cursor.source` of the machine (`remote:<name>`).
    pub source: String,
    /// Files that had new bytes.
    pub files: usize,
    /// Bytes consumed.
    pub bytes: u64,
    /// Complete lines read, valid or not.
    pub lines: usize,
    /// Lines that were not valid events.
    pub invalid: usize,
    /// Events handed to the repository.
    pub events: usize,
    /// Rows written: new events plus the ones whose confidence was upgraded.
    pub written: usize,
    /// Commands that failed, in order.
    pub failures: Vec<RemoteFailure>,
}

/// Ingest the work reports of one `[[worklog.remote]]` entry (spec 05 §5).
///
/// `shell` carries the transport: build it with [`SshShell::for_remote`] in
/// production (that is where the entry's `ssh` and `ssh_args` are used) or with
/// a fake in tests. This function only needs the entry's `name` (the
/// `remote:<name>` cursor and the status text) and `path` (the remote root).
///
/// Lists the `*.jsonl` files of `remote.path` with `find`, then reads the bytes
/// past each file's cursor with `tail`. Failures (unreachable host, failed
/// command, unreadable listing) are logged and returned in
/// [`RemoteIngestSummary::failures`]; only local problems (the database, the
/// cursor) return `Err`.
pub async fn ingest_remote(
    db: &DatabaseConnection,
    shell: &dyn Shell,
    remote: &RemoteMachine,
    now: DateTime<Utc>,
) -> Result<RemoteIngestSummary> {
    let source = remote_source(&remote.name);
    let mut summary = RemoteIngestSummary {
        name: remote.name.clone(),
        source: source.clone(),
        ..RemoteIngestSummary::default()
    };

    let (mut position, updated_at) = cursor::load(db, &source).await?;
    let cursor_at = updated_at.unwrap_or(now);

    let listing = listing_command(&remote.path);
    let files = match shell
        .run(&listing)
        .await
        .and_then(|output| output.ok(&listing))
        .and_then(|output| parse_listing(&listing, &output.stdout))
    {
        Ok(files) => files,
        Err(failure) => {
            record(&mut summary, &remote.name, failure);
            return Ok(summary);
        }
    };

    let mut events: Vec<WorkEvent> = Vec::new();
    for meta in files {
        let start = cursor::start_offset(&meta, position.get(&meta.rel), cursor_at);
        if start >= meta.size {
            continue;
        }
        let command = tail_command(&remote.path, &meta.rel, start);
        let stdout = match shell
            .run(&command)
            .await
            .and_then(|output| output.ok(&command))
        {
            Ok(output) => output.stdout,
            Err(failure) => {
                record(&mut summary, &remote.name, failure);
                continue;
            }
        };
        let chunk = jsonl::parse_chunk(&meta.rel, start, &stdout);
        if chunk.is_empty() {
            continue;
        }

        position.set(&meta.rel, start + chunk.consumed);
        summary.files += 1;
        summary.bytes += chunk.consumed;
        summary.lines += chunk.events.len() + chunk.invalid.len();
        summary.invalid += chunk.invalid.len();
        events.extend(chunk.events);
    }

    summary.events = events.len();
    if !events.is_empty() {
        summary.written = autosched_db::repo::worklog::insert_events(db, &events).await?;
    }
    if summary.files > 0 {
        cursor::save(db, &source, &position, now).await?;
    }
    Ok(summary)
}

/// `ingest_cursor.source` of a `[[worklog.remote]]` entry (spec 05 §5):
/// `remote:<name>`. Built here so the cursor a machine is ingested under and the
/// cursor a re-import resets are the same string.
pub fn remote_source(name: &str) -> String {
    format!("remote:{name}")
}

/// The command that lists the work-report files of a remote root.
///
/// `find -printf` prints one `relpath<TAB>size<TAB>mtime` line per file.
///
/// A root that does not exist yet lists nothing: the plugin creates it with
/// its first report (spec 05 §1), so a machine that has not reported is
/// "nothing to ingest yet", exactly as on this machine.
pub fn listing_command(root: &str) -> String {
    let root = shell_path(root);
    format!(
        "if [ -d {root} ]; then cd {root} && find . -name '*.jsonl' -printf '%P\\t%s\\t%T@\\n'; fi"
    )
}

/// The command that reads a remote file from a byte offset (spec 05 §5).
pub fn tail_command(root: &str, rel: &str, offset: u64) -> String {
    // `tail -c +N` is 1-based: byte `offset + 1` is the first unread one.
    format!(
        "tail -c +{} {}",
        offset + 1,
        shell_path(&format!("{root}/{rel}"))
    )
}

/// The work-report files of `root` on the machine behind `shell`, as
/// `(relative path, size)` — what the Settings window's Test button checks
/// (`docs/spec/12-application.md` §2, "Test per remote (ssh listing)").
pub async fn list_reports(
    shell: &dyn Shell,
    root: &str,
) -> std::result::Result<Vec<(String, u64)>, RemoteFailure> {
    let command = listing_command(root);
    let output = shell.run(&command).await?;
    let output = output.ok(&command)?;
    let files = parse_listing(&command, &output.stdout)?;
    Ok(files
        .into_iter()
        .map(|file| (file.rel, file.size))
        .collect())
}

/// Every session the `*.jsonl` files of a remote root cover (spec 05 §4,
/// re-import: the scope of [`crate::forget_reports`] on that machine).
///
/// Reads the tree the way ingestion does — one listing, then one `tail -c +1`
/// per file — so a machine with a year of history is never buffered at once.
/// Any failed command is a [`RemoteFailure`] and no session set comes back: an
/// incomplete scope would *delete* the events of the sessions it could not read,
/// which is worse than leaving the machine's reports as they are.
pub async fn remote_covered_sessions(
    shell: &dyn Shell,
    root: &str,
) -> std::result::Result<HashSet<String>, RemoteFailure> {
    let listing = listing_command(root);
    let output = shell.run(&listing).await?;
    let output = output.ok(&listing)?;
    let files = parse_listing(&listing, &output.stdout)?;

    let mut sessions = HashSet::new();
    for meta in files {
        let command = tail_command(root, &meta.rel, 0);
        let output = shell.run(&command).await?;
        let output = output.ok(&command)?;
        for event in jsonl::parse_chunk(&meta.rel, 0, &output.stdout).events {
            sessions.insert(event.session_id);
        }
    }
    Ok(sessions)
}

/// Parse the output of [`listing_command`]. A listing that cannot be read is a
/// remote failure like any other (spec 05 §5: logged, surfaced, never fatal).
fn parse_listing(
    command: &str,
    stdout: &[u8],
) -> std::result::Result<Vec<FileMeta>, RemoteFailure> {
    let invalid = |message: String| RemoteFailure::new(command.to_owned(), message);
    let text = std::str::from_utf8(stdout)
        .map_err(|error| invalid(format!("listing is not UTF-8: {error}")))?;

    let mut files = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let mut fields = line.split('\t');
        let (Some(rel), Some(size), Some(mtime)) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(invalid(format!("unexpected listing line {line:?}")));
        };
        let size: u64 = size
            .parse()
            .map_err(|error| invalid(format!("invalid size {size:?} in {line:?}: {error}")))?;
        let mtime: f64 = mtime
            .parse()
            .map_err(|error| invalid(format!("invalid mtime {mtime:?} in {line:?}: {error}")))?;
        let seconds = mtime.trunc();
        let mtime = DateTime::from_timestamp(seconds as i64, ((mtime - seconds) * 1e9) as u32)
            .ok_or_else(|| invalid(format!("mtime {mtime:?} is out of range")))?;
        files.push(FileMeta {
            rel: rel.to_owned(),
            size,
            mtime,
        });
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(files)
}

/// Record a failed command: logged immediately (spec 05 §5) and returned in
/// the summary for the status bar.
fn record(summary: &mut RemoteIngestSummary, remote: &str, failure: RemoteFailure) {
    tracing::warn!(remote = %remote, failure = %failure, "remote work-report ingestion failed");
    summary.failures.push(failure);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_root_that_does_not_exist_yet_lists_nothing() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not-yet");
        let files = runtime
            .block_on(list_reports(
                &crate::shell::LocalShell::new(),
                missing.to_str().unwrap(),
            ))
            .unwrap();
        assert!(files.is_empty());
    }

    #[test]
    fn listing_command_matches_the_spec() {
        assert_eq!(
            listing_command("/home/remys/.local/share/autosched/work-reports/zbook"),
            "if [ -d '/home/remys/.local/share/autosched/work-reports/zbook' ]; then \
             cd '/home/remys/.local/share/autosched/work-reports/zbook' && \
             find . -name '*.jsonl' -printf '%P\\t%s\\t%T@\\n'; fi"
        );
    }

    #[test]
    fn a_tilde_path_is_expanded_by_the_remote_shell() {
        assert_eq!(
            listing_command("~/.local/share/autosched/work-reports/zbook"),
            "if [ -d \"$HOME\"/'.local/share/autosched/work-reports/zbook' ]; then \
             cd \"$HOME\"/'.local/share/autosched/work-reports/zbook' && \
             find . -name '*.jsonl' -printf '%P\\t%s\\t%T@\\n'; fi"
        );
    }

    #[test]
    fn tail_command_is_one_based() {
        assert_eq!(
            tail_command(
                "~/.local/share/autosched/work-reports",
                "backfill/a.jsonl",
                0
            ),
            "tail -c +1 \"$HOME\"/'.local/share/autosched/work-reports/backfill/a.jsonl'"
        );
        assert_eq!(
            tail_command("/root", "live/a.jsonl", 4095),
            "tail -c +4096 '/root/live/a.jsonl'"
        );
    }

    #[test]
    fn listing_parses_find_output() {
        let stdout = b"live/2026-10-27.jsonl\t1234\t1761564000.5\n\
                       backfill/2026-10-22.jsonl\t99\t1761560000\n";
        let files = parse_listing("find", stdout).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].rel, "backfill/2026-10-22.jsonl");
        assert_eq!(files[0].size, 99);
        assert_eq!(
            files[1].mtime,
            DateTime::from_timestamp(1761564000, 500_000_000).unwrap()
        );
    }

    #[test]
    fn malformed_listing_is_a_remote_failure() {
        let error = parse_listing("find", b"live/a.jsonl\n").unwrap_err();
        assert_eq!(error.command, "find");
        assert!(error.message.contains("unexpected listing line"));
        let error = parse_listing("find", b"a.jsonl\tnot-a-size\t1.0\n").unwrap_err();
        assert!(error.message.contains("invalid size"));
    }
}
