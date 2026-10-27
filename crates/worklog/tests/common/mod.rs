//! Shared helpers for the `autosched-worklog` integration tests.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use autosched_db::row::IssueRow;
use autosched_db::testing;
use autosched_worklog::{Error, RemoteShell, ShellFuture};
use chrono::{DateTime, Duration, Utc};
use sea_orm::DatabaseConnection;

/// An RFC3339 instant, in UTC.
pub fn at(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .expect("test timestamp")
        .with_timezone(&Utc)
}

/// An instant that is certainly after the mtime of every file a test writes.
///
/// Cursors are stamped with it, so a backfill file written by the test is only
/// "regenerated" when the test says so.
pub fn now() -> DateTime<Utc> {
    Utc::now() + Duration::hours(1)
}

/// A migrated in-memory database.
pub async fn memory_db() -> DatabaseConnection {
    testing::memory_db().await
}

/// A minimal cached issue row with `identifier` (the `known_tickets` input of
/// spec 05 §6 rule 1).
pub fn issue(identifier: &str) -> IssueRow {
    IssueRow {
        id: format!("uuid-{identifier}"),
        identifier: identifier.to_owned(),
        title: format!("Issue {identifier}"),
        description: None,
        url: format!("https://linear.app/acme/issue/{identifier}"),
        team_key: identifier
            .split('-')
            .next()
            .unwrap_or(identifier)
            .to_owned(),
        project_name: None,
        state_name: "Todo".to_owned(),
        state_type: "unstarted".to_owned(),
        priority: 3,
        linear_estimate: None,
        due_date: None,
        labels_json: "[]".to_owned(),
        parent_id: None,
        sort_order: 1.0,
        sub_issue_sort_order: None,
        creator_id: Some("user-me".to_owned()),
        assignee_id: Some("user-me".to_owned()),
        created_at: at("2026-01-01T00:00:00Z"),
        updated_at: at("2026-01-01T00:00:00Z"),
        started_at: None,
        completed_at: None,
        canceled_at: None,
        archived_at: None,
        is_mine: true,
        raw_json: "{}".to_owned(),
        synced_at: at("2026-01-01T00:00:00Z"),
    }
}

/// Write `contents` to `path`, with an explicit mtime.
pub fn write_file(path: &Path, contents: &str, mtime: DateTime<Utc>) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create fixture directory");
    }
    std::fs::write(path, contents).expect("write fixture file");
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open fixture file");
    let mtime: std::time::SystemTime = mtime.into();
    file.set_modified(mtime).expect("set fixture mtime");
}

/// Append `contents` to `path`, leaving its mtime alone.
pub fn append_file(path: &Path, contents: &str) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open fixture file");
    file.write_all(contents.as_bytes()).expect("append");
}

/// One JSONL `activity` line (spec 05 §1).
pub fn activity(id: &str, session: &str, ts: &str, role: &str, message: &str) -> String {
    format!(
        r#"{{"v":1,"id":"{id}","ts":"{ts}","machine":"zbook","session_id":"{session}","parent_session_id":null,"directory":"/home/remys/dev/foo","kind":"activity","role":"{role}","message_id":"{message}"}}"#
    )
}

/// One JSONL `marker` line (spec 05 §1).
pub fn marker(
    id: &str,
    session: &str,
    ts: &str,
    ticket: &str,
    source: &str,
    confidence: f64,
    message: &str,
) -> String {
    format!(
        r#"{{"v":1,"id":"{id}","ts":"{ts}","machine":"zbook","session_id":"{session}","parent_session_id":null,"directory":"/home/remys/dev/foo","kind":"marker","ticket":"{ticket}","source":"{source}","confidence":{confidence},"evidence":"excerpt","message_id":"{message}"}}"#
    )
}

/// One JSONL `end` line (spec 05 §1).
pub fn end(id: &str, session: &str, ts: &str) -> String {
    format!(
        r#"{{"v":1,"id":"{id}","ts":"{ts}","machine":"zbook","session_id":"{session}","parent_session_id":null,"kind":"end"}}"#
    )
}

/// `lines` joined into a JSONL file body.
pub fn jsonl(lines: &[String]) -> String {
    let mut body = lines.join("\n");
    body.push('\n');
    body
}

/// One file of the fake remote tree: its bytes and its mtime.
type FakeFile = (Vec<u8>, DateTime<Utc>);

/// An in-memory stand-in for a remote host (spec 05 §5).
///
/// It answers the two commands ingestion builds — the `find` listing and the
/// `tail -c +N` reads — from the files it holds, so the tests exercise the real
/// command strings, the real offsets and the real parsing without any ssh.
#[derive(Debug, Default)]
pub struct FakeShell {
    root: String,
    files: Mutex<BTreeMap<String, FakeFile>>,
    /// Command substring → error message, checked before answering.
    failures: Mutex<Vec<(String, String)>>,
    commands: Mutex<Vec<String>>,
}

impl FakeShell {
    /// A shell whose remote root is `root`.
    pub fn new(root: &str) -> Self {
        Self {
            root: root.to_owned(),
            ..Self::default()
        }
    }

    /// Add (or replace) a file of the remote tree.
    pub fn with_file(self, rel: &str, contents: &str, mtime: DateTime<Utc>) -> Self {
        self.write(rel, contents, mtime);
        self
    }

    /// Add or replace a file after construction.
    pub fn write(&self, rel: &str, contents: &str, mtime: DateTime<Utc>) {
        self.files
            .lock()
            .expect("fake shell files")
            .insert(rel.to_owned(), (contents.as_bytes().to_vec(), mtime));
    }

    /// Append to a file, keeping its mtime.
    pub fn append(&self, rel: &str, contents: &str) {
        let mut files = self.files.lock().expect("fake shell files");
        let entry = files.get_mut(rel).expect("file was written first");
        entry.0.extend_from_slice(contents.as_bytes());
    }

    /// Make every command containing `matcher` fail with `message`.
    pub fn failing(self, matcher: &str, message: &str) -> Self {
        self.failures
            .lock()
            .expect("fake shell failures")
            .push((matcher.to_owned(), message.to_owned()));
        self
    }

    /// Every command the shell was asked to run, in order.
    pub fn commands(&self) -> Vec<String> {
        self.commands.lock().expect("fake shell commands").clone()
    }

    fn respond(&self, command: &str) -> Result<Vec<u8>, Error> {
        self.commands
            .lock()
            .expect("fake shell commands")
            .push(command.to_owned());

        if let Some((_, message)) = self
            .failures
            .lock()
            .expect("fake shell failures")
            .iter()
            .find(|(matcher, _)| command.contains(matcher.as_str()))
            .cloned()
        {
            return Err(Error::Remote {
                command: command.to_owned(),
                message,
            });
        }

        if command.starts_with("cd ") && command.contains("find .") {
            return Ok(self.listing());
        }
        if let Some(rest) = command.strip_prefix("tail -c +") {
            return self.tail(command, rest);
        }
        Err(Error::Remote {
            command: command.to_owned(),
            message: "unexpected command".to_owned(),
        })
    }

    /// `%P<TAB>%s<TAB>%T@` lines, like the `find` of spec 05 §5.
    fn listing(&self) -> Vec<u8> {
        let files = self.files.lock().expect("fake shell files");
        let mut lines: Vec<String> = files
            .iter()
            .map(|(rel, (content, mtime))| {
                format!(
                    "{rel}\t{}\t{}.{:09}",
                    content.len(),
                    mtime.timestamp(),
                    mtime.timestamp_subsec_nanos()
                )
            })
            .collect();
        lines.sort();
        let mut out = lines.join("\n").into_bytes();
        if !out.is_empty() {
            out.push(b'\n');
        }
        out
    }

    /// `tail -c +N 'path'` over the fake tree. `N` is 1-based.
    fn tail(&self, command: &str, rest: &str) -> Result<Vec<u8>, Error> {
        let (count, path) = rest.split_once(' ').ok_or_else(|| Error::Remote {
            command: command.to_owned(),
            message: "malformed tail".to_owned(),
        })?;
        let count: usize = count.parse().map_err(|_| Error::Remote {
            command: command.to_owned(),
            message: format!("malformed byte count {count:?}"),
        })?;
        let path = unquote(path);
        let rel = path
            .strip_prefix(&format!("{}/", self.root))
            .ok_or_else(|| Error::Remote {
                command: command.to_owned(),
                message: format!("{path} is outside the remote root"),
            })?;
        let files = self.files.lock().expect("fake shell files");
        let (content, _) = files.get(rel).ok_or_else(|| Error::Remote {
            command: command.to_owned(),
            message: format!("{rel}: no such file"),
        })?;
        let from = count.saturating_sub(1).min(content.len());
        Ok(content[from..].to_vec())
    }
}

impl RemoteShell for FakeShell {
    fn run(&self, command: &str) -> ShellFuture<'_> {
        let result = self.respond(command);
        Box::pin(async move { result })
    }
}

/// Undo the single-quoting of [`autosched_worklog`]'s remote commands.
fn unquote(value: &str) -> String {
    value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .unwrap_or(value)
        .replace(r"'\''", "'")
}
