//! Work-interval derivation from OpenCode work-report events.
//!
//! Pure implementation of the interval rules in `docs/spec/05-work-reports.md`
//! §1 (the JSONL event contract) and §6 (interval derivation, merging and
//! attribution). No IO, no async, no `Utc::now()`: everything is a function of
//! its inputs.
//!
//! The pipeline is:
//!
//! 1. Parse JSONL lines into [`WorkEvent`] (see [`WorkEvent::from_jsonl_line`]).
//! 2. [`derive_intervals`] turns events into per-(session, ticket)
//!    [`WorkInterval`]s using [`IntervalParams`].
//! 3. [`merge_by_ticket`] unions overlapping/adjacent intervals per ticket
//!    across sessions and machines.
//! 4. [`worked_hours`] reports hours per ticket under [`Attribution::Full`] or
//!    [`Attribution::Split`].
//! 5. [`format_report_line`] renders the human report line of the spec header.
//! 6. [`marker_report`] says what the rules did with every marker — the
//!    accepted ones and the ignored ones, with the reason — which is what the
//!    Work log explains (`docs/spec/14-work-log.md` §Ticket detail).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::util::hours;

/// Version carried by every event line; the spec contract is `v: 1`.
pub const WORK_EVENT_VERSION: u32 = 1;

/// `kind` discriminator of a [`WorkEvent`] (spec 05 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// One per user message and one per assistant message.
    Activity,
    /// Work on `ticket` starts in this session at `ts`.
    Marker,
    /// Explicit end of work in a session (session archived/deleted).
    End,
}

/// Role of an [`EventKind::Activity`] event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Human prompt.
    User,
    /// Assistant reply (or tool turn).
    Assistant,
}

/// How a [`EventKind::Marker`] was detected (spec 05 §2 signal table).
///
/// Unknown values deserialize to [`MarkerSource::Unknown`] so a newer plugin
/// emitting a new signal source never breaks ingestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerSource {
    /// A Linear tool call mentioning the ticket (confidence 0.9).
    LinearTool,
    /// Ticket near an intent word, or ≤ 80 chars with a single ticket (0.8).
    UserIntent,
    /// A `linear.app/<ws>/issue/<KEY-N>` URL in user text (0.8).
    LinearUrl,
    /// A feature skill activated with a ticket in the user text (0.9).
    Skill,
    /// A shell tool creating/switching to a branch containing the ticket (0.85).
    GitBranch,
    /// An assistant `git commit` message containing the ticket (0.7).
    Commit,
    /// Any other ticket in user text (0.4).
    UserMention,
    /// The user declared the work himself from the application's
    /// **Start working** command (confidence 1.0, spec 08 §Quick actions).
    /// Written by the app itself into this machine's live report file, so the
    /// ordinary ingestion derives the interval; no detector rule produces it.
    Manual,
    /// A source value this build does not know about.
    #[serde(other)]
    Unknown,
}

/// Session id the application's **Start working** / **Stop working** commands
/// write to (spec 08 §Quick actions).
///
/// A manual session is not an OpenCode session: it holds one manual marker per
/// Start and one `end` per Stop, which is what [`derive_intervals`] turns into
/// the explicit span the user declared.
pub const MANUAL_SESSION: &str = "manual";

impl MarkerSource {
    /// The name the detector writes it under (spec 05 §1): `linear_tool`,
    /// `user_intent`, … The UI shows this name, so a user can match a signal
    /// against the rules of spec 05 §2.
    ///
    /// It is the serde name of the enum by hand, and the test below holds the
    /// two together.
    pub fn wire_name(self) -> &'static str {
        match self {
            MarkerSource::LinearTool => "linear_tool",
            MarkerSource::UserIntent => "user_intent",
            MarkerSource::LinearUrl => "linear_url",
            MarkerSource::Skill => "skill",
            MarkerSource::GitBranch => "git_branch",
            MarkerSource::Commit => "commit",
            MarkerSource::UserMention => "user_mention",
            MarkerSource::Manual => "manual",
            MarkerSource::Unknown => "unknown",
        }
    }
}

/// A single JSONL work-report event (spec 05 §1).
///
/// Fields that are only meaningful for one `kind` are optional here; input is
/// tolerant to missing optional fields and to unknown extra fields (serde
/// ignores the latter), which keeps ingestion forward-compatible. The ones a
/// kind must not carry (an `end` names no ticket, message or role) are *left
/// out* of the line rather than written as `null`, which is what the JSON
/// Schema of spec 05 §1 says and what the TypeScript plugin writes; writing
/// such a line is how the application records its own manual work
/// (`autosched_worklog::ManualEvent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkEvent {
    /// Contract version (`1`).
    pub v: u32,
    /// `<sha1 hex>` identity used for dedupe (`<machine>:<id>`).
    pub id: String,
    /// Event kind discriminator.
    pub kind: EventKind,
    /// Event timestamp, RFC3339 UTC (`…Z`).
    #[serde(with = "ts_millis")]
    pub ts: DateTime<Utc>,
    /// Machine (`os.hostname()` unless overridden by the plugin option).
    pub machine: String,
    /// OpenCode session id.
    pub session_id: String,
    /// Parent session id when this is a child/sub-session, else `null`.
    #[serde(default)]
    pub parent_session_id: Option<String>,
    /// Working directory of the session; `null` for an event the application
    /// declared itself, which ran in no OpenCode session.
    #[serde(default)]
    pub directory: Option<String>,
    /// `user` / `assistant` for [`EventKind::Activity`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// Message id the event belongs to (activity and marker).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Ticket identifier for [`EventKind::Marker`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    /// Marker source for [`EventKind::Marker`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<MarkerSource>,
    /// Marker confidence for [`EventKind::Marker`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// Short evidence excerpt (≤ 200 chars) for [`EventKind::Marker`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// `ts` on the wire: RFC3339 UTC with millisecond precision, the shape the
/// JSON Schema of spec 05 §1 requires (`…09:12:03.120Z`) and the one the
/// TypeScript plugin writes.
///
/// Reading stays tolerant — a timestamp without milliseconds, or with an
/// offset, is accepted — because ingestion must never reject a line a foreign
/// writer produced; writing is exact, because the application records its own
/// manual events in this format (`autosched_worklog::ManualEvent`).
mod ts_millis {
    use chrono::{DateTime, SecondsFormat, Utc};
    use serde::{Deserialize as _, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(ts: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&ts.to_rfc3339_opts(SecondsFormat::Millis, true))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<DateTime<Utc>, D::Error> {
        let text = String::deserialize(deserializer)?;
        let parsed = DateTime::parse_from_rfc3339(&text).map_err(serde::de::Error::custom)?;
        Ok(parsed.with_timezone(&Utc))
    }
}

impl WorkEvent {
    /// Parse one JSONL line into a [`WorkEvent`], tolerating unknown fields.
    ///
    /// Ingestion counts and skips lines that fail; this helper is the parsing
    /// boundary shared by tests and (later) the worklog crate.
    pub fn from_jsonl_line(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line)
    }
}

/// The derivation tunables of [`derive_intervals`] (spec 05 §6), i.e. what the
/// configuration can set. They hold no ticket set: which tickets count is not a
/// setting but the contents of the `issue` table at the time of the run
/// ([`IntervalParams::new`]).
#[derive(Debug, Clone)]
pub struct IntervalTuning {
    /// Maximum gap between two attributed instants of the same run (default 20m).
    pub idle_gap: Duration,
    /// Padding added after the last instant of a run (default 5m).
    pub trailing_pad: Duration,
    /// Markers below this confidence are ignored (default 0.6).
    pub min_confidence: f64,
    /// Ignore every marker of a message carrying more than this many distinct
    /// confident tickets: such a message lists tickets, it does not start work
    /// on them (default 3).
    pub max_tickets_per_message: usize,
    /// Sessions whose `directory` is one of these or under one of them are
    /// ignored whole (spec 05 §6 rule 0). Paths are compared component-wise,
    /// so a sibling that merely shares a prefix is not excluded, and taken as
    /// given: `~` is expanded by the caller, this pure crate never looks at
    /// the environment. Empty by default; the configuration
    /// (docs/spec/00-overview.md §Configuration) sets it.
    pub exclude_directories: Vec<PathBuf>,
}

impl Default for IntervalTuning {
    fn default() -> Self {
        Self {
            idle_gap: Duration::minutes(20),
            trailing_pad: Duration::minutes(5),
            min_confidence: 0.6,
            max_tickets_per_message: 3,
            exclude_directories: Vec::new(),
        }
    }
}

/// Everything [`derive_intervals`] needs (spec 05 §6): the tunables and the
/// identifiers of the cached issues.
#[derive(Debug, Clone)]
pub struct IntervalParams {
    /// Maximum gap between two attributed instants of the same run.
    pub idle_gap: Duration,
    /// Padding added after the last instant of a run.
    pub trailing_pad: Duration,
    /// Markers below this confidence are ignored.
    pub min_confidence: f64,
    /// Ignore every marker of a message carrying more than this many distinct
    /// confident tickets.
    pub max_tickets_per_message: usize,
    /// Sessions whose `directory` is one of these or under one of them are
    /// ignored whole (spec 05 §6 rule 0).
    pub exclude_directories: Vec<PathBuf>,
    /// Identifiers of the cached issues; markers of unknown tickets are
    /// ignored. Always provided, never optional: an empty set means "no ticket
    /// is known" and drops every marker, it is *not* a wildcard — no silent
    /// fallback.
    pub known_tickets: HashSet<String>,
}

impl IntervalParams {
    /// The parameters of one derivation run: the configured `tuning` plus the
    /// identifiers of the `issue` table (spec 05 §6 rule 1).
    pub fn new(tuning: IntervalTuning, known_tickets: HashSet<String>) -> Self {
        Self {
            idle_gap: tuning.idle_gap,
            trailing_pad: tuning.trailing_pad,
            min_confidence: tuning.min_confidence,
            max_tickets_per_message: tuning.max_tickets_per_message,
            exclude_directories: tuning.exclude_directories,
            known_tickets,
        }
    }
}

/// One derived work interval for a single session and ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkInterval {
    /// Ticket identifier.
    pub ticket: String,
    /// Interval start (UTC).
    pub start: DateTime<Utc>,
    /// Interval end (UTC).
    pub end: DateTime<Utc>,
    /// Session the work happened in.
    pub session_id: String,
    /// Machine the session ran on.
    pub machine: String,
}

/// How [`worked_hours`] attributes time when several tickets overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attribution {
    /// Each ticket is credited the full union duration of its intervals.
    Full,
    /// Any instant where `k` tickets are simultaneously active is divided by `k`.
    Split,
}

/// What the rules of `docs/spec/05-work-reports.md` §6 did with one marker.
///
/// The Work log lists the markers it ignored with their verdict, so a
/// mis-detection is explainable (spec 14 §Ticket detail); the accepted ones
/// are the markers that started work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerVerdict {
    /// The marker started work on its ticket.
    Accepted,
    /// Below [`IntervalParams::min_confidence`]: a cheap mention, kept for a
    /// later re-thresholding but not work (rule 1).
    LowConfidence,
    /// The message carried more than [`IntervalParams::max_tickets_per_message`]
    /// distinct confident tickets, so it lists tickets instead of starting
    /// work on them (rule 1).
    TooManyTicketsInMessage,
    /// The identifier is not in [`IntervalParams::known_tickets`]: it is not
    /// cached, or — `docs/spec/13-multi-account.md` — it resolves to several
    /// accounts, which is never guessed.
    UnknownTicket,
    /// The session ran in a directory of `exclude_directories`: the whole
    /// session is ignored (rule 0).
    ExcludedDirectory,
}

/// One marker event and what the rules did with it.
///
/// Every field is what the event carried: nothing here is inferred, so the
/// Work log can show the evidence a marker was based on (spec 14).
#[derive(Debug, Clone, PartialEq)]
pub struct MarkerReport {
    /// Ticket the marker named.
    pub ticket: String,
    /// Timestamp of the event.
    pub ts: DateTime<Utc>,
    /// Machine the session ran on.
    pub machine: String,
    /// OpenCode session the marker was seen in.
    pub session_id: String,
    /// Working directory the session reported.
    pub directory: Option<String>,
    /// How the marker was detected (spec 05 §2).
    pub source: Option<MarkerSource>,
    /// How confident the detector was.
    pub confidence: Option<f64>,
    /// Excerpt the detector based its decision on.
    pub evidence: Option<String>,
    /// What the interval rules did with it.
    pub verdict: MarkerVerdict,
}

/// Ticket -> merged, sorted, non-overlapping `[start, end)` pairs.
pub type TicketIntervals = BTreeMap<String, Vec<(DateTime<Utc>, DateTime<Utc>)>>;

/// `(machine, session_id)` — sessions are unique per machine.
type SessionKey = (String, String);

#[derive(Debug, Clone)]
struct Batch {
    ts: DateTime<Utc>,
    tickets: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct SessionAcc {
    machine: String,
    id: String,
    parent: Option<String>,
    first_ts: DateTime<Utc>,
    /// Every `directory` one of the session's events carried (rule 0).
    directories: BTreeSet<PathBuf>,
    activities: Vec<DateTime<Utc>>,
    /// `(ts, key of the message batch)` of every accepted marker.
    markers: Vec<(DateTime<Utc>, String)>,
    ends: Vec<DateTime<Utc>>,
    /// `(ts, ticket)` of every accepted manual marker: the spans the user
    /// declared himself (spec 08 §Quick actions). They are not clustered by
    /// the idle gap like observed activity — the declaration says how long the
    /// work lasted, and an `end` (or the next marker) closes it.
    spans: Vec<(DateTime<Utc>, String)>,
    batch_index: HashMap<String, Batch>,
    batches: Vec<Batch>,
}

impl SessionAcc {
    fn new(machine: &str, id: &str, first_ts: DateTime<Utc>) -> Self {
        Self {
            machine: machine.to_string(),
            id: id.to_string(),
            parent: None,
            first_ts,
            directories: BTreeSet::new(),
            activities: Vec::new(),
            markers: Vec::new(),
            ends: Vec::new(),
            spans: Vec::new(),
            batch_index: HashMap::new(),
            batches: Vec::new(),
        }
    }

    fn latest_batch_at(&self, t: DateTime<Utc>) -> Option<&Batch> {
        self.batches.iter().rev().find(|b| b.ts <= t)
    }

    /// Whether the session ran inside an excluded tree (spec 05 §6 rule 0).
    ///
    /// A session's `directory` is not fixed for its whole life (a session can
    /// move between checkouts), so it is excluded as soon as one of its events
    /// carries a directory under an excluded one. Paths are compared the way a
    /// filesystem does: on whole components, so a sibling that only shares a
    /// prefix is a different tree.
    fn excluded(&self, excluded: &[PathBuf]) -> bool {
        self.directories.iter().any(|directory| {
            excluded
                .iter()
                .any(|excluded| directory.starts_with(excluded))
        })
    }
}

/// The ticket of a *confident* marker: it has a ticket and its confidence is at
/// or above `p.min_confidence`.
///
/// Rule 1 counts these even when the ticket is not in `p.known_tickets`: a
/// message that lists tickets lists them whether the issue is cached or not.
fn confident_ticket<'a>(e: &'a WorkEvent, p: &IntervalParams) -> Option<&'a str> {
    let ticket = e.ticket.as_deref()?;
    (e.confidence.unwrap_or(0.0) >= p.min_confidence).then_some(ticket)
}

/// Active tickets of `key` at `t`: the tickets of the latest marker batch at or
/// before `t`, otherwise the parent's active tickets (recursively).
fn active_at(
    sessions: &HashMap<SessionKey, SessionAcc>,
    key: &SessionKey,
    t: DateTime<Utc>,
    guard: &mut BTreeSet<SessionKey>,
) -> BTreeSet<String> {
    if !guard.insert(key.clone()) {
        return BTreeSet::new();
    }
    let result = match sessions.get(key) {
        Some(sd) => match sd.latest_batch_at(t) {
            Some(b) => b.tickets.clone(),
            None => match &sd.parent {
                Some(parent) => {
                    active_at(sessions, &(sd.machine.clone(), parent.clone()), t, guard)
                }
                None => BTreeSet::new(),
            },
        },
        None => BTreeSet::new(),
    };
    guard.remove(key);
    result
}

/// One marker event of the input, with where the rules filed it.
struct MarkerInput {
    /// Index in the input, so the report can name the event it describes.
    index: usize,
    /// Ticket the marker named.
    ticket: String,
    /// The session the marker belongs to.
    session: SessionKey,
    /// The message batch the marker joined, `None` when it is below the
    /// confidence threshold and never became part of a batch.
    batch: Option<String>,
    /// Whether this is a manual marker (spec 08 §Quick actions). A manual
    /// marker is the user's own declaration, so the suppressions S1–S4 the
    /// detector applies to text do not apply to it: it is read on its own.
    manual: bool,
}

/// The sessions of one rule pass and what the rules did with every marker.
struct Analysis {
    /// The sessions the rules kept, with their accepted markers folded into
    /// batches, ready for the interval derivation.
    sessions: HashMap<SessionKey, SessionAcc>,
    /// Every marker of the input, with the verdict of the rules.
    markers: Vec<MarkerReport>,
}

/// Apply the rules of spec 05 §6 to `events`: which markers start work, which
/// batches they form, and which sessions are dropped whole.
///
/// [`derive_intervals`] reads the sessions of the result, [`marker_report`]
/// the verdicts: one implementation of the rules, so what the Work log
/// explains (spec 14) is what the intervals were computed with.
fn analyse(events: &[WorkEvent], p: &IntervalParams) -> Analysis {
    let mut sessions: HashMap<SessionKey, SessionAcc> = HashMap::new();
    let mut markers: Vec<MarkerInput> = Vec::new();

    for (index, e) in events.iter().enumerate() {
        let session = (e.machine.clone(), e.session_id.clone());
        let acc = sessions
            .entry(session.clone())
            .or_insert_with(|| SessionAcc::new(&e.machine, &e.session_id, e.ts));
        if e.ts < acc.first_ts {
            acc.first_ts = e.ts;
        }
        if acc.parent.is_none()
            && let Some(parent) = &e.parent_session_id
        {
            acc.parent = Some(parent.clone());
        }
        // Rule 0 only looks at the directories when a tree is excluded.
        if !p.exclude_directories.is_empty()
            && let Some(directory) = &e.directory
        {
            acc.directories.insert(PathBuf::from(directory));
        }
        match e.kind {
            EventKind::Activity => acc.activities.push(e.ts),
            EventKind::End => acc.ends.push(e.ts),
            EventKind::Marker => {
                // A marker without a ticket names no work; the JSONL contract
                // requires one (spec 05 §1), so there is nothing to report
                // either: it is not a signal.
                let Some(ticket) = e.ticket.as_deref() else {
                    continue;
                };
                // A manual marker is the application's own Start working
                // command: it opens an explicit span instead of joining a
                // message batch, so the suppressions that read a *message*
                // (S1's ticket count above all) can never drop it.
                if e.source == Some(MarkerSource::Manual) {
                    if confident_ticket(e, p).is_some() && p.known_tickets.contains(ticket) {
                        acc.spans.push((e.ts, ticket.to_owned()));
                    }
                    markers.push(MarkerInput {
                        index,
                        ticket: ticket.to_owned(),
                        session,
                        batch: None,
                        manual: true,
                    });
                    continue;
                }
                let mut batch = None;
                if confident_ticket(e, p).is_some() {
                    // Markers of the same message form one batch (markers
                    // without a message id are their own batch). Every
                    // *confident* ticket counts towards the message's batch,
                    // known to the issue table or not: a message listing
                    // tickets lists them all.
                    let batch_key = e
                        .message_id
                        .clone()
                        .unwrap_or_else(|| format!("\u{0}single\u{0}{}", e.id));
                    let entry = acc
                        .batch_index
                        .entry(batch_key.clone())
                        .or_insert_with(|| Batch {
                            ts: e.ts,
                            tickets: BTreeSet::new(),
                        });
                    if e.ts < entry.ts {
                        entry.ts = e.ts;
                    }
                    entry.tickets.insert(ticket.to_string());
                    if p.known_tickets.contains(ticket) {
                        acc.markers.push((e.ts, batch_key.clone()));
                    }
                    batch = Some(batch_key);
                }
                markers.push(MarkerInput {
                    index,
                    ticket: ticket.to_owned(),
                    session,
                    batch,
                    manual: false,
                });
            }
        }
    }

    // Rule 1: a message carrying more than `max_tickets_per_message` distinct
    // confident tickets lists tickets instead of starting work on them —
    // every marker of that message is ignored. It is decided before the
    // batches are folded away, because the Work log names it as the reason of
    // each of their markers.
    let oversized: HashMap<SessionKey, BTreeSet<String>> = sessions
        .iter()
        .map(|(key, acc)| {
            let keys = acc
                .batch_index
                .iter()
                .filter(|(_, batch)| batch.tickets.len() > p.max_tickets_per_message)
                .map(|(batch_key, _)| batch_key.clone())
                .collect();
            (key.clone(), keys)
        })
        .collect();

    // What the rules did with every marker of the input. Rule 0 comes first
    // because it drops the whole session: for a marker that ran in an excluded
    // tree, the directory — not its confidence — is the reason it is not work.
    let mut reports: Vec<MarkerReport> = markers
        .into_iter()
        .map(|marker| {
            let event = &events[marker.index];
            let verdict = if sessions[&marker.session].excluded(&p.exclude_directories) {
                MarkerVerdict::ExcludedDirectory
            } else if marker.manual {
                // A manual marker never went through the detector, so the only
                // reasons it is not work are its own confidence and whether the
                // ticket is cached.
                if event.confidence.unwrap_or(0.0) < p.min_confidence {
                    MarkerVerdict::LowConfidence
                } else if !p.known_tickets.contains(&marker.ticket) {
                    MarkerVerdict::UnknownTicket
                } else {
                    MarkerVerdict::Accepted
                }
            } else {
                match &marker.batch {
                    None => MarkerVerdict::LowConfidence,
                    Some(batch) if oversized[&marker.session].contains(batch) => {
                        MarkerVerdict::TooManyTicketsInMessage
                    }
                    Some(_) if !p.known_tickets.contains(&marker.ticket) => {
                        MarkerVerdict::UnknownTicket
                    }
                    Some(_) => MarkerVerdict::Accepted,
                }
            };
            MarkerReport {
                ticket: marker.ticket,
                ts: event.ts,
                machine: event.machine.clone(),
                session_id: event.session_id.clone(),
                directory: event.directory.clone(),
                source: event.source,
                confidence: event.confidence,
                evidence: event.evidence.clone(),
                verdict,
            }
        })
        .collect();
    reports.sort_by(|left, right| {
        left.ts
            .cmp(&right.ts)
            .then_with(|| left.ticket.cmp(&right.ticket))
            .then_with(|| left.session_id.cmp(&right.session_id))
    });

    // Rule 0: a session that ran inside an excluded tree is dropped whole —
    // its markers would attribute work that never happened, and its children
    // must not inherit its tickets.
    sessions.retain(|_, acc| !acc.excluded(&p.exclude_directories));

    // Sort and fold per-session data; merge batches that share a timestamp.
    for (key, acc) in sessions.iter_mut() {
        acc.activities.sort();
        acc.markers.sort();
        acc.ends.sort();
        let oversized = &oversized[key];
        acc.markers.retain(|(_, batch)| !oversized.contains(batch));
        let mut raw: Vec<Batch> = acc
            .batch_index
            .drain()
            .filter(|(batch_key, _)| !oversized.contains(batch_key))
            .map(|(_, mut batch)| {
                // Only cached issues can be active tickets; unknown ones were
                // counted for the limit above and are dropped here.
                batch
                    .tickets
                    .retain(|ticket| p.known_tickets.contains(ticket));
                batch
            })
            .filter(|batch| !batch.tickets.is_empty())
            .collect();
        raw.sort_by_key(|b| b.ts);
        let mut merged: Vec<Batch> = Vec::new();
        for b in raw {
            if let Some(last) = merged.last_mut()
                && last.ts == b.ts
            {
                last.tickets.extend(b.tickets);
                continue;
            }
            merged.push(b);
        }
        acc.batches = merged;
    }

    Analysis {
        sessions,
        markers: reports,
    }
}

/// What the rules of spec 05 §6 did with every marker of `events`, oldest
/// first (`docs/spec/14-work-log.md` §Ticket detail).
///
/// The accepted markers are the ones that started work; the others are the
/// signals the rules ignored, each with the reason — `exclude_directories`
/// (rule 0), a confidence below `min_confidence`, a message that lists more
/// than `max_tickets_per_message` tickets, or a ticket that is not cached.
///
/// The whole event set of the sessions the caller asks about must be passed
/// in: the rules of a marker look at its session (rule 0) and at the other
/// markers of its message.
pub fn marker_report(events: &[WorkEvent], p: &IntervalParams) -> Vec<MarkerReport> {
    analyse(events, p).markers
}

/// Derive work intervals from raw work-report events (spec 05 §6).
///
/// Every event of a session whose `directory` is under one of
/// `p.exclude_directories` is ignored whole (rule 0), so such a session is
/// never an active-ticket source for its children either.
/// Markers below `p.min_confidence` (or whose ticket is not in
/// `p.known_tickets`) are ignored, and so is every marker of a message
/// carrying more than `p.max_tickets_per_message` distinct confident tickets
/// (their ticket does not have to be a known one to be counted).
/// Per session, events are sorted by `ts`; the active tickets at time `t` are
/// the tickets of the latest marker batch at or before `t` (a batch is a set of
/// markers sharing one message id). A session with no marker of its own yet
/// inherits its parent's active tickets as of the child's first event.
/// Activities and markers are attributed to the active tickets; attributed
/// instants are grouped into runs whose gaps are ≤ `idle_gap` and padded by
/// `trailing_pad`, never past a ticket-set switch or an `end` event.
///
/// A **manual** marker (the application's Start working command, spec 08 §Quick
/// actions) is an explicit span instead: it runs from its own `ts` to the next
/// manual marker of its session, or to the session's next `end` — no idle gap
/// splitting, no padding past the end — because the user said how long he
/// worked. A span nothing closes ends at `ts + trailing_pad`, like an observed
/// run that nothing continued.
pub fn derive_intervals(events: &[WorkEvent], p: &IntervalParams) -> Vec<WorkInterval> {
    let sessions = analyse(events, p).sessions;

    let keys: Vec<SessionKey> = sessions.keys().cloned().collect();
    let mut out: Vec<WorkInterval> = Vec::new();

    for key in &keys {
        let sd = &sessions[key];

        // The spans the user declared himself: one per accepted manual marker,
        // closed by the next one or by the session's next `end`.
        for (start, ticket) in &sd.spans {
            // The span is closed by the next marker of the session (strictly
            // later: a marker at its own instant is the same declaration) or by
            // any `end` at or after it — a Stop in the same millisecond ends
            // the work right away, it does not reopen it.
            let closed_at = sd
                .spans
                .iter()
                .map(|(ts, _)| *ts)
                .filter(|ts| *ts > *start)
                .chain(sd.ends.iter().copied().filter(|ts| *ts >= *start))
                .min();
            let end = closed_at.unwrap_or(*start + p.trailing_pad);
            out.push(WorkInterval {
                ticket: ticket.clone(),
                start: *start,
                end,
                session_id: sd.id.clone(),
                machine: sd.machine.clone(),
            });
        }

        let initial: BTreeSet<String> = match &sd.parent {
            Some(parent) => active_at(
                &sessions,
                &(sd.machine.clone(), parent.clone()),
                sd.first_ts,
                &mut BTreeSet::new(),
            ),
            None => BTreeSet::new(),
        };

        // Active ticket set by the timestamp it becomes active at.
        let mut changes: BTreeMap<DateTime<Utc>, BTreeSet<String>> = BTreeMap::new();
        changes.insert(sd.first_ts, initial);
        for b in &sd.batches {
            changes.insert(b.ts, b.tickets.clone());
        }
        for end in &sd.ends {
            changes.insert(*end, BTreeSet::new());
        }

        let boundaries: Vec<DateTime<Utc>> = changes.keys().copied().collect();
        for (i, start) in boundaries.iter().copied().enumerate() {
            let seg_end = boundaries.get(i + 1).copied();
            let set = &changes[&start];
            if set.is_empty() {
                continue;
            }
            let in_segment = |t: DateTime<Utc>| t >= start && seg_end.is_none_or(|e| t < e);

            let mut points: BTreeMap<&String, Vec<DateTime<Utc>>> =
                set.iter().map(|t| (t, Vec::new())).collect();
            for a in &sd.activities {
                if in_segment(*a) {
                    for list in points.values_mut() {
                        list.push(*a);
                    }
                }
            }
            for (ts_marker, _batch) in &sd.markers {
                if in_segment(*ts_marker) {
                    for list in points.values_mut() {
                        list.push(*ts_marker);
                    }
                }
            }

            for (ticket, mut ts) in points {
                ts.sort();
                ts.dedup();
                let mut idx = 0;
                while idx < ts.len() {
                    let first = ts[idx];
                    let mut last = ts[idx];
                    let mut j = idx + 1;
                    while j < ts.len() && ts[j] - last <= p.idle_gap {
                        last = ts[j];
                        j += 1;
                    }
                    let padded = last + p.trailing_pad;
                    let end = seg_end.map_or(padded, |e| padded.min(e));
                    out.push(WorkInterval {
                        ticket: ticket.clone(),
                        start: first,
                        end,
                        session_id: sd.id.clone(),
                        machine: sd.machine.clone(),
                    });
                    idx = j;
                }
            }
        }
    }

    out.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then_with(|| a.ticket.cmp(&b.ticket))
            .then_with(|| a.session_id.cmp(&b.session_id))
            .then_with(|| a.machine.cmp(&b.machine))
    });
    out
}

/// Work the user declared himself and has not stopped (spec 08 §Quick
/// actions): what the application's status panel and row tags call "working
/// now".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualWork {
    /// Ticket identifier the Start named.
    pub ticket: String,
    /// When the user started it.
    pub started: DateTime<Utc>,
}

/// The work `machine` declared with **Start working** and never stopped.
///
/// The last event of the machine's manual session decides: a manual marker says
/// the user is on that ticket, an `end` that he stopped. Two events can share
/// one instant (a Start and a Stop in the same millisecond) and the `end` is
/// then the later one: the Stop is the last thing the user did.
///
/// Reading the events themselves (rather than the derived intervals) is what
/// makes the answer immediate and exact: a span that is still open is exactly
/// the work in progress, and it does not depend on the idle gap or the
/// trailing pad.
pub fn current_manual(events: &[WorkEvent], machine: &str) -> Option<ManualWork> {
    let last = events
        .iter()
        .filter(|event| event.machine == machine && event.session_id == MANUAL_SESSION)
        .max_by_key(|event| (event.ts, event.kind == EventKind::End))?;
    if last.kind != EventKind::Marker {
        return None;
    }
    last.ticket
        .clone()
        .map(|ticket| ManualWork {
            ticket,
            started: last.ts,
        })
}

/// Union overlapping or adjacent intervals per ticket (spec 05 §6 step 5).
///
/// The result is sorted by ticket and each per-ticket vector is sorted by start,
/// with overlapping or touching intervals merged.
pub fn merge_by_ticket(intervals: &[WorkInterval]) -> TicketIntervals {
    let mut map: TicketIntervals = BTreeMap::new();
    for iv in intervals {
        map.entry(iv.ticket.clone())
            .or_default()
            .push((iv.start, iv.end));
    }
    for list in map.values_mut() {
        *list = merge_ranges(list);
    }
    map
}

/// Merge overlapping or adjacent `[start, end)` pairs into the runs they form
/// (spec 05 §6 step 5): the result is sorted by start and no two pairs touch or
/// overlap.
///
/// It is the union of a set of intervals, so it answers two questions with one
/// rule: per ticket, what [`merge_by_ticket`] returns for that ticket, and
/// across tickets, the continuous work of a day ([`wall_clock`]).
pub fn merge_ranges(
    ranges: &[(DateTime<Utc>, DateTime<Utc>)],
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let mut ranges = ranges.to_vec();
    ranges.sort();
    let mut merged: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
            continue;
        }
        merged.push((start, end));
    }
    merged
}

/// The wall-clock time `ranges` cover, whichever ticket they belong to: the
/// total length of the continuous work they form (spec 11 §1 steps 2 and 4).
///
/// This is the time that actually passed, and it is what a per-date total is
/// measured against: two tickets worked on at once are each credited their full
/// time under [`Attribution::Full`], so their sum is larger than the clock.
/// Splitting the ranges per day first ([`crate::day::split_by_day`]) gives the
/// wall clock of each day (spec 14 §Day list).
pub fn wall_clock(ranges: &[(DateTime<Utc>, DateTime<Utc>)]) -> Duration {
    merge_ranges(ranges)
        .iter()
        .map(|(start, end)| *end - *start)
        .sum()
}

/// Hours per ticket under the requested [`Attribution`].
///
/// [`Attribution::Full`] credits each ticket the union duration of its
/// intervals. [`Attribution::Split`] sweeps the interval boundaries and credits
/// every instant with `k` simultaneously active tickets as `1/k` to each of
/// them (used for estimation training labels, spec 06 §3).
pub fn worked_hours(intervals: &[WorkInterval], mode: Attribution) -> HashMap<String, f64> {
    let merged = merge_by_ticket(intervals);
    let mut out: HashMap<String, f64> = HashMap::new();

    match mode {
        Attribution::Full => {
            for (ticket, ivs) in &merged {
                let duration: f64 = ivs.iter().map(|(s, e)| hours(*e - *s)).sum();
                out.insert(ticket.clone(), duration);
            }
        }
        Attribution::Split => {
            let mut bounds: Vec<DateTime<Utc>> = Vec::new();
            for ivs in merged.values() {
                for (s, e) in ivs {
                    bounds.push(*s);
                    bounds.push(*e);
                }
            }
            bounds.sort();
            bounds.dedup();
            for w in bounds.windows(2) {
                let (b0, b1) = (w[0], w[1]);
                let active: Vec<&String> = merged
                    .iter()
                    .filter(|(_, ivs)| ivs.iter().any(|(s, e)| *s <= b0 && b1 <= *e))
                    .map(|(ticket, _)| ticket)
                    .collect();
                if active.is_empty() {
                    continue;
                }
                let share = hours(b1 - b0) / active.len() as f64;
                for ticket in active {
                    *out.entry(ticket.clone()).or_insert(0.0) += share;
                }
            }
        }
    }

    out
}

/// Hours per ticket worked inside `[from, to)` (spec 08 §Work buckets counts
/// the last 14 days of work).
///
/// Intervals are clipped to the window before they are unioned per ticket, so
/// an interval straddling `from` counts only the part inside it. Attribution
/// is [`Attribution::Full`], like every worked-hours figure the UI shows.
pub fn worked_hours_between(
    intervals: &[WorkInterval],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> HashMap<String, f64> {
    let clipped: Vec<WorkInterval> = intervals
        .iter()
        .filter_map(|interval| {
            let start = interval.start.max(from);
            let end = interval.end.min(to);
            (start < end).then(|| WorkInterval {
                ticket: interval.ticket.clone(),
                start,
                end,
                session_id: interval.session_id.clone(),
                machine: interval.machine.clone(),
            })
        })
        .collect();
    worked_hours(&clipped, Attribution::Full)
}

/// Render one report line (spec 05 header / §6 output).
///
/// ```text
/// KFF-129: worked on from [2026-10-20 09:12, 2026-10-20 11:40]  (3h35m)
/// ```
///
/// Times are rendered in `tz` with `YYYY-MM-DD HH:MM`; the total is the summed
/// interval duration, floored to whole minutes and rendered as `XhYm` (or `Ym`
/// when under one hour).
pub fn format_report_line(
    ticket: &str,
    intervals: &[(DateTime<Utc>, DateTime<Utc>)],
    tz: Tz,
) -> String {
    let parts: Vec<String> = intervals
        .iter()
        .map(|(s, e)| {
            let start = s.with_timezone(&tz).format("%Y-%m-%d %H:%M");
            let end = e.with_timezone(&tz).format("%Y-%m-%d %H:%M");
            format!("[{start}, {end}]")
        })
        .collect();
    let total_secs: i64 = intervals
        .iter()
        .map(|(s, e)| (*e - *s).num_seconds().max(0))
        .sum();
    let total = format_minutes(total_secs / 60);
    format!("{ticket}: worked on from {}  ({total})", parts.join(", "))
}

/// Format a whole number of minutes as `3h35m` (or `35m` under one hour), the
/// shape of the report lines of spec 05 §6.
///
/// The app shows every attributed time with it, so a day's total and the
/// report line of a ticket are read the same way.
pub fn format_minutes(minutes: i64) -> String {
    let minutes = minutes.max(0);
    let h = minutes / 60;
    let m = minutes % 60;
    if h > 0 {
        format!("{h}h{m}m")
    } else {
        format!("{m}m")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use chrono_tz::{Europe::Madrid, UTC};

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn activity(machine: &str, session: &str, ts: &str, role: Role, msg: &str) -> WorkEvent {
        WorkEvent {
            v: WORK_EVENT_VERSION,
            id: format!("{session}-{msg}-{}-act", role_name(role)),
            kind: EventKind::Activity,
            ts: t(ts),
            machine: machine.to_string(),
            session_id: session.to_string(),
            parent_session_id: None,
            directory: Some("/home/remys/dev/foo".to_string()),
            role: Some(role),
            message_id: Some(msg.to_string()),
            ticket: None,
            source: None,
            confidence: None,
            evidence: None,
        }
    }

    fn role_name(role: Role) -> &'static str {
        match role {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn marker(
        machine: &str,
        session: &str,
        parent: Option<&str>,
        ts: &str,
        ticket: &str,
        source: MarkerSource,
        confidence: f64,
        msg: &str,
    ) -> WorkEvent {
        WorkEvent {
            v: WORK_EVENT_VERSION,
            id: format!("{session}-{msg}-{ticket}-marker"),
            kind: EventKind::Marker,
            ts: t(ts),
            machine: machine.to_string(),
            session_id: session.to_string(),
            parent_session_id: parent.map(str::to_string),
            directory: None,
            role: None,
            message_id: Some(msg.to_string()),
            ticket: Some(ticket.to_string()),
            source: Some(source),
            confidence: Some(confidence),
            evidence: Some("evidence".to_string()),
        }
    }

    fn end(machine: &str, session: &str, ts: &str) -> WorkEvent {
        WorkEvent {
            v: WORK_EVENT_VERSION,
            id: format!("{session}-end"),
            kind: EventKind::End,
            ts: t(ts),
            machine: machine.to_string(),
            session_id: session.to_string(),
            parent_session_id: None,
            directory: None,
            role: None,
            message_id: None,
            ticket: None,
            source: None,
            confidence: None,
            evidence: None,
        }
    }

    /// Default tunables with the given known tickets (spec 05 §6 rule 1).
    fn params(known: &[&str]) -> IntervalParams {
        params_with(IntervalTuning::default(), known)
    }

    /// Tunables of `tuning` with the given known tickets.
    fn params_with(tuning: IntervalTuning, known: &[&str]) -> IntervalParams {
        IntervalParams::new(
            tuning,
            known.iter().map(|t| t.to_string()).collect::<HashSet<_>>(),
        )
    }

    /// Default tunables that exclude `directories` (spec 05 §6 rule 0).
    fn tuning_excluding(directories: &[&str]) -> IntervalTuning {
        IntervalTuning {
            exclude_directories: directories.iter().map(PathBuf::from).collect(),
            ..IntervalTuning::default()
        }
    }

    /// The same event, coming from `directory` (`None` = no directory known).
    fn in_directory(mut event: WorkEvent, directory: Option<&str>) -> WorkEvent {
        event.directory = directory.map(str::to_string);
        event
    }

    fn iv(ticket: &str, s: &str, e: &str) -> WorkInterval {
        WorkInterval {
            ticket: ticket.to_string(),
            start: t(s),
            end: t(e),
            session_id: "ses_x".to_string(),
            machine: "zbook".to_string(),
        }
    }

    #[test]
    fn single_session_single_ticket() {
        let events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
            activity(
                "zbook",
                "ses1",
                "2026-10-20T09:10:00Z",
                Role::Assistant,
                "m2",
            ),
            activity("zbook", "ses1", "2026-10-20T09:20:00Z", Role::User, "m3"),
        ];
        let out = derive_intervals(&events, &params(&["KFF-129"]));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].ticket, "KFF-129");
        assert_eq!(out[0].start, t("2026-10-20T09:00:00Z"));
        // last instant 09:20 + 5m pad
        assert_eq!(out[0].end, t("2026-10-20T09:25:00Z"));
    }

    #[test]
    fn idle_gap_splits_runs() {
        let events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
            // 30m gap > 20m idle gap -> new run
            activity("zbook", "ses1", "2026-10-20T09:50:00Z", Role::User, "m2"),
        ];
        let out = derive_intervals(&events, &params(&["KFF-129"]));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].end, t("2026-10-20T09:05:00Z"));
        assert_eq!(out[1].start, t("2026-10-20T09:50:00Z"));
        assert_eq!(out[1].end, t("2026-10-20T09:55:00Z"));
    }

    #[test]
    fn ticket_switch_ends_previous_run() {
        let events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
            // switch instant; the KFF-129 run must not be padded past it
            activity("zbook", "ses1", "2026-10-20T09:03:00Z", Role::User, "m2"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:03:00Z",
                "FAH-84",
                MarkerSource::LinearTool,
                0.9,
                "m2",
            ),
            activity(
                "zbook",
                "ses1",
                "2026-10-20T09:10:00Z",
                Role::Assistant,
                "m3",
            ),
        ];
        let out = derive_intervals(&events, &params(&["KFF-129", "FAH-84"]));
        let kff = out.iter().find(|i| i.ticket == "KFF-129").unwrap();
        assert_eq!(kff.start, t("2026-10-20T09:00:00Z"));
        assert_eq!(kff.end, t("2026-10-20T09:03:00Z"));
        let fah = out.iter().find(|i| i.ticket == "FAH-84").unwrap();
        assert_eq!(fah.start, t("2026-10-20T09:03:00Z"));
        assert_eq!(fah.end, t("2026-10-20T09:15:00Z"));
    }

    #[test]
    fn concurrent_sessions_different_tickets() {
        let events = vec![
            activity("zbook", "sesA", "2026-10-20T09:00:00Z", Role::User, "a1"),
            marker(
                "zbook",
                "sesA",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "a1",
            ),
            activity(
                "zbook",
                "sesA",
                "2026-10-20T09:20:00Z",
                Role::Assistant,
                "a2",
            ),
            activity("zbook", "sesB", "2026-10-20T09:00:00Z", Role::User, "b1"),
            marker(
                "zbook",
                "sesB",
                None,
                "2026-10-20T09:00:00Z",
                "FAH-84",
                MarkerSource::Skill,
                0.9,
                "b1",
            ),
            activity(
                "zbook",
                "sesB",
                "2026-10-20T09:20:00Z",
                Role::Assistant,
                "b2",
            ),
        ];
        let out = derive_intervals(&events, &params(&["KFF-129", "FAH-84"]));
        // KFF-129: [09:00, 09:25]; FAH-84: [09:00, 09:25] — fully concurrent.
        let full = worked_hours(&out, Attribution::Full);
        assert!((full["KFF-129"] - 25.0 / 60.0).abs() < 1e-9);
        assert!((full["FAH-84"] - 25.0 / 60.0).abs() < 1e-9);

        let split = worked_hours(&out, Attribution::Split);
        // Overlap 09:00-09:25 (25m) split in half (12.5m each).
        assert!((split["KFF-129"] - 12.5 / 60.0).abs() < 1e-9);
        assert!((split["FAH-84"] - 12.5 / 60.0).abs() < 1e-9);
        assert!(split["KFF-129"] < full["KFF-129"]);
        assert!(split["FAH-84"] < full["FAH-84"]);
    }

    #[test]
    fn child_session_inherits_parent() {
        // The child has no marker of its own and inherits KFF-129.
        let mut child = activity("zbook", "child", "2026-10-20T10:00:00Z", Role::User, "c1");
        child.parent_session_id = Some("parent".to_string());
        let events = vec![
            activity("zbook", "parent", "2026-10-20T09:00:00Z", Role::User, "p1"),
            marker(
                "zbook",
                "parent",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "p1",
            ),
            child,
        ];
        let out = derive_intervals(&events, &params(&["KFF-129"]));
        let child_iv = out
            .iter()
            .find(|i| i.session_id == "child" && i.ticket == "KFF-129")
            .expect("child inherits parent active ticket");
        assert_eq!(child_iv.start, t("2026-10-20T10:00:00Z"));
        assert_eq!(child_iv.end, t("2026-10-20T10:05:00Z"));
    }

    #[test]
    fn low_confidence_markers_ignored() {
        let events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "OLD-7",
                MarkerSource::UserMention,
                0.4,
                "m1",
            ),
            activity(
                "zbook",
                "ses1",
                "2026-10-20T09:10:00Z",
                Role::Assistant,
                "m2",
            ),
        ];
        let p = params(&["OLD-7"]);
        let out = derive_intervals(&events, &p);
        assert!(out.is_empty());
    }

    #[test]
    fn known_tickets_filter() {
        let events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
        ];
        let params = params(&["FAH-84"]);
        assert!(derive_intervals(&events, &params).is_empty());
    }

    #[test]
    fn excluded_directory_sessions_are_ignored() {
        // The Autosched repo itself: the agent mentions KFF-129 while working
        // on Autosched, which is not work on the ticket (spec 05 §6 rule 0).
        let autosched = [
            in_directory(
                activity(
                    "zbook",
                    "ses_agent",
                    "2026-10-20T09:00:00Z",
                    Role::User,
                    "m1",
                ),
                Some("/home/remys/offworld-nexus/autosched"),
            ),
            in_directory(
                marker(
                    "zbook",
                    "ses_agent",
                    None,
                    "2026-10-20T09:00:00Z",
                    "KFF-129",
                    MarkerSource::UserIntent,
                    0.9,
                    "m1",
                ),
                Some("/home/remys/offworld-nexus/autosched/.worktrees/T10b"),
            ),
        ];
        let other = vec![
            in_directory(
                activity(
                    "zbook",
                    "ses_work",
                    "2026-10-20T09:00:00Z",
                    Role::User,
                    "w1",
                ),
                Some("/home/remys/dev/kerfufoo"),
            ),
            in_directory(
                marker(
                    "zbook",
                    "ses_work",
                    None,
                    "2026-10-20T09:00:00Z",
                    "FAH-84",
                    MarkerSource::LinearTool,
                    0.9,
                    "w1",
                ),
                Some("/home/remys/dev/kerfufoo"),
            ),
        ];

        let events: Vec<WorkEvent> = autosched.into_iter().chain(other).collect();
        let tuning = tuning_excluding(&["/home/remys/offworld-nexus/autosched"]);
        let out = derive_intervals(&events, &params_with(tuning, &["KFF-129", "FAH-84"]));

        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].ticket, "FAH-84");
        assert_eq!(out[0].session_id, "ses_work");

        // Without the exclusion both sessions produce an interval.
        let out = derive_intervals(&events, &params(&["KFF-129", "FAH-84"]));
        assert_eq!(out.len(), 2, "{out:?}");

        // Excluding the *other* tree keeps the agent session and drops the
        // work session: the exclusion is a list, not a single directory.
        let out = derive_intervals(
            &events,
            &params_with(
                tuning_excluding(&["/home/remys/dev"]),
                &["KFF-129", "FAH-84"],
            ),
        );
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].ticket, "KFF-129");
        assert_eq!(out[0].session_id, "ses_agent");
    }

    #[test]
    fn a_session_that_left_an_excluded_tree_stays_ignored() {
        // Its first event ran in the excluded tree; rule 0 ignores the session
        // whole, so the later events elsewhere do not bring it back.
        let events = vec![
            in_directory(
                activity(
                    "zbook",
                    "ses_moved",
                    "2026-10-20T09:00:00Z",
                    Role::User,
                    "m1",
                ),
                Some("/home/remys/offworld-nexus/autosched"),
            ),
            in_directory(
                marker(
                    "zbook",
                    "ses_moved",
                    None,
                    "2026-10-20T09:00:00Z",
                    "KFF-129",
                    MarkerSource::UserIntent,
                    0.9,
                    "m1",
                ),
                Some("/home/remys/dev/kerfufoo"),
            ),
        ];
        let tuning = tuning_excluding(&["/home/remys/offworld-nexus/autosched"]);
        assert_eq!(derive_intervals(&events, &params(&["KFF-129"])).len(), 1);
        assert!(
            derive_intervals(&events, &params_with(tuning, &["KFF-129"])).is_empty(),
            "the exclusion is per session, not per event"
        );
    }

    #[test]
    fn exclusion_compares_whole_path_components() {
        let events = vec![
            in_directory(
                activity(
                    "zbook",
                    "ses_sibling",
                    "2026-10-20T09:00:00Z",
                    Role::User,
                    "m1",
                ),
                Some("/home/remys/offworld-nexus/autosched-extra"),
            ),
            in_directory(
                marker(
                    "zbook",
                    "ses_sibling",
                    None,
                    "2026-10-20T09:00:00Z",
                    "KFF-129",
                    MarkerSource::UserIntent,
                    0.9,
                    "m1",
                ),
                Some("/home/remys/offworld-nexus/autosched-extra"),
            ),
        ];
        let tuning = tuning_excluding(&["/home/remys/offworld-nexus/autosched"]);
        assert_eq!(
            derive_intervals(&events, &params_with(tuning, &["KFF-129"])).len(),
            1,
            "a directory that only shares a prefix is not under the excluded one"
        );
    }

    #[test]
    fn a_child_of_an_excluded_session_inherits_nothing() {
        // The parent session ran in the excluded tree; the child (a subagent of
        // the same run) must not inherit its ticket.
        let parent = in_directory(
            marker(
                "zbook",
                "parent",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::LinearTool,
                0.9,
                "p1",
            ),
            Some("/home/remys/offworld-nexus/autosched"),
        );
        let mut child = in_directory(
            activity("zbook", "child", "2026-10-20T10:00:00Z", Role::User, "c1"),
            Some("/home/remys/offworld-nexus/autosched"),
        );
        child.parent_session_id = Some("parent".to_owned());
        // The child of an excluded parent, in a directory of its own.
        let mut elsewhere = in_directory(
            activity("zbook", "other", "2026-10-20T10:00:00Z", Role::User, "o1"),
            Some("/home/remys/dev/foo"),
        );
        elsewhere.parent_session_id = Some("parent".to_owned());

        let events = vec![parent.clone(), child, elsewhere.clone()];
        let tuning = tuning_excluding(&["/home/remys/offworld-nexus/autosched"]);
        let out = derive_intervals(&events, &params_with(tuning, &["KFF-129"]));
        assert!(out.is_empty(), "{out:?}");

        // Counterfactual: without the exclusion the child outside the tree does
        // inherit the parent's ticket, so the assertion above is about rule 0.
        let out = derive_intervals(&events, &params(&["KFF-129"]));
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(
            out.iter().any(|i| i.session_id == "other"),
            "the session outside the tree keeps working on the ticket: {out:?}"
        );
    }

    #[test]
    fn oversized_message_is_ignored() {
        // A message carrying more than three distinct confident tickets lists
        // tickets instead of starting work on them (spec 05 §6 rule 1), and it
        // must not change the active tickets either.
        let many = ["FAH-84", "LOG-12", "GAZ-35", "REMY-4"];
        let mut events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
            activity("zbook", "ses1", "2026-10-20T09:10:00Z", Role::User, "m2"),
        ];
        for ticket in many {
            events.push(marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:10:00Z",
                ticket,
                MarkerSource::UserMention,
                0.8,
                "m2",
            ));
        }

        let known: Vec<&str> = std::iter::once("KFF-129").chain(many).collect();
        let out = derive_intervals(&events, &params(&known));

        // KFF-129 keeps its own marker and the 09:10 activity (padded to
        // 09:15); the four tickets of `m2` produce nothing.
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].ticket, "KFF-129");
        assert_eq!(out[0].start, t("2026-10-20T09:00:00Z"));
        assert_eq!(out[0].end, t("2026-10-20T09:15:00Z"));
    }

    #[test]
    fn message_at_the_ticket_limit_still_counts() {
        // Exactly three distinct *confident* tickets is still work; the two
        // low-confidence markers of the same message do not count towards the
        // limit.
        let mut events = vec![activity(
            "zbook",
            "ses1",
            "2026-10-20T09:00:00Z",
            Role::User,
            "m1",
        )];
        for ticket in ["KFF-129", "FAH-84", "LOG-12"] {
            events.push(marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                ticket,
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ));
        }
        for ticket in ["OLD-7", "OLD-8"] {
            events.push(marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                ticket,
                MarkerSource::UserMention,
                0.4,
                "m1",
            ));
        }

        let out = derive_intervals(
            &events,
            &params(&["KFF-129", "FAH-84", "LOG-12", "OLD-7", "OLD-8"]),
        );
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|i| i.end == t("2026-10-20T09:05:00Z")));
    }

    #[test]
    fn a_listed_unknown_ticket_still_counts_towards_the_limit() {
        // "Implement A-1, A-2, A-3 and ZZZ-9" — ZZZ-9 is not in the issue
        // table, but the message still lists four tickets: none starts work.
        let mut events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            activity(
                "zbook",
                "ses1",
                "2026-10-20T09:10:00Z",
                Role::Assistant,
                "m2",
            ),
        ];
        for ticket in ["KFF-1", "KFF-2", "KFF-3", "ZZZ-9"] {
            events.push(marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                ticket,
                MarkerSource::UserMention,
                0.8,
                "m1",
            ));
        }

        let out = derive_intervals(&events, &params(&["KFF-1", "KFF-2", "KFF-3"]));
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn max_tickets_per_message_is_configurable() {
        let events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "FAH-84",
                MarkerSource::LinearTool,
                0.9,
                "m1",
            ),
        ];
        let known = ["KFF-129", "FAH-84"];

        // Default limit 3: two tickets in one message is work on both.
        assert_eq!(derive_intervals(&events, &params(&known)).len(), 2);

        let strict = params_with(
            IntervalTuning {
                max_tickets_per_message: 1,
                ..IntervalTuning::default()
            },
            &known,
        );
        assert!(derive_intervals(&events, &strict).is_empty());
    }

    #[test]
    fn end_event_closes_runs() {
        let events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
            activity(
                "zbook",
                "ses1",
                "2026-10-20T09:10:00Z",
                Role::Assistant,
                "m2",
            ),
            end("zbook", "ses1", "2026-10-20T09:12:00Z"),
        ];
        let out = derive_intervals(&events, &params(&["KFF-129"]));
        assert_eq!(out.len(), 1);
        // padded end would be 09:15, but the end event closes at 09:12
        assert_eq!(out[0].end, t("2026-10-20T09:12:00Z"));
    }

    #[test]
    fn cross_machine_union() {
        let intervals = vec![
            WorkInterval {
                ticket: "KFF-129".into(),
                start: t("2026-10-20T09:00:00Z"),
                end: t("2026-10-20T09:30:00Z"),
                session_id: "sesA".into(),
                machine: "zbook".into(),
            },
            // adjacent (touching) on another machine -> merged
            WorkInterval {
                ticket: "KFF-129".into(),
                start: t("2026-10-20T09:30:00Z"),
                end: t("2026-10-20T10:00:00Z"),
                session_id: "sesB".into(),
                machine: "desktop".into(),
            },
            WorkInterval {
                ticket: "FAH-84".into(),
                start: t("2026-10-20T11:00:00Z"),
                end: t("2026-10-20T11:30:00Z"),
                session_id: "sesC".into(),
                machine: "zbook".into(),
            },
        ];
        let merged = merge_by_ticket(&intervals);
        assert_eq!(
            merged["KFF-129"],
            vec![(t("2026-10-20T09:00:00Z"), t("2026-10-20T10:00:00Z"))]
        );
        assert_eq!(merged.len(), 2);
        let full = worked_hours(&intervals, Attribution::Full);
        assert!((full["KFF-129"] - 1.0).abs() < 1e-9);
    }

    #[test]
    fn split_uses_union_per_ticket() {
        // Two overlapping intervals of the *same* ticket must not double count.
        let intervals = vec![
            iv("KFF-129", "2026-10-20T09:00:00Z", "2026-10-20T09:30:00Z"),
            iv("KFF-129", "2026-10-20T09:10:00Z", "2026-10-20T09:40:00Z"),
        ];
        let split = worked_hours(&intervals, Attribution::Split);
        assert!((split["KFF-129"] - 40.0 / 60.0).abs() < 1e-9);
    }

    #[test]
    fn worked_hours_between_clips_to_the_window() {
        let intervals = vec![
            // Straddles the window start: only the part inside counts.
            iv("KFF-129", "2026-10-19T22:00:00Z", "2026-10-20T01:00:00Z"),
            // Fully inside and touching the previous one: merged to 4 h.
            iv("KFF-129", "2026-10-20T01:00:00Z", "2026-10-20T02:00:00Z"),
            // Ends exactly at the window start: outside.
            iv("FAH-84", "2026-10-19T10:00:00Z", "2026-10-20T00:00:00Z"),
            // Starts after the window ends: outside.
            iv("LOG-12", "2026-11-01T09:00:00Z", "2026-11-01T10:00:00Z"),
        ];
        let window = worked_hours_between(
            &intervals,
            t("2026-10-20T00:00:00Z"),
            t("2026-10-27T00:00:00Z"),
        );
        assert_eq!(window.len(), 1);
        assert!((window["KFF-129"] - 2.0).abs() < 1e-9, "{window:?}");
    }

    #[test]
    fn worked_hours_between_splits_a_union_per_ticket() {
        let intervals = vec![
            iv("KFF-129", "2026-10-20T09:00:00Z", "2026-10-20T11:00:00Z"),
            iv("KFF-129", "2026-10-20T10:00:00Z", "2026-10-20T12:00:00Z"),
            iv("LOG-12", "2026-10-21T09:00:00Z", "2026-10-21T09:30:00Z"),
        ];
        let window = worked_hours_between(
            &intervals,
            t("2026-10-20T10:30:00Z"),
            t("2026-10-21T10:00:00Z"),
        );
        // KFF-129: [10:30, 12:00] = 1.5 h; LOG-12: 0.5 h.
        assert!((window["KFF-129"] - 1.5).abs() < 1e-9, "{window:?}");
        assert!((window["LOG-12"] - 0.5).abs() < 1e-9, "{window:?}");
    }

    #[test]
    fn report_line_matches_spec_header() {
        let intervals = vec![
            (t("2026-10-20T09:12:03.120Z"), t("2026-10-20T11:40:03.120Z")),
            (t("2026-10-21T14:03:00Z"), t("2026-10-21T15:10:00Z")),
        ];
        let line = format_report_line("KFF-129", &intervals, UTC);
        assert_eq!(
            line,
            "KFF-129: worked on from [2026-10-20 09:12, 2026-10-20 11:40], \
             [2026-10-21 14:03, 2026-10-21 15:10]  (3h35m)"
        );
    }

    #[test]
    fn report_line_local_timezone() {
        let intervals = vec![(t("2026-10-20T09:12:00Z"), t("2026-10-20T09:12:00Z"))];
        // 2026-10-20 is still CEST (DST ends 2026-10-25): UTC+2.
        let line = format_report_line("KFF-129", &intervals, Madrid);
        assert_eq!(
            line,
            "KFF-129: worked on from [2026-10-20 11:12, 2026-10-20 11:12]  (0m)"
        );
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(format_minutes(215), "3h35m");
        assert_eq!(format_minutes(60), "1h0m");
        assert_eq!(format_minutes(35), "35m");
        assert_eq!(format_minutes(0), "0m");
    }

    #[test]
    fn ranges_merge_into_the_runs_they_form() {
        let ranges = [
            (t("2026-10-20T09:00:00Z"), t("2026-10-20T10:00:00Z")),
            // Overlaps the first.
            (t("2026-10-20T09:30:00Z"), t("2026-10-20T10:30:00Z")),
            // Touches it: the two are one run.
            (t("2026-10-20T10:30:00Z"), t("2026-10-20T11:00:00Z")),
            // A gap after it is a run of its own.
            (t("2026-10-20T13:00:00Z"), t("2026-10-20T13:30:00Z")),
        ];
        assert_eq!(
            merge_ranges(&ranges),
            [
                (t("2026-10-20T09:00:00Z"), t("2026-10-20T11:00:00Z")),
                (t("2026-10-20T13:00:00Z"), t("2026-10-20T13:30:00Z")),
            ]
        );
        assert_eq!(merge_ranges(&[]), []);
    }

    #[test]
    fn the_wall_clock_is_the_union_of_every_ticket() {
        let ranges = [
            (t("2026-10-20T09:00:00Z"), t("2026-10-20T10:00:00Z")),
            // The same hour, a second ticket: the clock still only ran once.
            (t("2026-10-20T09:30:00Z"), t("2026-10-20T10:30:00Z")),
        ];
        assert_eq!(wall_clock(&ranges), Duration::minutes(90));
        // Under Full attribution the two tickets together claim two hours.
        let full = worked_hours(
            &[
                iv("KFF-129", "2026-10-20T09:00:00Z", "2026-10-20T10:00:00Z"),
                iv("FAH-84", "2026-10-20T09:30:00Z", "2026-10-20T10:30:00Z"),
            ],
            Attribution::Full,
        );
        assert!((full["KFF-129"] + full["FAH-84"] - 2.0).abs() < 1e-9);

        // Disjoint work adds up; touching intervals are one run.
        assert_eq!(
            wall_clock(&[
                (t("2026-10-20T09:00:00Z"), t("2026-10-20T09:30:00Z")),
                (t("2026-10-20T09:30:00Z"), t("2026-10-20T10:00:00Z")),
                (t("2026-10-20T11:00:00Z"), t("2026-10-20T11:15:00Z")),
            ]),
            Duration::minutes(75)
        );
        assert_eq!(wall_clock(&[]), Duration::zero());
    }

    /// The wire name the UI shows is the name the detector writes: the two
    /// spellings of a source cannot drift apart.
    #[test]
    fn a_source_is_named_as_it_is_serialized() {
        for source in [
            MarkerSource::LinearTool,
            MarkerSource::UserIntent,
            MarkerSource::LinearUrl,
            MarkerSource::Skill,
            MarkerSource::GitBranch,
            MarkerSource::Commit,
            MarkerSource::UserMention,
            MarkerSource::Manual,
            MarkerSource::Unknown,
        ] {
            assert_eq!(
                serde_json::to_string(&source).unwrap(),
                format!("\"{}\"", source.wire_name()),
                "{source:?}"
            );
        }
    }

    // ----- the manual work the application declares (spec 08) -------------

    /// A manual marker: what the **Start working** command appends
    /// ([`MANUAL_SESSION`], confidence 1.0).
    fn manual(machine: &str, ts: &str, ticket: &str, message: &str) -> WorkEvent {
        WorkEvent {
            v: WORK_EVENT_VERSION,
            id: format!("manual-{message}-{ticket}"),
            kind: EventKind::Marker,
            ts: t(ts),
            machine: machine.to_string(),
            session_id: MANUAL_SESSION.to_string(),
            parent_session_id: None,
            directory: None,
            role: None,
            message_id: Some(message.to_string()),
            ticket: Some(ticket.to_string()),
            source: Some(MarkerSource::Manual),
            confidence: Some(1.0),
            evidence: Some("marked working from Autosched".to_string()),
        }
    }

    #[test]
    fn a_manual_span_lasts_until_its_end_event() {
        // Four hours of work: far more than the idle gap, and no activity in
        // between — the declaration is the only evidence there will ever be.
        let events = vec![
            manual("zbook", "2026-10-20T09:00:00Z", "KFF-129", "start-1"),
            end("zbook", MANUAL_SESSION, "2026-10-20T13:00:00Z"),
        ];
        let out = derive_intervals(&events, &params(&["KFF-129"]));
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].ticket, "KFF-129");
        assert_eq!(out[0].start, t("2026-10-20T09:00:00Z"));
        assert_eq!(out[0].end, t("2026-10-20T13:00:00Z"));
        assert_eq!(out[0].machine, "zbook");
    }

    #[test]
    fn starting_another_issue_ends_the_previous_span() {
        let events = vec![
            manual("zbook", "2026-10-20T09:00:00Z", "KFF-129", "start-1"),
            manual("zbook", "2026-10-20T09:30:00Z", "FAH-84", "start-2"),
            end("zbook", MANUAL_SESSION, "2026-10-20T10:00:00Z"),
        ];
        let out = derive_intervals(&events, &params(&["KFF-129", "FAH-84"]));
        let kff = out.iter().find(|i| i.ticket == "KFF-129").expect("KFF-129");
        assert_eq!(kff.start, t("2026-10-20T09:00:00Z"));
        assert_eq!(kff.end, t("2026-10-20T09:30:00Z"), "no pad past the switch");
        let fah = out.iter().find(|i| i.ticket == "FAH-84").expect("FAH-84");
        assert_eq!(fah.start, t("2026-10-20T09:30:00Z"));
        assert_eq!(fah.end, t("2026-10-20T10:00:00Z"));
    }

    /// A Start and a Stop in the same millisecond: the work lasted nothing,
    /// and the `end` is the last thing the user did.
    #[test]
    fn a_stop_in_the_same_instant_ends_the_span_and_the_work() {
        let start = manual("zbook", "2026-10-20T09:00:00Z", "KFF-129", "start");
        let stop = end("zbook", MANUAL_SESSION, "2026-10-20T09:00:00Z");
        let p = params(&["KFF-129"]);

        assert_eq!(
            current_manual(&[start.clone(), stop.clone()], "zbook"),
            None,
            "the Stop wins over the Start it shares an instant with"
        );
        let out = derive_intervals(&[start, stop], &p);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].start, out[0].end, "{out:?}");
    }

    #[test]
    fn an_unfinished_manual_span_ends_after_the_trailing_pad() {
        let events = vec![manual("zbook", "2026-10-20T09:00:00Z", "KFF-129", "start")];
        let out = derive_intervals(&events, &params(&["KFF-129"]));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].end, t("2026-10-20T09:05:00Z"));
    }

    /// S1 (a message listing more than three tickets) reads detector output;
    /// the user's own declaration never goes through the detector, so it is
    /// never dropped by it (spec 05 §2, spec 08 §Quick actions).
    #[test]
    fn manual_markers_are_not_suppressed_by_the_message_ticket_count() {
        let events: Vec<WorkEvent> = ["KFF-1", "KFF-2", "KFF-3", "KFF-4"]
            .into_iter()
            .map(|ticket| manual("zbook", "2026-10-20T09:00:00Z", ticket, "one-message"))
            .collect();
        let known = ["KFF-1", "KFF-2", "KFF-3", "KFF-4"];
        let p = params(&known);
        assert_eq!(
            verdicts(&events, &p)
                .iter()
                .map(|(_, verdict)| *verdict)
                .collect::<Vec<_>>(),
            vec![MarkerVerdict::Accepted; 4]
        );
        assert_eq!(derive_intervals(&events, &p).len(), 4);
    }

    #[test]
    fn a_manual_marker_below_the_threshold_is_not_work() {
        let mut low = manual("zbook", "2026-10-20T09:00:00Z", "KFF-129", "start");
        low.confidence = Some(0.4);
        let p = params(&["KFF-129"]);
        assert_eq!(
            verdicts(std::slice::from_ref(&low), &p),
            vec![("KFF-129".to_string(), MarkerVerdict::LowConfidence)]
        );
        assert!(derive_intervals(&[low], &p).is_empty());
    }

    #[test]
    fn current_manual_is_the_last_start_no_stop_followed() {
        let start = manual("zbook", "2026-10-20T09:00:00Z", "KFF-129", "start");
        let stop = end("zbook", MANUAL_SESSION, "2026-10-20T10:00:00Z");

        assert_eq!(
            current_manual(&[start.clone()], "zbook").map(|work| work.ticket),
            Some("KFF-129".to_string())
        );
        assert_eq!(
            current_manual(&[start.clone(), stop.clone()], "zbook"),
            None,
            "Stop working ends it"
        );
        assert_eq!(
            current_manual(
                &[
                    start.clone(),
                    stop,
                    manual("zbook", "2026-10-20T11:00:00Z", "FAH-84", "start-2"),
                ],
                "zbook"
            )
            .map(|work| work.ticket),
            Some("FAH-84".to_string()),
            "the last Start wins"
        );
        assert_eq!(
            current_manual(&[start], "laptop"),
            None,
            "another machine's declaration is not this one's"
        );
    }

    // ----- the marker report of the Work log (spec 14) --------------------

    /// The verdicts of `events`, as `(ticket, verdict)` in report order.
    fn verdicts(events: &[WorkEvent], p: &IntervalParams) -> Vec<(String, MarkerVerdict)> {
        marker_report(events, p)
            .into_iter()
            .map(|report| (report.ticket, report.verdict))
            .collect()
    }

    #[test]
    fn an_accepted_marker_carries_what_the_event_said() {
        let events = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::LinearTool,
                0.9,
                "m1",
            ),
        ];
        let reports = marker_report(&events, &params(&["KFF-129"]));
        assert_eq!(reports.len(), 1);
        let report = &reports[0];
        assert_eq!(report.verdict, MarkerVerdict::Accepted);
        assert_eq!(report.ticket, "KFF-129");
        assert_eq!(report.ts, t("2026-10-20T09:00:00Z"));
        assert_eq!(report.machine, "zbook");
        assert_eq!(report.session_id, "ses1");
        assert_eq!(report.source, Some(MarkerSource::LinearTool));
        assert_eq!(report.confidence, Some(0.9));
        assert_eq!(report.evidence.as_deref(), Some("evidence"));

        // Accepted markers are exactly the ones that started work: every one
        // of them is covered by an interval of its session and ticket.
        let intervals = derive_intervals(&events, &params(&["KFF-129"]));
        assert!(intervals.iter().any(|interval| {
            interval.ticket == report.ticket
                && interval.session_id == report.session_id
                && interval.start <= report.ts
                && report.ts < interval.end
        }));
    }

    #[test]
    fn the_report_names_the_reason_of_every_ignored_marker() {
        let tuned = |tuning: IntervalTuning| params_with(tuning, &["KFF-129", "FAH-84"]);
        // (events, the verdict of each marker in the input, in report order)
        let ignored = vec![
            activity("zbook", "ses1", "2026-10-20T09:00:00Z", Role::User, "m1"),
            // A cheap mention: below the confidence threshold.
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T08:00:00Z",
                "KFF-129",
                MarkerSource::UserMention,
                0.4,
                "m0",
            ),
            // A confident marker of a ticket the cache does not know.
            marker(
                "zbook",
                "ses1",
                None,
                "2026-10-20T09:00:00Z",
                "ZZZ-9",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
        ];
        assert_eq!(
            verdicts(&ignored, &tuned(IntervalTuning::default())),
            [
                ("KFF-129".to_owned(), MarkerVerdict::LowConfidence),
                ("ZZZ-9".to_owned(), MarkerVerdict::UnknownTicket),
            ],
            "reported oldest first, whatever the input order was"
        );

        // The same marker, once the ticket is cached, is work.
        assert_eq!(
            verdicts(
                &ignored,
                &params_with(IntervalTuning::default(), &["KFF-129", "ZZZ-9"])
            ),
            [
                ("KFF-129".to_owned(), MarkerVerdict::LowConfidence),
                ("ZZZ-9".to_owned(), MarkerVerdict::Accepted),
            ]
        );

        // A marker of a message that lists four tickets starts no work, even
        // though its own ticket is cached and confident.
        let listed = vec![
            marker(
                "zbook",
                "ses2",
                None,
                "2026-10-20T09:00:00Z",
                "KFF-129",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
            marker(
                "zbook",
                "ses2",
                None,
                "2026-10-20T09:00:00Z",
                "FAH-84",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
            marker(
                "zbook",
                "ses2",
                None,
                "2026-10-20T09:00:00Z",
                "LOG-12",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
            marker(
                "zbook",
                "ses2",
                None,
                "2026-10-20T09:00:00Z",
                "GAZ-35",
                MarkerSource::UserIntent,
                0.8,
                "m1",
            ),
        ];
        let reports = marker_report(
            &listed,
            &params_with(IntervalTuning::default(), &["KFF-129", "FAH-84", "LOG-12"]),
        );
        assert_eq!(reports.len(), 4);
        assert!(
            reports
                .iter()
                .all(|report| report.verdict == MarkerVerdict::TooManyTicketsInMessage),
            "{reports:?}"
        );
        assert!(
            reports.iter().all(|report| !report.evidence.is_none()),
            "the evidence stays readable: the user judges the detection"
        );
    }

    #[test]
    fn an_excluded_session_is_the_reason_before_the_confidence() {
        // The Autosched repo itself: the agent mentions KFF-129 while working
        // on Autosched, so the directory — not the confidence — is why the
        // marker is not work.
        let events = vec![
            in_directory(
                marker(
                    "zbook",
                    "ses_agent",
                    None,
                    "2026-10-20T09:00:00Z",
                    "KFF-129",
                    MarkerSource::UserMention,
                    0.4,
                    "m1",
                ),
                Some("/home/remys/offworld-nexus/autosched/.worktrees/T21"),
            ),
            in_directory(
                marker(
                    "zbook",
                    "ses_agent",
                    None,
                    "2026-10-20T09:00:00Z",
                    "KFF-129",
                    MarkerSource::LinearTool,
                    0.9,
                    "m2",
                ),
                Some("/home/remys/offworld-nexus/autosched/.worktrees/T21"),
            ),
        ];
        let tuning = tuning_excluding(&["/home/remys/offworld-nexus/autosched"]);
        let reports = marker_report(&events, &params_with(tuning, &["KFF-129"]));
        assert_eq!(reports.len(), 2);
        assert!(
            reports
                .iter()
                .all(|report| report.verdict == MarkerVerdict::ExcludedDirectory),
            "{reports:?}"
        );
        assert_eq!(
            reports[0].directory.as_deref(),
            Some("/home/remys/offworld-nexus/autosched/.worktrees/T21"),
            "the report names the directory the marker was ignored for"
        );
    }

    #[test]
    fn a_marker_without_a_ticket_is_no_signal_at_all() {
        let mut broken = marker(
            "zbook",
            "ses1",
            None,
            "2026-10-20T09:00:00Z",
            "KFF-129",
            MarkerSource::UserIntent,
            0.8,
            "m1",
        );
        broken.ticket = None;
        assert!(marker_report(&[broken], &params(&["KFF-129"])).is_empty());
    }

    #[test]
    fn the_report_is_empty_for_events_without_markers() {
        let events = vec![activity(
            "zbook",
            "ses1",
            "2026-10-20T09:00:00Z",
            Role::User,
            "m1",
        )];
        assert!(marker_report(&events, &params(&["KFF-129"])).is_empty());
    }

    #[test]
    fn serde_round_trip_activity() {
        let line = r#"{"v":1,"id":"abc","kind":"activity","ts":"2026-10-20T09:12:03.120Z","machine":"zbook","session_id":"ses_1","parent_session_id":null,"directory":"/home/remys/dev/foo","role":"user","message_id":"m1"}"#;
        let ev = WorkEvent::from_jsonl_line(line).unwrap();
        assert_eq!(ev.kind, EventKind::Activity);
        assert_eq!(ev.role, Some(Role::User));
        let json = serde_json::to_string(&ev).unwrap();
        let back: WorkEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, back);
    }

    #[test]
    fn serde_round_trip_marker_and_end() {
        let marker_line = r#"{"v":1,"id":"abc","kind":"marker","ts":"2026-10-20T09:12:03.120Z","machine":"zbook","session_id":"ses_1","parent_session_id":null,"directory":"/x","ticket":"KFF-129","source":"linear_tool","confidence":0.9,"evidence":"excerpt","message_id":"m1"}"#;
        let ev = WorkEvent::from_jsonl_line(marker_line).unwrap();
        assert_eq!(ev.source, Some(MarkerSource::LinearTool));
        let back: WorkEvent = serde_json::from_str(&serde_json::to_string(&ev).unwrap()).unwrap();
        assert_eq!(ev, back);

        let end_line = r#"{"v":1,"id":"def","kind":"end","ts":"2026-10-20T09:12:03.120Z","machine":"zbook","session_id":"ses_1"}"#;
        let ev = WorkEvent::from_jsonl_line(end_line).unwrap();
        assert_eq!(ev.kind, EventKind::End);
        let back: WorkEvent = serde_json::from_str(&serde_json::to_string(&ev).unwrap()).unwrap();
        assert_eq!(ev, back);
    }

    #[test]
    fn serde_tolerates_unknown_fields_and_sources() {
        let line = r#"{"v":1,"id":"abc","kind":"marker","ts":"2026-10-20T09:12:03Z","machine":"zbook","session_id":"ses_1","ticket":"KFF-129","source":"future_signal","confidence":0.9,"brand_new_field":{"a":1}}"#;
        let ev = WorkEvent::from_jsonl_line(line).unwrap();
        assert_eq!(ev.source, Some(MarkerSource::Unknown));
        assert_eq!(ev.parent_session_id, None);
    }
}
