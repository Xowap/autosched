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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

/// Version carried by every event line; the spec contract is `v: 1`.
pub const WORK_EVENT_VERSION: u32 = 1;

/// `kind` discriminator of a [`WorkEvent`] (`awspec 05 §1`).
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
    /// A source value this build does not know about.
    #[serde(other)]
    Unknown,
}

/// A single JSONL work-report event (spec 05 §1).
///
/// Fields that are only meaningful for one `kind` are optional here; input is
/// tolerant to missing optional fields and to unknown extra fields (serde
/// ignores the latter), which keeps ingestion forward-compatible.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkEvent {
    /// Contract version (`1`).
    pub v: u32,
    /// `<sha1 hex>` identity used for dedupe (`<machine>:<id>`).
    pub id: String,
    /// Event kind discriminator.
    pub kind: EventKind,
    /// Event timestamp, RFC3339 UTC (`…Z`).
    pub ts: DateTime<Utc>,
    /// Machine (`os.hostname()` unless overridden by the plugin option).
    pub machine: String,
    /// OpenCode session id.
    pub session_id: String,
    /// Parent session id when this is a child/sub-session, else `null`.
    #[serde(default)]
    pub parent_session_id: Option<String>,
    /// Working directory of the session.
    #[serde(default)]
    pub directory: Option<String>,
    /// `user` / `assistant` for [`EventKind::Activity`].
    #[serde(default)]
    pub role: Option<Role>,
    /// Message id the event belongs to (activity and marker).
    #[serde(default)]
    pub message_id: Option<String>,
    /// Ticket identifier for [`EventKind::Marker`].
    #[serde(default)]
    pub ticket: Option<String>,
    /// Marker source for [`EventKind::Marker`].
    #[serde(default)]
    pub source: Option<MarkerSource>,
    /// Marker confidence for [`EventKind::Marker`].
    #[serde(default)]
    pub confidence: Option<f64>,
    /// Short evidence excerpt (≤ 200 chars) for [`EventKind::Marker`].
    #[serde(default)]
    pub evidence: Option<String>,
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

/// Tunables for [`derive_intervals`] (spec 05 §6).
#[derive(Debug, Clone)]
pub struct IntervalParams {
    /// Maximum gap between two attributed instants of the same run (default 20m).
    pub idle_gap: Duration,
    /// Padding added after the last instant of a run (default 5m).
    pub trailing_pad: Duration,
    /// Markers below this confidence are ignored (default 0.6).
    pub min_confidence: f64,
    /// When set, markers whose ticket is not in the set are ignored.
    pub known_tickets: Option<HashSet<String>>,
}

impl Default for IntervalParams {
    fn default() -> Self {
        Self {
            idle_gap: Duration::minutes(20),
            trailing_pad: Duration::minutes(5),
            min_confidence: 0.6,
            known_tickets: None,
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
    activities: Vec<DateTime<Utc>>,
    markers: Vec<DateTime<Utc>>,
    ends: Vec<DateTime<Utc>>,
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
            activities: Vec::new(),
            markers: Vec::new(),
            ends: Vec::new(),
            batch_index: HashMap::new(),
            batches: Vec::new(),
        }
    }

    fn latest_batch_at(&self, t: DateTime<Utc>) -> Option<&Batch> {
        self.batches.iter().rev().find(|b| b.ts <= t)
    }
}

fn marker_is_valid(e: &WorkEvent, p: &IntervalParams) -> bool {
    let Some(ticket) = e.ticket.as_deref() else {
        return false;
    };
    if e.confidence.unwrap_or(0.0) < p.min_confidence {
        return false;
    }
    if let Some(known) = &p.known_tickets
        && !known.contains(ticket)
    {
        return false;
    }
    true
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

/// Derive work intervals from raw work-report events (spec 05 §6).
///
/// Markers below `p.min_confidence` (or outside `p.known_tickets`) are ignored.
/// Per session, events are sorted by `ts`; the active tickets at time `t` are
/// the tickets of the latest marker batch at or before `t` (a batch is a set of
/// markers sharing one message id). A session with no marker of its own yet
/// inherits its parent's active tickets as of the child's first event.
/// Activities and markers are attributed to the active tickets; attributed
/// instants are grouped into runs whose gaps are ≤ `idle_gap` and padded by
/// `trailing_pad`, never past a ticket-set switch or an `end` event.
pub fn derive_intervals(events: &[WorkEvent], p: &IntervalParams) -> Vec<WorkInterval> {
    let mut sessions: HashMap<SessionKey, SessionAcc> = HashMap::new();

    for e in events {
        let acc = sessions
            .entry((e.machine.clone(), e.session_id.clone()))
            .or_insert_with(|| SessionAcc::new(&e.machine, &e.session_id, e.ts));
        if e.ts < acc.first_ts {
            acc.first_ts = e.ts;
        }
        if acc.parent.is_none()
            && let Some(parent) = &e.parent_session_id
        {
            acc.parent = Some(parent.clone());
        }
        match e.kind {
            EventKind::Activity => acc.activities.push(e.ts),
            EventKind::End => acc.ends.push(e.ts),
            EventKind::Marker => {
                if marker_is_valid(e, p) {
                    acc.markers.push(e.ts);
                    let batch_key = e
                        .message_id
                        .clone()
                        .unwrap_or_else(|| format!("\u{0}single\u{0}{}", e.id));
                    let batch = acc.batch_index.entry(batch_key).or_insert_with(|| Batch {
                        ts: e.ts,
                        tickets: BTreeSet::new(),
                    });
                    if e.ts < batch.ts {
                        batch.ts = e.ts;
                    }
                    if let Some(ticket) = &e.ticket {
                        batch.tickets.insert(ticket.clone());
                    }
                }
            }
        }
    }

    // Sort and fold per-session data; merge batches that share a timestamp.
    for acc in sessions.values_mut() {
        acc.activities.sort();
        acc.markers.sort();
        acc.ends.sort();
        let mut raw: Vec<Batch> = acc.batch_index.drain().map(|(_, b)| b).collect();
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

    let keys: Vec<SessionKey> = sessions.keys().cloned().collect();
    let mut out: Vec<WorkInterval> = Vec::new();

    for key in &keys {
        let sd = &sessions[key];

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
            for m in &sd.markers {
                if in_segment(*m) {
                    for list in points.values_mut() {
                        list.push(*m);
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
        list.sort();
        let mut merged: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
        for (s, e) in list.drain(..) {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
                continue;
            }
            merged.push((s, e));
        }
        *list = merged;
    }
    map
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
                let secs: f64 = ivs
                    .iter()
                    .map(|(s, e)| (*e - *s).num_milliseconds() as f64 / 1000.0)
                    .sum();
                out.insert(ticket.clone(), secs / 3600.0);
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
                let div = active.len() as f64;
                let hours = (b1 - b0).num_milliseconds() as f64 / 1000.0 / 3600.0 / div;
                for ticket in active {
                    *out.entry(ticket.clone()).or_insert(0.0) += hours;
                }
            }
        }
    }

    out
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

/// Format a whole number of minutes as `3h35m` (or `35m` under one hour).
fn format_minutes(minutes: i64) -> String {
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
        let out = derive_intervals(&events, &IntervalParams::default());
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
        let out = derive_intervals(&events, &IntervalParams::default());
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
        let out = derive_intervals(&events, &IntervalParams::default());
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
        let out = derive_intervals(&events, &IntervalParams::default());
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
            // child has no marker of its own, inherits KFF-129 from parent
            activity("zbook", "child", "2026-10-20T10:00:00Z", Role::User, "c1"),
        ];
        let mut child = activity("zbook", "child", "2026-10-20T10:00:00Z", Role::User, "c1");
        child.parent_session_id = Some("parent".to_string());
        let mut events = events;
        events[2] = child;
        let out = derive_intervals(&events, &IntervalParams::default());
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
        let out = derive_intervals(&events, &IntervalParams::default());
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
        let params = IntervalParams {
            known_tickets: Some(HashSet::from(["FAH-84".to_string()])),
            ..IntervalParams::default()
        };
        assert!(derive_intervals(&events, &params).is_empty());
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
        let out = derive_intervals(&events, &IntervalParams::default());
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
