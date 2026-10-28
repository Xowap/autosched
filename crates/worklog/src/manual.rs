//! The application's **Start working** / **Stop working** commands
//! (`docs/spec/08-ui.md` §Quick actions): they append a `manual` marker
//! (confidence 1.0) or an `end` event to this machine's own live report file,
//! in the very contract the OpenCode plugin writes (spec 05 §1) — there is no
//! second format and no second pipeline. The ordinary ingestion picks the lines
//! up from the file's cursor and [`autosched_core::worklog::derive_intervals`]
//! turns the marker/`end` pair into the interval the user declared.
//!
//! What this module owns is the *file*: the event ids of the contract
//! (`sha1(session_id|message_id|kind|ticket|role)`), the `live/<day>.jsonl`
//! path of spec 05 §1 and the append. Digits of an id, a day and a machine are
//! the caller's: a manual event carries no OpenCode session, so the session id
//! is the contract's own [`MANUAL_SESSION`].

use std::path::{Path, PathBuf};

use autosched_core::worklog::{
    EventKind, MANUAL_SESSION, MarkerSource, WORK_EVENT_VERSION, WorkEvent,
};
use chrono::{DateTime, SecondsFormat, Utc};
use sha1::{Digest as _, Sha1};

use crate::error::{Error, Result};

/// Where a manual event is written under the machine directory: `live/`, like
/// every event the plugin captures while the user works (spec 05 §1).
const LIVE: &str = "live";

/// One **Start working** / **Stop working** event, ready to be appended.
///
/// The identity of a manual event is its instant and its ticket, so the same
/// append is idempotent: re-reading the file (ingestion, or a history import
/// that regenerates it) produces the same id and the repository keeps one row
/// (spec 05 §5).
#[derive(Debug, Clone, PartialEq)]
pub struct ManualEvent {
    /// The event line of the contract.
    event: WorkEvent,
}

impl ManualEvent {
    /// **Start working** on `ticket` at `ts` on `machine` (spec 08 §Quick
    /// actions): a `manual` marker at confidence 1.0.
    pub fn start(machine: &str, ticket: &str, ts: DateTime<Utc>) -> Self {
        Self::build(machine, ts, Some(ticket))
    }

    /// **Stop working** at `ts` on `machine`: the `end` event that closes the
    /// open span of the machine's manual session.
    pub fn stop(machine: &str, ts: DateTime<Utc>) -> Self {
        Self::build(machine, ts, None)
    }

    /// The event as the contract carries it.
    pub fn event(&self) -> &WorkEvent {
        &self.event
    }

    /// The machine the event declares itself from.
    pub fn machine(&self) -> &str {
        &self.event.machine
    }

    /// The ticket a Start names; `None` for a Stop.
    pub fn ticket(&self) -> Option<&str> {
        self.event.ticket.as_deref()
    }

    /// The instant of the event.
    pub fn ts(&self) -> DateTime<Utc> {
        self.event.ts
    }

    /// The JSONL line of the event, `\n` terminated (spec 05 §1).
    pub fn line(&self) -> Result<String> {
        let mut line = serde_json::to_string(&self.event).map_err(|error| Error::Manual {
            message: format!("could not serialize the event: {error}"),
        })?;
        line.push('\n');
        Ok(line)
    }

    /// Append the event to this machine's own live report file and hand back
    /// the file it went to.
    ///
    /// `machine_dir` is the machine's report directory
    /// ([`crate::work_reports_root`], spec 05 §1); the directories are created
    /// when missing, like the plugin does. A local write: a remote machine's
    /// reports are never written from here.
    pub async fn append(&self, machine_dir: &Path) -> Result<PathBuf> {
        let path = event_path(machine_dir, self.event.ts);
        let line = self.line()?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|source| Error::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
            .map_err(|source| Error::Io {
                path: path.clone(),
                source,
            })?;
        tokio::io::AsyncWriteExt::write_all(&mut file, line.as_bytes())
            .await
            .map_err(|source| Error::Io {
                path: path.clone(),
                source,
            })?;
        Ok(path)
    }

    /// Build the event of one command.
    ///
    /// The contract's `message_id` is the event's own instant: every manual
    /// event is its own "message", so two Starts never join one batch of the
    /// interval rules (spec 05 §6) and a repeated command is the same event
    /// again (same id, one stored row).
    fn build(machine: &str, ts: DateTime<Utc>, ticket: Option<&str>) -> Self {
        let kind = if ticket.is_some() { "marker" } else { "end" };
        let message_id = ts.to_rfc3339_opts(SecondsFormat::Millis, true);
        let id = event_id(MANUAL_SESSION, &message_id, kind, ticket.unwrap_or(""), "");

        Self {
            event: WorkEvent {
                v: WORK_EVENT_VERSION,
                id,
                kind: if ticket.is_some() {
                    EventKind::Marker
                } else {
                    EventKind::End
                },
                ts,
                machine: machine.to_owned(),
                session_id: MANUAL_SESSION.to_owned(),
                parent_session_id: None,
                // A manual event ran in no OpenCode session, so it has no
                // session directory — which also keeps it out of rule 0's
                // excluded trees: the user's own declaration is never dropped
                // because of where a session happened to run.
                directory: None,
                role: None,
                // An `end` names no message (spec 05 §1), and `serde` leaves the
                // field out entirely then.
                message_id: ticket.map(|_| message_id),
                ticket: ticket.map(str::to_owned),
                source: ticket.map(|_| MarkerSource::Manual),
                confidence: ticket.map(|_| 1.0),
                evidence: ticket.map(|_| MANUAL_EVIDENCE.to_owned()),
            },
        }
    }
}

/// The evidence excerpt a manual marker carries (spec 05 §1: every marker has
/// one) — what the Work log shows as the reason the work started.
const MANUAL_EVIDENCE: &str = "marked as working from Autosched";

/// `id = sha1(session_id|message_id|kind|ticket|role)` (spec 05 §1), the same
/// identity the TypeScript plugin computes — a manual event must dedupe against
/// a re-read of its own file exactly like a captured one.
fn event_id(session: &str, message: &str, kind: &str, ticket: &str, role: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("{session}|{message}|{kind}|{ticket}|{role}").as_bytes());
    format!("{:x}", hasher.finalize())
}

/// `live/<YYYY-MM-DD>.jsonl` of the UTC day `ts` falls in (spec 05 §1).
pub fn event_path(machine_dir: &Path, ts: DateTime<Utc>) -> PathBuf {
    machine_dir.join(LIVE).join(format!(
        "{}.jsonl",
        ts.format("%Y-%m-%d")
    ))
}

/// Whether `machine_dir` holds anything yet.
///
/// The Work reports settings show and the commands say where the reports go; a
/// machine that never produced one has no directory at all (spec 05 §1: the
/// plugin creates it), which is "nothing yet", not an error.
pub fn reports_exist(machine_dir: &Path) -> bool {
    machine_dir.is_dir()
}

/// What one manual command wrote, for the notification the pages show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualWrite {
    /// The file the event was appended to.
    pub path: PathBuf,
    /// The instants of the event.
    pub ts: DateTime<Utc>,
}

impl ManualEvent {
    /// Append the event and report what was written.
    pub async fn write(&self, machine_dir: &Path) -> Result<ManualWrite> {
        Ok(ManualWrite {
            path: self.append(machine_dir).await?,
            ts: self.event.ts,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use chrono::TimeZone as _;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn at(y: i32, mo: u32, d: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, 0, 0).single().unwrap()
    }

    #[test]
    fn a_start_is_a_manual_marker_at_confidence_one() {
        let start = ManualEvent::start("zbook", "KFF-129", t("2026-10-20T09:12:03.120Z"));
        let event = start.event();

        assert_eq!(event.machine, "zbook");
        assert_eq!(event.session_id, MANUAL_SESSION);
        assert_eq!(event.ticket.as_deref(), Some("KFF-129"));
        assert_eq!(event.source, Some(MarkerSource::Manual));
        assert_eq!(event.confidence, Some(1.0));
        assert_eq!(event.parent_session_id, None);
    }

    #[test]
    fn the_line_is_the_contract_identity_sha1() {
        let start = ManualEvent::start("zbook", "KFF-129", t("2026-10-20T09:12:03.120Z"));
        let event = start.event();

        // `sha1("manual|2026-10-20T09:12:03.120Z|marker|KFF-129|")`, computed
        // the way spec 05 §1 defines it (and the plugin's `events.ts` does).
        let message = "2026-10-20T09:12:03.120Z";
        let mut hasher = Sha1::new();
        hasher.update(format!("manual|{message}|marker|KFF-129|").as_bytes());
        assert_eq!(event.id, format!("{:x}", hasher.finalize()));
        assert_eq!(event.id.len(), 40, "the schema wants a sha1 hex");

        let line = start.line().unwrap();
        assert!(line.ends_with('\n'));
        let parsed = WorkEvent::from_jsonl_line(line.trim_end()).unwrap();
        assert_eq!(&parsed, event);
    }

    /// The line of an `end` carries no ticket, message or role: the JSON Schema
    /// of spec 05 §1 forbids them on that kind, and the TypeScript plugin leaves
    /// them out the same way.
    #[test]
    fn a_stop_is_an_end_event_without_the_marker_fields() {
        let stop = ManualEvent::stop("zbook", t("2026-10-20T10:00:00.000Z"));
        let event = stop.event();

        assert_eq!(event.kind, EventKind::End);
        assert_eq!(event.ticket, None);
        assert_eq!(event.source, None);
        assert_eq!(event.confidence, None);
        assert_eq!(event.message_id, None);
        assert_eq!(event.session_id, MANUAL_SESSION);

        // The line is exactly the contract's shape — the same literal the
        // plugin's schema test validates (`test/manual.test.ts`).
        let line = stop.line().unwrap();
        let value: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "v": 1,
                "id": event.id,
                "kind": "end",
                "ts": "2026-10-20T10:00:00.000Z",
                "machine": "zbook",
                "session_id": "manual",
                "parent_session_id": null,
                "directory": null,
            })
        );
        assert_eq!(
            WorkEvent::from_jsonl_line(line.trim_end()).unwrap(),
            *event
        );
    }

    /// A Start is the marker shape of the schema, with the manual provenance
    /// and the evidence every marker carries.
    #[test]
    fn a_start_line_is_a_marker_with_evidence() {
        let start = ManualEvent::start("zbook", "KFF-129", t("2026-10-20T09:12:03.120Z"));
        let line = start.line().unwrap();
        let value: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();

        assert_eq!(value["kind"], "marker");
        assert_eq!(value["source"], "manual");
        assert_eq!(value["confidence"], 1.0);
        assert_eq!(value["ticket"], "KFF-129");
        assert_eq!(value["message_id"], "2026-10-20T09:12:03.120Z");
        assert!(
            value["evidence"].as_str().is_some_and(|text| !text.is_empty()),
            "{value}"
        );
    }

    /// Two Stops are two events: the id of a manual event carries its instant,
    /// so a later Stop is never mistaken for an earlier one.
    #[test]
    fn two_stops_have_different_ids() {
        let first = ManualEvent::stop("zbook", at(2026, 10, 20, 9));
        let second = ManualEvent::stop("zbook", at(2026, 10, 20, 17));
        assert_ne!(first.event().id, second.event().id);
    }

    #[test]
    fn the_path_is_the_utc_day_of_the_event() {
        assert_eq!(
            event_path(Path::new("/data/work-reports/zbook"), at(2026, 10, 20, 23)),
            PathBuf::from("/data/work-reports/zbook/live/2026-10-20.jsonl")
        );
    }

    /// The event lands in this machine's own file, and re-appending the same
    /// command writes the same line (the repository dedupes on the id).
    #[tokio::test]
    async fn a_manual_event_is_appended_to_the_live_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let machine_dir = dir.path().join("zbook");

        let start = ManualEvent::start("zbook", "KFF-129", at(2026, 10, 20, 9));
        let write = start.write(&machine_dir).await.unwrap();
        assert_eq!(
            write.path,
            machine_dir.join("live/2026-10-20.jsonl"),
            "the directories are created for the first event"
        );

        let stop = ManualEvent::stop("zbook", at(2026, 10, 20, 11));
        stop.write(&machine_dir).await.unwrap();

        let lines: Vec<String> = tokio::fs::read_to_string(&write.path)
            .await
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(lines.len(), 2, "one line per command");
        let events: Vec<WorkEvent> = lines
            .iter()
            .map(|line| WorkEvent::from_jsonl_line(line).unwrap())
            .collect();
        assert_eq!(events[0], *start.event());
        assert_eq!(events[1], *stop.event());
        assert!(!reports_exist(&dir.path().join("other")), "another machine");
        assert!(reports_exist(&machine_dir));
    }
}
