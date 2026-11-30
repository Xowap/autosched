//! What the Work log page shows, read from the database
//! (`docs/spec/14-work-log.md`).
//!
//! Everything here is a query over what the pipeline actually detected:
//! `work_interval` for the time attributed to a ticket, `work_event` for the
//! markers that started it and the signals it ignored, `issue` for the titles
//! and for the set of tickets the rules accept (spec 05 §6 rule 1). Nothing is
//! inferred from a counter kept in memory: a restarted app shows the same page.
//!
//! The day windows, the cut of the intervals at the day boundary and the ISO
//! weeks come from `autosched_core::day`; the merging of the intervals and the
//! verdict on the markers come from `autosched_core::worklog` — the same
//! functions the ingestion and the rest of the app run, so the page cannot
//! disagree with them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use autosched_core::day::{self, DayBoundary};
use autosched_core::worklog::{
    IntervalParams, IntervalTuning, MarkerReport, MarkerSource, MarkerVerdict, WorkEvent,
    WorkInterval, format_minutes, marker_report, merge_by_ticket, merge_ranges, wall_clock,
};
use autosched_db::repo;
use autosched_db::row::IssueRow;
use autosched_db::settings::Settings;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use sea_orm::DatabaseConnection;

use crate::issue_state::StateCatalog;
use crate::quick_actions::QuickIssue;

/// What the Work log asks the database for, and shows (spec 14 §Header).
#[derive(Clone, Debug, PartialEq)]
pub struct WorklogRequest {
    /// First day of the range.
    pub from: NaiveDate,
    /// Last day of the range, included.
    pub to: NaiveDate,
    /// A machine to restrict the page to.
    pub machine: Option<String>,
    /// Ticket search: an identifier or a title fragment, empty for everything.
    pub search: String,
}

impl WorklogRequest {
    /// Whether a row of `machine` is shown.
    fn keeps_machine(&self, machine: &str) -> bool {
        self.machine
            .as_deref()
            .is_none_or(|wanted| wanted == machine)
    }
}

/// Everything the page shows at once.
#[derive(Clone, Debug, PartialEq)]
pub struct WorklogData {
    /// The local time zone the times are shown in.
    pub tz: Tz,
    /// The first day of the range the page covers.
    pub from: NaiveDate,
    /// The last day of the range, included.
    pub to: NaiveDate,
    /// The days that carry work or an ignored signal, newest first.
    pub days: Vec<WorklogDay>,
    /// One entry per ISO week of the range, newest first: every week the range
    /// covers, whether or not one of its days carries work.
    pub weeks: Vec<WeekTotals>,
    /// Every machine that reported in the range, in name order.
    pub machines: Vec<String>,
    /// Attributed hours over the whole range.
    pub hours: f64,
    /// Wall-clock hours the range's days cover (spec 11 §1): the sum of the
    /// days' own wall clocks, so `hours > wall_hours` exactly when tickets were
    /// worked on in parallel.
    pub wall_hours: f64,
    /// How many days of the range carry work.
    pub worked_days: usize,
    /// The markers of the range's sessions and what the rules did with them,
    /// oldest first. The day rows show the ignored ones, the detail pane the
    /// markers of the ticket it describes.
    reports: Vec<MarkerReport>,
    /// Where every ticket's time came from, by day: the stored (per session)
    /// intervals of the range, cut at the day boundary.
    pieces: BTreeMap<(NaiveDate, String), Vec<SessionPiece>>,
    /// The accounts that make an identifier ambiguous (spec 13), so the
    /// ignored signals of a ticket detail can name them too.
    ambiguous: HashMap<String, Vec<String>>,
    /// The quick actions of the tickets the page lists, by identifier
    /// (`docs/spec/08-ui.md` §Quick actions): the ticket detail offers the same
    /// commands as every other page, on exactly the tickets the cache resolves
    /// to one issue. A ticket it does not resolve has none — there is nothing
    /// to write to.
    quick: HashMap<String, QuickIssue>,
}

/// An inclusive range of local days, as the page's range control hands it over
/// ([`crate::views::range`]).
pub use crate::views::range::DateRange;

/// One day of the range that carries work or an ignored signal.
#[derive(Clone, Debug, PartialEq)]
pub struct WorklogDay {
    /// The day, as the boundary names it (04:00 to 04:00 by default).
    pub date: NaiveDate,
    /// Start of its window, for the timeline.
    pub start: DateTime<Utc>,
    /// End of its window.
    pub end: DateTime<Utc>,
    /// The tickets worked on, most time first.
    pub tickets: Vec<WorklogTicket>,
    /// The signals of the day the rules ignored and no listed ticket owns,
    /// oldest first.
    pub ignored: Vec<IgnoredSignal>,
    /// Hours attributed to the day's tickets, summed: a ticket worked on in
    /// parallel with another is credited its own time (Full attribution,
    /// spec 05 §6 step 6), which is what "worked hours" means everywhere else
    /// in the app.
    pub hours: f64,
    /// Wall-clock hours the day's tickets cover: the union of the day's
    /// intervals, whichever ticket they belong to (spec 11 §1 steps 2 and 4).
    /// It is the time that actually passed, so it is smaller than [`Self::hours`]
    /// as soon as two tickets were worked on at once.
    pub wall_hours: f64,
}

impl WorklogDay {
    /// Whether the day has time attributed to a ticket.
    pub fn has_work(&self) -> bool {
        !self.tickets.is_empty()
    }
}

/// One ticket worked on in a day.
#[derive(Clone, Debug, PartialEq)]
pub struct WorklogTicket {
    /// Ticket identifier.
    pub ticket: String,
    /// Its title, when the cache knows the issue.
    pub title: Option<String>,
    /// The full name of its Linear team (`Knowledge Factory`), when the sync
    /// cached the team. `None` for a team no sync has seen.
    pub team: Option<String>,
    /// The Linear project the ticket belongs to, when it has one.
    pub project: Option<String>,
    /// The label names the cache holds for the ticket, in Linear's order.
    pub labels: Vec<String>,
    /// Hours attributed to the ticket in this day.
    pub hours: f64,
    /// The ticket's merged intervals inside the day's window, oldest first.
    pub intervals: Vec<Interval>,
}

impl WorklogTicket {
    /// The identifier and title, as one line: `KFF-129 · Seminal`.
    pub fn label(&self) -> String {
        match &self.title {
            Some(title) => format!("{} · {title}", self.ticket),
            None => self.ticket.clone(),
        }
    }
}

/// What the issue cache says about a ticket, read once for the page.
///
/// The title, the labels and the project come from the `issue` row; the full
/// team name comes from the workflow states the sync cached for the team
/// (`StateCatalog::team_name`), which is the only place it lives.
#[derive(Clone, Debug, PartialEq)]
struct TicketInfo {
    title: String,
    team: Option<String>,
    project: Option<String>,
    labels: Vec<String>,
}

impl TicketInfo {
    /// The cache's facts about `row`.
    ///
    /// A `labels_json` that is not a JSON array of strings is a bug in the
    /// cache, not a ticket without labels: the page does not guess.
    fn of_row(row: &IssueRow, states: &StateCatalog) -> Result<Self> {
        let labels: Vec<String> = serde_json::from_str(&row.labels_json).with_context(|| {
            format!(
                "issue {}: labels_json is not a JSON array of strings",
                row.identifier
            )
        })?;
        Ok(Self {
            title: row.title.clone(),
            team: row
                .account_id
                .and_then(|account_id| states.team_name(account_id, &row.team_key))
                .map(str::to_owned),
            project: row.project_name.clone(),
            labels,
        })
    }
}

/// One merged interval of a ticket: the fused `[start, end)` the report line of
/// spec 05 §6 shows, exactly as `merge_by_ticket` yields it
/// ([`autosched_core::worklog::TicketIntervals`]) — the shape the work-report
/// line and the day timeline both read.
pub type Interval = (DateTime<Utc>, DateTime<Utc>);

/// The hours `duration` stands for, as every figure of the page is expressed.
pub fn hours_of(duration: chrono::Duration) -> f64 {
    duration.num_seconds().max(0) as f64 / 3600.0
}

/// `hours` as whole minutes, never negative: the unit the totals are written in
/// (`autosched_core::worklog::format_minutes`).
pub fn minutes_of(hours: f64) -> i64 {
    (hours * 60.0).round().max(0.0) as i64
}

/// A marker the rules ignored, with the reason (spec 05 §6, spec 14).
#[derive(Clone, Debug, PartialEq)]
pub struct IgnoredSignal {
    /// What the rules did with it, which is the reason it is not work.
    pub verdict: MarkerVerdict,
    /// Ticket the marker named.
    pub ticket: String,
    /// When the marker was seen.
    pub ts: DateTime<Utc>,
    /// Machine the session ran on.
    pub machine: String,
    /// How the marker was detected.
    pub source: Option<MarkerSource>,
    /// The detector's confidence.
    pub confidence: Option<f64>,
    /// The excerpt the detector based its decision on.
    pub evidence: Option<String>,
    /// The accounts that carry `ticket` when more than one does, in candidate
    /// order (spec 13). Empty for an identifier that resolves to one issue or
    /// to none.
    pub ambiguous: Vec<String>,
}

impl IgnoredSignal {
    /// The signal of `report`, with the accounts that make its ticket
    /// ambiguous when it is (spec 13).
    fn of(report: &MarkerReport, ambiguous: &HashMap<String, Vec<String>>) -> Self {
        Self {
            verdict: report.verdict,
            ticket: report.ticket.clone(),
            ts: report.ts,
            machine: report.machine.clone(),
            source: report.source,
            confidence: report.confidence,
            evidence: report.evidence.clone(),
            ambiguous: ambiguous.get(&report.ticket).cloned().unwrap_or_default(),
        }
    }

    /// Why the signal was ignored, as the page words it (spec 14 §Ticket
    /// detail: "with the reason, so mis-detections are explainable").
    ///
    /// An identifier several accounts claim is the one case of
    /// [`MarkerVerdict::UnknownTicket`] the user can act on, so it names its
    /// candidate accounts instead of reading as a missing ticket (spec 13).
    pub fn reason(&self) -> String {
        match self.verdict {
            MarkerVerdict::Accepted => String::new(),
            MarkerVerdict::UnknownTicket if !self.ambiguous.is_empty() => {
                format!("ambiguous between {}", and_list(&self.ambiguous))
            }
            MarkerVerdict::UnknownTicket => "the ticket is not cached".to_owned(),
            MarkerVerdict::LowConfidence => "below the confidence threshold".to_owned(),
            MarkerVerdict::TooManyTicketsInMessage => {
                "the message lists too many tickets".to_owned()
            }
            MarkerVerdict::ExcludedDirectory => "the directory is excluded".to_owned(),
        }
    }
}

/// The candidate accounts of every identifier more than one account carries,
/// in candidate order (spec 13).
///
/// A candidate that cannot name its account leaves the marker without the
/// accounts that disagree, which is the only thing that makes the reason
/// readable: such an identifier is not recorded here and its markers read as
/// any other unknown ticket.
fn ambiguities(index: &repo::issues::IdentifierIndex) -> HashMap<String, Vec<String>> {
    index
        .ambiguous()
        .filter_map(|(identifier, candidates)| {
            let names: Option<Vec<String>> = candidates
                .iter()
                .map(|issue| index.account_name(issue).map(str::to_owned))
                .collect();
            names.map(|names| (identifier.to_owned(), names))
        })
        .collect()
}

/// The names as one phrase: `a`, `a and b`, `a, b and c`.
fn and_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// One cell of the Markdown report's table: a value on one line, its pipes
/// escaped so a title cannot break the row, and `—` when the cache holds
/// nothing for it (no labels, no project, a ticket Linear never cached).
fn markdown_cell(text: &str) -> String {
    let flat = text.replace(['\n', '\r'], " ");
    match flat.trim() {
        "" => "—".to_owned(),
        text => text.replace('|', "\\|"),
    }
}

/// The time of one ISO week of the range.
#[derive(Clone, Debug, PartialEq)]
pub struct WeekTotals {
    /// ISO year and week (`W43`).
    pub week: (i32, u32),
    /// Hours attributed in the week.
    pub hours: f64,
    /// Wall-clock hours its days cover ([`WorklogDay::wall_hours`], summed):
    /// the week's headline number (spec 14 §Header).
    pub wall_hours: f64,
    /// The days of the range this week holds, Monday first, each with its own
    /// totals: the cells of the week strip (spec 14 §Header).
    pub days: Vec<DayTotals>,
}

/// One day of a week strip: a date of the range and the wall clock it holds
/// (spec 14 §Header). The day's attributed sum is the day card's own, a step
/// below the strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DayTotals {
    /// The day, as the boundary names it.
    pub date: NaiveDate,
    /// Wall-clock hours it covers.
    pub wall_hours: f64,
}

impl DayTotals {
    /// The day as the strip shows it: `1h20m`, or `·` when nothing was worked
    /// on it — an empty cell says nothing was recorded, not that nothing is
    /// known.
    pub fn wall_hours_text(&self) -> String {
        match self.wall_hours > 0.0 {
            true => autosched_core::worklog::format_minutes(minutes_of(self.wall_hours)),
            false => "·".to_owned(),
        }
    }
}

impl WeekTotals {
    /// The week as the summary strip shows it: `W43`.
    pub fn label(&self) -> String {
        format!("W{}", self.week.1)
    }

    /// How many of the week's days carry work.
    pub fn worked_days(&self) -> usize {
        self.days.iter().filter(|day| day.wall_hours > 0.0).count()
    }
}

/// One session's contribution to a merged interval.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionPiece {
    /// Machine the session ran on.
    pub machine: String,
    /// Session id.
    pub session_id: String,
    /// Working directory the session reported, when its events carried one.
    pub directory: Option<String>,
    /// Start of this session's piece.
    pub start: DateTime<Utc>,
    /// End of this session's piece.
    pub end: DateTime<Utc>,
}

impl SessionPiece {
    /// The session as the detail pane names it: `zbook · ses_…`. Its own times
    /// and, when the reports carried one, its directory come after it — the
    /// pane cuts the tail of the line, and a deep directory is the tail.
    pub fn label(&self) -> String {
        format!("{} · {}", self.machine, self.session_id)
    }
}

/// A merged interval with the sessions its time came from (spec 14 §Ticket
/// detail).
#[derive(Clone, Debug, PartialEq)]
pub struct IntervalSessions {
    /// Start of the fused interval (UTC).
    pub start: DateTime<Utc>,
    /// End of the fused interval (UTC).
    pub end: DateTime<Utc>,
    /// The stored intervals it fuses, one per session, oldest first.
    pub sessions: Vec<SessionPiece>,
}

/// Everything the detail pane of the selected ticket and day shows.
#[derive(Clone, Debug, PartialEq)]
pub struct TicketDetail {
    /// Ticket identifier.
    pub ticket: String,
    /// Its title, when the cache knows the issue.
    pub title: Option<String>,
    /// The day the detail is about.
    pub date: NaiveDate,
    /// The ticket's merged intervals in that day, with their sessions.
    pub intervals: Vec<IntervalSessions>,
    /// The ticket's merged intervals over the whole range, oldest first: the
    /// report line of spec 05 §6 for the range the page shows.
    pub range_intervals: Vec<Interval>,
    /// Hours attributed to the ticket in that day.
    pub day_hours: f64,
    /// Hours attributed to the ticket over the whole range.
    pub range_hours: f64,
    /// The markers that started work on the ticket that day, oldest first.
    pub markers: Vec<MarkerReport>,
    /// The markers of that ticket the rules ignored, oldest first.
    pub ignored: Vec<IgnoredSignal>,
}

impl WorklogData {
    /// Load the page: the work intervals of the range and the events of the
    /// sessions that reported in it.
    ///
    /// The rules of spec 05 §6 are per session (a directory drops a session
    /// whole, a message batches markers), so the whole event set of those
    /// sessions is read and the rules run over it here, with the configured
    /// tuning and the identifiers that resolve to exactly one cached issue
    /// ([`repo::issues::IdentifierIndex::known`]) — the same inputs the
    /// ingestion derived the stored intervals with, so a marker that names an
    /// identifier two accounts claim is ignored here too and can say why
    /// (spec 13).
    pub async fn load(
        db: &DatabaseConnection,
        settings: &Settings,
        home: &Path,
        request: &WorklogRequest,
        now: DateTime<Utc>,
    ) -> Result<Self> {
        if request.to < request.from {
            bail!(
                "the range ends ({}) before it starts ({})",
                request.to,
                request.from
            );
        }
        let tz = settings.timezone()?;
        let boundary = settings.day_boundary()?;
        let tuning = settings.interval_tuning(home)?;
        let (start, end) = day::range_window(request.from, request.to, boundary, tz)
            .with_context(|| boundary_error(boundary, request))?;

        let intervals = repo::worklog::intervals_between(db, start, end).await?;
        let events = repo::worklog::events_of_sessions_in(db, start, end).await?;
        // One read of the issue table and the accounts that cache it, the same
        // one the ingestion derives its intervals from (spec 13): an identifier
        // two accounts carry resolves to neither, so it is not a ticket the
        // rules accept (spec 05 §6 rule 1) and the page lists its markers as
        // ambiguous rather than judging them cached.
        let index = repo::issues::IdentifierIndex::load(db).await?;
        let known: HashSet<String> = index.known().map(str::to_owned).collect();
        // The cached workflow states also carry each team's full name: the one
        // fact of a ticket the `issue` row does not hold (`team_key` only).
        let accounts = repo::accounts::linear(db).await?;
        let states = StateCatalog::load(db, &accounts).await?;
        let tickets: HashMap<String, TicketInfo> = index
            .resolved()
            .map(|(identifier, row)| Ok((identifier.to_owned(), TicketInfo::of_row(row, &states)?)))
            .collect::<Result<_>>()?;
        let ambiguous = ambiguities(&index);

        let mut data = Self::build(
            request, tz, boundary, tuning, known, tickets, ambiguous, &intervals, &events,
        )?;

        // The quick actions of the tickets the page lists (`docs/spec/08-ui.md`
        // §Quick actions): the ticket detail offers the same commands as the
        // other pages, on the rows the index resolved to exactly one issue —
        // the same rule that decides which markers are work at all.
        let config = crate::data::graph_config(db, settings).await?;
        let working =
            crate::quick_actions::working_now(db, &settings.work_reports.machine_name).await?;
        let snoozes = crate::data::active_snoozes(db, now).await?;
        let tickets: HashSet<String> = data
            .days
            .iter()
            .flat_map(|day| day.tickets.iter().map(|ticket| ticket.ticket.clone()))
            .collect();
        for ticket in tickets {
            let Some(row) = index.unique(&ticket) else {
                continue;
            };
            data.quick.insert(
                ticket,
                QuickIssue::of_row(row, &config)
                    .with_close(states.commands(
                        &row.id,
                        &row.identifier,
                        row.account_id,
                        &row.team_key,
                        row.state_id.as_deref(),
                    ))
                    .with_working(working.as_ref())
                    .with_snooze(&snoozes),
            );
        }
        Ok(data)
    }

    /// Assemble the page from what was loaded.
    ///
    /// Everything here is a function of the arguments — the figures, the days,
    /// the weeks, the verdicts — so the tests drive it without a database.
    #[allow(clippy::too_many_arguments)]
    fn build(
        request: &WorklogRequest,
        tz: Tz,
        boundary: DayBoundary,
        tuning: IntervalTuning,
        known_tickets: HashSet<String>,
        tickets: HashMap<String, TicketInfo>,
        ambiguous: HashMap<String, Vec<String>>,
        intervals: &[WorkInterval],
        events: &[WorkEvent],
    ) -> Result<Self> {
        let range = DateRange::new(request.from, request.to);

        // The machine filter is a filter on the data, not a view of it: the
        // hours, the tickets, the timeline and the ignored signals all follow
        // it, and a day left with nothing drops out of the list.
        let intervals: Vec<WorkInterval> = intervals
            .iter()
            .filter(|interval| request.keeps_machine(&interval.machine))
            .cloned()
            .collect();

        let split = day::split_by_day(&intervals, range.from, range.to, boundary, tz)
            .with_context(|| boundary_error(boundary, request))?;

        // The directory of a session is a property of its events, not of its
        // intervals (spec 01): the oldest event to carry one wins — where the
        // session ran — and every piece of that session reports it. The events
        // are loaded oldest first, so the first one seen is the oldest.
        let mut directories: HashMap<(String, String), String> = HashMap::new();
        for event in events {
            if let Some(directory) = &event.directory {
                directories
                    .entry((event.machine.clone(), event.session_id.clone()))
                    .or_insert_with(|| directory.clone());
            }
        }

        let params = IntervalParams::new(tuning, known_tickets);
        let search = Search::new(&request.search);
        let reports: Vec<MarkerReport> = marker_report(events, &params)
            .into_iter()
            .filter(|report| request.keeps_machine(&report.machine))
            .collect();

        // The ignored signals of each day. The accepted markers are the work
        // itself: they are shown on the ticket they started, never as a
        // signal.
        let mut ignored_by_day: BTreeMap<NaiveDate, Vec<IgnoredSignal>> = BTreeMap::new();
        for report in &reports {
            if report.verdict == MarkerVerdict::Accepted
                || !search.keeps(
                    &report.ticket,
                    tickets.get(&report.ticket).map(|info| info.title.as_str()),
                )
            {
                continue;
            }
            ignored_by_day
                .entry(day::day_of(report.ts, boundary, tz))
                .or_default()
                .push(IgnoredSignal::of(report, &ambiguous));
        }

        let mut pieces: BTreeMap<(NaiveDate, String), Vec<SessionPiece>> = BTreeMap::new();
        for (date, day_pieces) in &split {
            for piece in day_pieces {
                let directory = directories
                    .get(&(piece.machine.clone(), piece.session_id.clone()))
                    .cloned();
                pieces
                    .entry((*date, piece.ticket.clone()))
                    .or_default()
                    .push(SessionPiece {
                        machine: piece.machine.clone(),
                        session_id: piece.session_id.clone(),
                        directory,
                        start: piece.start,
                        end: piece.end,
                    });
            }
        }

        let mut days: Vec<WorklogDay> = Vec::new();
        for date in range.days() {
            let (start, end) = day::window(date, boundary, tz).with_context(|| {
                format!(
                    "the day boundary {} does not exist on {date}",
                    boundary.time()
                )
            })?;

            let mut rows: Vec<WorklogTicket> = Vec::new();
            let day_pieces = split.get(&date).map(Vec::as_slice).unwrap_or(&[]);
            for (ticket, ticket_intervals) in merge_by_ticket(day_pieces) {
                let info = tickets.get(&ticket);
                let title = info.map(|info| info.title.clone());
                if !search.keeps(&ticket, title.as_deref()) {
                    continue;
                }
                let intervals: Vec<Interval> = ticket_intervals;
                let hours: f64 = intervals
                    .iter()
                    .map(|(start, end)| hours_of(*end - *start))
                    .sum();
                rows.push(WorklogTicket {
                    ticket,
                    title,
                    team: info.and_then(|info| info.team.clone()),
                    project: info.and_then(|info| info.project.clone()),
                    labels: info.map(|info| info.labels.clone()).unwrap_or_default(),
                    hours,
                    intervals,
                });
            }
            // Most time first; ties broken by identifier, so the order is not
            // the map's own.
            rows.sort_by(|left, right| {
                right
                    .hours
                    .total_cmp(&left.hours)
                    .then_with(|| left.ticket.cmp(&right.ticket))
            });

            // A signal of a ticket the day lists belongs to that ticket's
            // detail; the day keeps the ones no listed ticket owns. Every
            // ignored marker is therefore readable in exactly one place, and
            // always the one a user can reach: a ticket with no work that day
            // has no detail to open.
            let listed: BTreeSet<&str> = rows.iter().map(|row| row.ticket.as_str()).collect();
            let ignored: Vec<IgnoredSignal> = ignored_by_day
                .remove(&date)
                .unwrap_or_default()
                .into_iter()
                .filter(|signal| !listed.contains(signal.ticket.as_str()))
                .collect();

            if rows.is_empty() && ignored.is_empty() {
                continue;
            }
            let hours = rows.iter().map(|ticket| ticket.hours).sum();
            // The wall clock is the union of the intervals of the tickets the
            // day lists, so it follows the same machine and search filters as
            // they do (spec 11 §1 steps 2 and 4).
            let wall_hours = hours_of(wall_clock(
                &rows
                    .iter()
                    .flat_map(|ticket| ticket.intervals.iter().copied())
                    .collect::<Vec<_>>(),
            ));
            days.push(WorklogDay {
                date,
                start,
                end,
                tickets: rows,
                ignored,
                hours,
                wall_hours,
            });
        }
        days.reverse();

        let hours = days.iter().map(|day| day.hours).sum();
        let wall_hours = days.iter().map(|day| day.wall_hours).sum();
        let worked_days = days.iter().filter(|day| day.has_work()).count();
        let weeks = week_totals(&range, &days);

        let mut machines: Vec<String> = intervals
            .iter()
            .map(|interval| interval.machine.clone())
            .chain(events.iter().map(|event| event.machine.clone()))
            .collect();
        machines.sort();
        machines.dedup();

        Ok(Self {
            tz,
            from: request.from,
            to: request.to,
            days,
            weeks,
            machines,
            hours,
            wall_hours,
            worked_days,
            reports,
            pieces,
            ambiguous,
            // Filled by [`WorklogData::load`], which is the only path that has
            // the cached rows the commands write to.
            quick: HashMap::new(),
        })
    }

    /// The quick actions of `ticket` (`docs/spec/08-ui.md` §Quick actions), or
    /// `None` when the page did not resolve it to one cached issue — a ticket
    /// the work reports name but Linear never cached has no commands, because
    /// there is nothing to write to.
    pub fn quick_issue(&self, ticket: &str) -> Option<&QuickIssue> {
        self.quick.get(ticket)
    }

    /// The page as a Markdown report (spec 14 §Copy Markdown report): the
    /// range and its totals, then one section per day that carries work, with
    /// the day's tickets in a table — identifier, title, the full team name,
    /// the project, the labels and the time attributed to the ticket.
    ///
    /// The days run oldest first, the order a report is read in, while the page
    /// itself lists the newest first. The table's times are the tickets' own
    /// shares (Full attribution, spec 05 §6 step 6), so a day's rows add up to
    /// its heading; when tickets ran in parallel, the wall clock — the time
    /// that actually passed — is named beside it (spec 11 §1).
    pub fn markdown(&self) -> String {
        let mut out = format!(
            "# Work log — {} – {}\n\n{} of wall clock over {} · {} attributed.\n",
            self.from.format("%d %b %Y"),
            self.to.format("%d %b %Y"),
            format_minutes(minutes_of(self.wall_hours)),
            crate::text::days_text(self.worked_days),
            format_minutes(minutes_of(self.hours)),
        );

        let mut days: Vec<&WorklogDay> = self.days.iter().filter(|day| day.has_work()).collect();
        days.sort_by_key(|day| day.date);
        for day in days {
            out.push_str(&format!(
                "\n## {} — {}",
                day.date.format("%A %d %B %Y"),
                format_minutes(minutes_of(day.hours))
            ));
            if minutes_of(day.wall_hours) != minutes_of(day.hours) {
                out.push_str(&format!(
                    " ({} wall clock)",
                    format_minutes(minutes_of(day.wall_hours))
                ));
            }
            out.push_str("\n\n| Ticket | Title | Team | Project | Labels | Time |\n");
            out.push_str("| --- | --- | --- | --- | --- | --- |\n");
            for ticket in &day.tickets {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} |\n",
                    markdown_cell(&ticket.ticket),
                    markdown_cell(ticket.title.as_deref().unwrap_or_default()),
                    markdown_cell(ticket.team.as_deref().unwrap_or_default()),
                    markdown_cell(ticket.project.as_deref().unwrap_or_default()),
                    markdown_cell(&ticket.labels.join(", ")),
                    format_minutes(minutes_of(ticket.hours)),
                ));
            }
        }
        out
    }

    /// The day of `date`, when the page lists one.
    pub fn day(&self, date: NaiveDate) -> Option<&WorklogDay> {
        self.days.iter().find(|day| day.date == date)
    }

    /// The detail of `ticket` in `date` (spec 14 §Ticket detail): its intervals
    /// with the sessions they come from, the markers that started the work and
    /// the signals of that ticket the rules ignored.
    ///
    /// `None` when the day or the ticket is not what the page lists: the page
    /// never describes something it does not show.
    pub fn detail(&self, date: NaiveDate, ticket: &str) -> Option<TicketDetail> {
        let day = self.day(date)?;
        let shown = day.tickets.iter().find(|row| row.ticket == ticket)?;
        let pieces = self
            .pieces
            .get(&(date, ticket.to_owned()))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let in_day = |report: &&MarkerReport| {
            report.ticket == ticket && report.ts >= day.start && report.ts < day.end
        };

        // The report line of spec 05 §6 is per ticket over a range, so the
        // day's intervals are merged again across the days of the range.
        let range_intervals = merge_ranges(
            &self
                .days
                .iter()
                .flat_map(|day| day.tickets.iter())
                .filter(|row| row.ticket == ticket)
                .flat_map(|row| row.intervals.iter().copied())
                .collect::<Vec<_>>(),
        );

        Some(TicketDetail {
            ticket: ticket.to_owned(),
            title: shown.title.clone(),
            date,
            intervals: shown
                .intervals
                .iter()
                .map(|(start, end)| IntervalSessions {
                    start: *start,
                    end: *end,
                    sessions: pieces
                        .iter()
                        .filter(|piece| piece.start < *end && *start < piece.end)
                        .cloned()
                        .collect(),
                })
                .collect(),
            range_intervals,
            day_hours: shown.hours,
            range_hours: self
                .days
                .iter()
                .flat_map(|day| day.tickets.iter())
                .filter(|row| row.ticket == ticket)
                .map(|row| row.hours)
                .sum(),
            markers: self
                .reports
                .iter()
                .filter(|report| report.verdict == MarkerVerdict::Accepted)
                .filter(in_day)
                .cloned()
                .collect(),
            ignored: self
                .reports
                .iter()
                .filter(|report| report.verdict != MarkerVerdict::Accepted)
                .filter(in_day)
                .map(|report| IgnoredSignal::of(report, &self.ambiguous))
                .collect(),
        })
    }
}

/// The ask, as one readable sentence, for the error of an impossible window.
fn boundary_error(boundary: DayBoundary, request: &WorklogRequest) -> String {
    format!(
        "the day boundary {} does not exist every day of {} … {}",
        boundary.time(),
        request.from,
        request.to
    )
}

/// The totals of every ISO week of `range`, newest first, each with one cell
/// per day of the range it holds (spec 14 §Header).
///
/// The days come from the range, not from the days that carry work: a week
/// strip shows the week as it was lived, so a weekday nobody worked reads `·`
/// instead of being missing.
fn week_totals(range: &DateRange, days: &[WorklogDay]) -> Vec<WeekTotals> {
    // The days the page lists are days of the range (`build` walks
    // `range.days()`), so one pass over the range fills every cell and every
    // total at once.
    let worked: HashMap<NaiveDate, &WorklogDay> = days.iter().map(|day| (day.date, day)).collect();
    let mut weeks: BTreeMap<(i32, u32), WeekTotals> = BTreeMap::new();
    for date in range.days() {
        let week = day::iso_week(date);
        let day = worked.get(&date).copied();
        let total = weeks.entry(week).or_insert(WeekTotals {
            week,
            hours: 0.0,
            wall_hours: 0.0,
            days: Vec::new(),
        });
        total.hours += day.map_or(0.0, |day| day.hours);
        total.wall_hours += day.map_or(0.0, |day| day.wall_hours);
        total.days.push(DayTotals {
            date,
            wall_hours: day.map_or(0.0, |day| day.wall_hours),
        });
    }
    let mut totals: Vec<WeekTotals> = weeks.into_values().collect();
    totals.reverse();
    totals
}

/// The ticket search of the header (spec 14): an identifier or a title
/// fragment, case-insensitively.
struct Search {
    needle: String,
}

impl Search {
    /// The search for `query`; an empty query keeps everything.
    fn new(query: &str) -> Self {
        Self {
            needle: query.trim().to_lowercase(),
        }
    }

    /// Whether the ticket named `identifier` with `title` is shown.
    fn keeps(&self, identifier: &str, title: Option<&str>) -> bool {
        if self.needle.is_empty() {
            return true;
        }
        identifier.to_lowercase().contains(&self.needle)
            || title.is_some_and(|title| title.to_lowercase().contains(&self.needle))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use autosched_core::worklog::{
        EventKind, MarkerSource, Role, WORK_EVENT_VERSION, WorkInterval,
    };
    use autosched_db::testing::memory_db;
    use chrono::{Datelike as _, Duration};
    use chrono_tz::Europe::Madrid;
    use sea_orm::DatabaseConnection;

    use crate::demo;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("a valid date")
    }

    fn instant(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .expect("a valid instant")
            .with_timezone(&Utc)
    }

    /// A request over `from …= to`, unfiltered.
    fn ask(from: NaiveDate, to: NaiveDate) -> WorklogRequest {
        WorklogRequest {
            from,
            to,
            machine: None,
            search: String::new(),
        }
    }

    /// The tuning of the demo settings, with no excluded directory: the tests
    /// hand it work events of their own.
    fn tuning() -> IntervalTuning {
        IntervalTuning {
            idle_gap: Duration::minutes(20),
            trailing_pad: Duration::minutes(5),
            ..IntervalTuning::default()
        }
    }

    fn interval(ticket: &str, machine: &str, start: &str, end: &str) -> WorkInterval {
        WorkInterval {
            ticket: ticket.to_owned(),
            start: instant(start),
            end: instant(end),
            session_id: format!("ses_{machine}_{ticket}"),
            machine: machine.to_owned(),
        }
    }

    /// A marker event for `ticket` in `session` on `machine`.
    fn marker(
        ticket: &str,
        machine: &str,
        session: &str,
        ts: &str,
        confidence: f64,
        directory: &str,
    ) -> WorkEvent {
        WorkEvent {
            v: WORK_EVENT_VERSION,
            id: format!("{session}-{ticket}"),
            kind: EventKind::Marker,
            ts: instant(ts),
            machine: machine.to_owned(),
            session_id: session.to_owned(),
            parent_session_id: None,
            directory: Some(directory.to_owned()),
            role: None,
            message_id: Some(format!("{session}-m1")),
            ticket: Some(ticket.to_owned()),
            source: Some(MarkerSource::UserIntent),
            confidence: Some(confidence),
            evidence: Some(format!("evidence for {ticket}")),
        }
    }

    /// A user activity event, which keeps a session's work running.
    fn activity(machine: &str, session: &str, ts: &str) -> WorkEvent {
        WorkEvent {
            v: WORK_EVENT_VERSION,
            id: format!("{session}-{ts}"),
            kind: EventKind::Activity,
            ts: instant(ts),
            machine: machine.to_owned(),
            session_id: session.to_owned(),
            parent_session_id: None,
            directory: Some("/home/remys/dev/foo".to_owned()),
            role: Some(Role::User),
            message_id: Some(format!("{session}-{ts}")),
            ticket: None,
            source: None,
            confidence: None,
            evidence: None,
        }
    }

    fn infos(rows: &[(&str, &str)]) -> HashMap<String, TicketInfo> {
        rows.iter()
            .map(|(identifier, title)| {
                (
                    (*identifier).to_owned(),
                    TicketInfo {
                        title: (*title).to_owned(),
                        team: None,
                        project: None,
                        labels: Vec::new(),
                    },
                )
            })
            .collect()
    }

    fn known(rows: &[&str]) -> HashSet<String> {
        rows.iter()
            .map(|identifier| (*identifier).to_owned())
            .collect()
    }

    /// Build the page without a database.
    fn build(
        request: &WorklogRequest,
        intervals: &[WorkInterval],
        events: &[WorkEvent],
        tickets: HashMap<String, TicketInfo>,
        known: HashSet<String>,
    ) -> WorklogData {
        WorklogData::build(
            request,
            Madrid,
            DayBoundary::default(),
            tuning(),
            known,
            tickets,
            HashMap::new(),
            intervals,
            events,
        )
        .expect("the range has a window every day")
    }

    // ----- the demo dataset, through the real query path ------------------

    async fn demo_db() -> (DatabaseConnection, Settings) {
        let db = memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");
        (db, demo::settings())
    }

    #[tokio::test]
    async fn the_page_shows_the_work_the_reports_recorded() {
        let (db, settings) = demo_db().await;
        let request = ask(demo::date() - Duration::days(20), demo::date());
        let data = WorklogData::load(
            &db,
            &settings,
            std::path::Path::new("/tmp"),
            &request,
            demo::now(),
        )
        .await
        .expect("the page loads");

        assert!(!data.days.is_empty(), "the demo dataset has work history");
        assert!(data.hours > 0.0, "and it is attributed to tickets");
        // Every machine of the demo reports, in name order (spec 14 §Header).
        assert_eq!(data.machines, ["desktop", "zbook"], "{:?}", demo::MACHINES);
        assert!(
            data.days[0].date > data.days[1].date,
            "newest day first: {:?}",
            data.days.iter().map(|day| day.date).collect::<Vec<_>>()
        );

        for day in &data.days {
            for ticket in &day.tickets {
                assert!(ticket.hours > 0.0, "{ticket:?}");
                for interval in &ticket.intervals {
                    assert!(
                        interval.0 >= day.start && interval.1 <= day.end,
                        "{} is outside the window of {}",
                        ticket.ticket,
                        day.date
                    );
                }
            }
            let hours: f64 = day.tickets.iter().map(|ticket| ticket.hours).sum();
            assert!((day.hours - hours).abs() < 1e-9);
            assert!(
                day.wall_hours <= day.hours + 1e-9,
                "the clock cannot have run longer than the sum of the shares: {day:?}"
            );
        }

        // The weeks add up to the whole range.
        let week_hours: f64 = data.weeks.iter().map(|week| week.hours).sum();
        assert!((week_hours - data.hours).abs() < 1e-6);
        assert_eq!(
            data.worked_days,
            data.days.iter().filter(|day| day.has_work()).count()
        );

        // And the detail of a ticket of a day describes it: its sessions come
        // from the stored intervals, which carry machine and session.
        let day = data.days.iter().find(|day| day.has_work()).expect("a day");
        let ticket = &day.tickets[0];
        let detail = data
            .detail(day.date, &ticket.ticket)
            .expect("the ticket is listed");
        assert_eq!(detail.day_hours, ticket.hours);
        assert!(detail.range_hours >= detail.day_hours);
        assert_eq!(detail.intervals.len(), ticket.intervals.len());
        for interval in &detail.intervals {
            assert!(
                !interval.sessions.is_empty(),
                "a stored interval names its session: {interval:?}"
            );
            for session in &interval.sessions {
                assert!(
                    session.directory.is_some(),
                    "the demo events carry a directory"
                );
            }
        }
        assert!(
            !detail.markers.is_empty(),
            "every demo interval was started by a marker"
        );
    }

    #[tokio::test]
    async fn the_demo_scenario_has_work_in_the_week_of_the_demo_instant() {
        // The `worklog` screenshot and the UI tests open on "this week": the
        // demo dataset must have work there, or the interesting page would
        // only ever be an empty state.
        let (db, settings) = demo_db().await;
        let monday =
            demo::date() - Duration::days(i64::from(demo::date().weekday().num_days_from_monday()));
        let request = ask(monday, monday + Duration::days(6));
        let data = WorklogData::load(
            &db,
            &settings,
            std::path::Path::new("/tmp"),
            &request,
            demo::now(),
        )
        .await
        .expect("the page loads");
        assert!(
            !data.days.is_empty(),
            "no day of the demo week has work: {:?}",
            data.days
        );
    }

    // ----- the figures, on hand-made work --------------------------------

    #[test]
    fn a_day_cuts_its_intervals_at_the_boundary() {
        // 2026-10-20 23:00 CEST → 2026-10-21 01:30 CEST stays on the 20th's
        // working day (spec 11 §1); 08:00 → 11:00 is the 21st's.
        let intervals = vec![
            interval(
                "KFF-1",
                "zbook",
                "2026-10-20T21:00:00Z",
                "2026-10-20T23:30:00Z",
            ),
            interval(
                "KFF-1",
                "zbook",
                "2026-10-21T06:00:00Z",
                "2026-10-21T09:00:00Z",
            ),
        ];
        let data = build(
            &ask(date(2026, 10, 20), date(2026, 10, 21)),
            &intervals,
            &[],
            infos(&[("KFF-1", "Seminal")]),
            known(&["KFF-1"]),
        );

        assert_eq!(
            data.days.iter().map(|day| day.date).collect::<Vec<_>>(),
            [date(2026, 10, 21), date(2026, 10, 20)],
            "newest first"
        );
        let night = data.day(date(2026, 10, 20)).expect("the night's day");
        assert_eq!(night.tickets[0].intervals.len(), 1);
        assert_eq!(
            night.tickets[0].intervals[0].0,
            instant("2026-10-20T21:00:00Z")
        );
        assert!((night.hours - 2.5).abs() < 1e-6);
    }

    #[test]
    fn tickets_worked_in_parallel_are_both_credited() {
        // Two sessions at once on two tickets (the user's own case): each is
        // credited its full time, and the day's total is their sum.
        let intervals = vec![
            interval(
                "KFF-1",
                "zbook",
                "2026-10-20T08:00:00Z",
                "2026-10-20T10:00:00Z",
            ),
            interval(
                "FAH-2",
                "desktop",
                "2026-10-20T09:00:00Z",
                "2026-10-20T11:00:00Z",
            ),
        ];
        let data = build(
            &ask(date(2026, 10, 20), date(2026, 10, 20)),
            &intervals,
            &[],
            infos(&[("KFF-1", "Seminal"), ("FAH-2", "Factures")]),
            known(&["KFF-1", "FAH-2"]),
        );

        let day = &data.days[0];
        assert_eq!(day.tickets.len(), 2);
        assert!((day.tickets[0].hours - 2.0).abs() < 1e-6);
        assert!((day.tickets[1].hours - 2.0).abs() < 1e-6);
        assert!(
            (day.hours - 4.0).abs() < 1e-6,
            "Full attribution counts both: {}",
            day.hours
        );
        // The clock only ran for the two hours the two intervals overlap in,
        // which is what the page shows beside the sum (spec 11 §1).
        assert!(
            (day.wall_hours - 3.0).abs() < 1e-6,
            "09:00 to 11:00 is three hours: {}",
            day.wall_hours
        );
        assert!((data.wall_hours - 3.0).abs() < 1e-6);
        assert!(
            (data.weeks[0].wall_hours - 3.0).abs() < 1e-6,
            "the week's wall clock is the sum of its days': {:?}",
            data.weeks
        );
        assert!(
            data.wall_hours < data.hours,
            "the range's wall clock is what says the total is a sum of shares"
        );
        assert_eq!(
            data.machines,
            ["desktop".to_owned(), "zbook".to_owned()],
            "the header offers both machines"
        );
    }

    #[test]
    fn a_day_without_parallel_work_has_a_wall_clock_equal_to_its_total() {
        let intervals = vec![
            interval(
                "KFF-1",
                "zbook",
                "2026-10-20T08:00:00Z",
                "2026-10-20T09:00:00Z",
            ),
            interval(
                "KFF-1",
                "zbook",
                "2026-10-20T09:00:00Z",
                "2026-10-20T10:00:00Z",
            ),
        ];
        let data = build(
            &ask(date(2026, 10, 20), date(2026, 10, 20)),
            &intervals,
            &[],
            infos(&[("KFF-1", "Seminal")]),
            known(&["KFF-1"]),
        );
        assert!((data.days[0].hours - 2.0).abs() < 1e-6);
        assert!((data.days[0].wall_hours - 2.0).abs() < 1e-6);
    }

    #[test]
    fn the_machine_filter_takes_the_rows_and_the_hours_with_it() {
        let intervals = vec![
            interval(
                "KFF-1",
                "zbook",
                "2026-10-20T08:00:00Z",
                "2026-10-20T10:00:00Z",
            ),
            interval(
                "FAH-2",
                "desktop",
                "2026-10-20T09:00:00Z",
                "2026-10-20T11:00:00Z",
            ),
        ];
        let mut request = ask(date(2026, 10, 20), date(2026, 10, 20));
        request.machine = Some("desktop".to_owned());
        let data = build(
            &request,
            &intervals,
            &[],
            infos(&[("KFF-1", "Seminal"), ("FAH-2", "Factures")]),
            known(&["KFF-1", "FAH-2"]),
        );

        assert_eq!(data.days[0].tickets.len(), 1);
        assert_eq!(data.days[0].tickets[0].ticket, "FAH-2");
        assert!((data.hours - 2.0).abs() < 1e-6);

        // A machine that reported nothing is an empty page, not an error.
        let mut request = ask(date(2026, 10, 20), date(2026, 10, 20));
        request.machine = Some("laptop".to_owned());
        let data = build(&request, &intervals, &[], HashMap::new(), known(&["KFF-1"]));
        assert!(data.days.is_empty());
    }

    #[test]
    fn the_search_keeps_the_identifier_and_the_title() {
        let intervals = vec![
            interval(
                "KFF-1",
                "zbook",
                "2026-10-20T08:00:00Z",
                "2026-10-20T10:00:00Z",
            ),
            interval(
                "FAH-2",
                "zbook",
                "2026-10-20T09:00:00Z",
                "2026-10-20T11:00:00Z",
            ),
        ];
        let tickets = infos(&[("KFF-1", "Seminal"), ("FAH-2", "Factures Primagaz")]);

        let mut request = ask(date(2026, 10, 20), date(2026, 10, 20));
        request.search = "kff".to_owned();
        let data = build(
            &request,
            &intervals,
            &[],
            tickets.clone(),
            known(&["KFF-1", "FAH-2"]),
        );
        assert_eq!(data.days[0].tickets.len(), 1);
        assert_eq!(data.days[0].tickets[0].ticket, "KFF-1");

        let mut request = ask(date(2026, 10, 20), date(2026, 10, 20));
        request.search = "primagaz".to_owned();
        let data = build(
            &request,
            &intervals,
            &[],
            tickets,
            known(&["KFF-1", "FAH-2"]),
        );
        assert_eq!(data.days[0].tickets.len(), 1);
        assert_eq!(data.days[0].tickets[0].ticket, "FAH-2");
    }

    #[test]
    fn the_markdown_report_names_every_ticket_with_its_team_project_and_labels() {
        let intervals = vec![
            interval(
                "KFF-1",
                "zbook",
                "2026-10-20T08:00:00Z",
                "2026-10-20T10:00:00Z",
            ),
            interval(
                "FAH-2",
                "desktop",
                "2026-10-20T09:00:00Z",
                "2026-10-20T11:00:00Z",
            ),
            // A second day, so the report's chronological order is checked
            // against the page's newest-first one.
            interval(
                "KFF-1",
                "zbook",
                "2026-10-21T07:00:00Z",
                "2026-10-21T08:30:00Z",
            ),
        ];
        let mut tickets = infos(&[("KFF-1", "Seminal | on-demand"), ("FAH-2", "Factures")]);
        let seminal = tickets.get_mut("KFF-1").expect("the ticket");
        seminal.team = Some("Knowledge Factory".to_owned());
        seminal.project = Some("Kerfufoo".to_owned());
        seminal.labels = vec!["backend".to_owned(), "Hard Deadline".to_owned()];

        let data = build(
            &ask(date(2026, 10, 20), date(2026, 10, 21)),
            &intervals,
            &[],
            tickets,
            known(&["KFF-1", "FAH-2"]),
        );

        let markdown = data.markdown();
        assert!(
            markdown.starts_with(
                "# Work log — 20 Oct 2026 – 21 Oct 2026\n\n\
                 4h30m of wall clock over 2 days · 5h30m attributed.\n"
            ),
            "{markdown}"
        );
        // The 20th first: the page lists the newest day first, a report reads
        // the other way round (spec 14 §Copy Markdown report).
        assert!(
            markdown.find("## Tuesday 20 October 2026").unwrap()
                < markdown.find("## Wednesday 21 October 2026").unwrap(),
            "{markdown}"
        );
        // The tickets ran in parallel on the 20th: the day's heading says the
        // clock beside the tickets' shares (spec 11 §1).
        assert!(
            markdown.contains("## Tuesday 20 October 2026 — 4h0m (3h0m wall clock)"),
            "{markdown}"
        );
        // A title's pipe is escaped, and a ticket the cache has no team,
        // project or labels for says so instead of inventing one.
        assert!(
            markdown.contains(
                "| KFF-1 | Seminal \\| on-demand | Knowledge Factory | Kerfufoo \
                 | backend, Hard Deadline | 2h0m |"
            ),
            "{markdown}"
        );
        assert!(
            markdown.contains("| FAH-2 | Factures | — | — | — | 2h0m |"),
            "{markdown}"
        );
    }

    #[test]
    fn a_day_with_only_an_ignored_signal_still_appears() {
        // No interval at all: the page would be empty, and the reason the
        // pipeline saw nothing (the ticket is not cached) has to stay visible.
        let events = vec![marker(
            "KFF-9",
            "zbook",
            "ses_1",
            "2026-10-20T08:00:00Z",
            0.8,
            "/home/remys/dev/foo",
        )];
        let data = build(
            &ask(date(2026, 10, 20), date(2026, 10, 20)),
            &[],
            &events,
            HashMap::new(),
            known(&["KFF-1"]),
        );

        assert_eq!(data.days.len(), 1);
        let day = &data.days[0];
        assert!(!day.has_work());
        assert_eq!(day.hours, 0.0);
        assert_eq!(day.ignored.len(), 1);
        assert_eq!(day.ignored[0].ticket, "KFF-9");
        assert_eq!(day.ignored[0].verdict, MarkerVerdict::UnknownTicket);
        assert_eq!(day.ignored[0].reason(), "the ticket is not cached");
        assert_eq!(data.worked_days, 0);
    }

    /// A second Linear workspace that caches a ticket the demo workspace
    /// already carries: the identifier then resolves to neither (spec 13).
    ///
    /// The ticket is one no session worked on, so the marker a test records
    /// for it cannot end up in a day's ticket list.
    async fn claim_a_ticket_twice(db: &DatabaseConnection) -> String {
        let account = repo::accounts::create_linear(
            db,
            "Personal workspace",
            autosched_db::settings::DEFAULT_LINEAR_BASE_URL,
            demo::now(),
        )
        .await
        .expect("a second Linear account");

        let worked: HashSet<String> = repo::worklog::intervals(db)
            .await
            .expect("the stored intervals")
            .into_iter()
            .map(|interval| interval.ticket)
            .collect();
        let mut issue = repo::issues::list(db)
            .await
            .expect("the cached tickets")
            .into_iter()
            .find(|issue| !worked.contains(&issue.identifier))
            .expect("the demo dataset has a ticket no session worked on");

        let identifier = issue.identifier.clone();
        // Linear UUIDs stay globally unique (spec 13); the suffix also sorts
        // the copy after the demo row, so the candidates read in a known order.
        issue.id = format!("{}~second", issue.id);
        issue.account_id = Some(account.id);
        repo::issues::upsert(db, &issue)
            .await
            .expect("the second workspace's copy of the ticket");
        identifier
    }

    #[tokio::test]
    async fn an_identifier_two_accounts_claim_is_ambiguous_and_names_them() {
        let (db, settings) = demo_db().await;
        let identifier = claim_a_ticket_twice(&db).await;

        // A confident marker naming that identifier — what the ingestion reads
        // and derives no interval from, because the identifier resolves to no
        // ticket (spec 13). A day before the demo history, so the day carries
        // the signal alone.
        let at = "2026-09-15T08:00:00Z";
        repo::worklog::insert_events(
            &db,
            &[marker(
                &identifier,
                "zbook",
                "ses_ambiguous",
                at,
                0.85,
                "/home/remys/dev/foo",
            )],
        )
        .await
        .expect("the marker");

        let wanted = date(2026, 9, 15);
        let data = WorklogData::load(
            &db,
            &settings,
            std::path::Path::new("/tmp"),
            &ask(wanted, wanted),
            demo::now(),
        )
        .await
        .expect("the page loads");

        let day = data
            .day(wanted)
            .expect("the day carries the ignored signal");
        assert!(
            day.tickets.is_empty(),
            "the identifier names no ticket, so no time is attributed to it: {day:?}"
        );
        assert_eq!(day.ignored.len(), 1, "{:?}", day.ignored);
        let signal = &day.ignored[0];
        assert_eq!(signal.ticket, identifier);
        assert_eq!(
            signal.verdict,
            MarkerVerdict::UnknownTicket,
            "the verdict is the one the ingestion reached"
        );
        assert_eq!(
            signal.ambiguous,
            ["Demo workspace", "Personal workspace"],
            "the candidates are named, in issue id order"
        );
        assert_eq!(
            signal.reason(),
            "ambiguous between Demo workspace and Personal workspace"
        );
    }

    #[test]
    fn an_ignored_signal_of_a_listed_ticket_belongs_to_its_detail() {
        // The ticket was worked on that day (a confident marker), and a cheap
        // mention of the same ticket the rules dropped: the day keeps no
        // signal for it, the detail shows it.
        let events = vec![
            activity("zbook", "ses_1", "2026-10-20T08:00:00Z"),
            marker(
                "KFF-1",
                "zbook",
                "ses_1",
                "2026-10-20T08:00:00Z",
                0.8,
                "/dev/foo",
            ),
            marker(
                "KFF-1",
                "zbook",
                "ses_2",
                "2026-10-20T12:00:00Z",
                0.4,
                "/dev/foo",
            ),
        ];
        // The stored interval names the session the events report, so the
        // detail can join the two and say where the work ran.
        let intervals = vec![WorkInterval {
            ticket: "KFF-1".to_owned(),
            start: instant("2026-10-20T08:00:00Z"),
            end: instant("2026-10-20T09:00:00Z"),
            session_id: "ses_1".to_owned(),
            machine: "zbook".to_owned(),
        }];
        let data = build(
            &ask(date(2026, 10, 20), date(2026, 10, 20)),
            &intervals,
            &events,
            infos(&[("KFF-1", "Seminal")]),
            known(&["KFF-1"]),
        );

        let day = &data.days[0];
        assert_eq!(day.tickets.len(), 1);
        assert!(
            day.ignored.is_empty(),
            "the day's list is for signals no listed ticket owns: {:?}",
            day.ignored
        );

        let detail = data.detail(day.date, "KFF-1").expect("the detail");
        assert_eq!(detail.markers.len(), 1);
        assert_eq!(detail.markers[0].verdict, MarkerVerdict::Accepted);
        assert_eq!(detail.markers[0].source, Some(MarkerSource::UserIntent));
        assert_eq!(
            detail.markers[0].evidence.as_deref(),
            Some("evidence for KFF-1")
        );
        assert_eq!(detail.ignored.len(), 1);
        assert_eq!(detail.ignored[0].verdict, MarkerVerdict::LowConfidence);
        assert_eq!(detail.ignored[0].reason(), "below the confidence threshold");

        // The sessions of the interval are named, with where they ran.
        assert_eq!(detail.intervals.len(), 1);
        assert_eq!(detail.intervals[0].sessions.len(), 1);
        assert_eq!(detail.intervals[0].sessions[0].machine, "zbook");
        assert_eq!(detail.intervals[0].sessions[0].session_id, "ses_1");
        assert_eq!(
            detail.intervals[0].sessions[0].label(),
            "zbook · ses_1",
            "the session is named by the machine it ran on and its id"
        );
        assert_eq!(
            detail.intervals[0].sessions[0].directory.as_deref(),
            Some("/home/remys/dev/foo"),
            "the directory comes from the session's events"
        );

        // The report line of spec 05 §6 is what the detail shows.
        let line =
            autosched_core::worklog::format_report_line("KFF-1", &detail.range_intervals, Madrid);
        assert_eq!(
            line, "KFF-1: worked on from [2026-10-20 10:00, 2026-10-20 11:00]  (1h0m)",
            "CEST is UTC+2 in October"
        );
    }

    #[test]
    fn a_signal_of_an_excluded_directory_says_so() {
        let events = vec![marker(
            "KFF-1",
            "zbook",
            "ses_1",
            "2026-10-20T08:00:00Z",
            0.9,
            "/home/remys/offworld-nexus/autosched",
        )];
        let mut tuning = tuning();
        tuning.exclude_directories = vec![std::path::PathBuf::from(
            "/home/remys/offworld-nexus/autosched",
        )];
        let data = WorklogData::build(
            &ask(date(2026, 10, 20), date(2026, 10, 20)),
            Madrid,
            DayBoundary::default(),
            tuning,
            known(&["KFF-1"]),
            infos(&[("KFF-1", "Seminal")]),
            HashMap::new(),
            &[],
            &events,
        )
        .expect("the range has a window");

        assert_eq!(data.days[0].ignored.len(), 1);
        assert_eq!(
            data.days[0].ignored[0].verdict,
            MarkerVerdict::ExcludedDirectory
        );
        assert_eq!(
            data.days[0].ignored[0].reason(),
            "the directory is excluded",
            "the reason names what the user can change in Settings"
        );
    }

    #[test]
    fn a_range_without_any_report_has_no_day() {
        let data = build(
            &ask(date(2026, 10, 20), date(2026, 10, 26)),
            &[],
            &[],
            HashMap::new(),
            HashSet::new(),
        );
        assert!(data.days.is_empty());
        // The strip still holds the weeks the range covers, with a cell per day
        // and nothing in them: an empty week is not the same as no week, and
        // the pages that show nothing of it decide that themselves (spec 14
        // §Header).
        assert_eq!(
            data.weeks.iter().map(WeekTotals::label).collect::<Vec<_>>(),
            ["W44", "W43"]
        );
        assert!(
            data.weeks
                .iter()
                .flat_map(|week| week.days.iter())
                .all(|day| day.wall_hours == 0.0)
        );
        assert_eq!(data.hours, 0.0);
        assert_eq!(data.worked_days, 0);
        assert!(data.detail(date(2026, 10, 20), "KFF-1").is_none());
    }

    #[test]
    fn the_weeks_are_iso_weeks_newest_first() {
        let intervals = vec![
            // Monday 2026-10-19 and Sunday 2026-10-25 are week 43; Monday
            // 2026-10-26 opens week 44.
            interval(
                "KFF-1",
                "zbook",
                "2026-10-19T08:00:00Z",
                "2026-10-19T09:00:00Z",
            ),
            interval(
                "KFF-1",
                "zbook",
                "2026-10-25T08:00:00Z",
                "2026-10-25T10:00:00Z",
            ),
            interval(
                "FAH-2",
                "zbook",
                "2026-10-26T08:00:00Z",
                "2026-10-26T09:00:00Z",
            ),
        ];
        let data = build(
            &ask(date(2026, 10, 19), date(2026, 10, 26)),
            &intervals,
            &[],
            infos(&[("KFF-1", "Seminal"), ("FAH-2", "Factures")]),
            known(&["KFF-1", "FAH-2"]),
        );

        assert_eq!(
            data.weeks.iter().map(WeekTotals::label).collect::<Vec<_>>(),
            ["W44", "W43"]
        );
        assert!((data.weeks[1].hours - 3.0).abs() < 1e-6);
        // The strip carries every day of the range, worked on or not: week 43
        // holds Monday 19 to Sunday 25, of which two days carry work.
        assert_eq!(data.weeks[1].days.len(), 7, "the seven days of week 43");
        assert_eq!(data.weeks[1].worked_days(), 2, "two of them carry work");
        assert_eq!(data.weeks[1].days[0].date, date(2026, 10, 19));
        assert!((data.weeks[1].days[0].wall_hours - 1.0).abs() < 1e-6);
        assert_eq!(data.weeks[1].days[1].wall_hours, 0.0, "a day nobody worked");
        assert_eq!(data.weeks[1].days[1].wall_hours_text(), "·");
        assert!((data.weeks[0].hours - 1.0).abs() < 1e-6);
        assert_eq!(data.weeks[0].worked_days(), 1);
        assert!((data.weeks[0].wall_hours - 1.0).abs() < 1e-6);
        assert_eq!(data.weeks[0].days[0].wall_hours_text(), "1h0m");
    }

    #[test]
    fn a_reversed_range_is_an_error() {
        // `build` windows the days it is given, so the guard lives in `load`:
        // the demo test below covers it end to end.
        assert!(
            build(
                &ask(date(2026, 10, 26), date(2026, 10, 20)),
                &[],
                &[],
                HashMap::new(),
                HashSet::new()
            )
            .days
            .is_empty()
        );
    }

    #[tokio::test]
    async fn load_refuses_a_reversed_range() {
        let (db, settings) = demo_db().await;
        let request = ask(demo::date(), demo::date() - Duration::days(3));
        let error = WorklogData::load(
            &db,
            &settings,
            std::path::Path::new("/tmp"),
            &request,
            demo::now(),
        )
        .await
        .expect_err("a range that ends before it starts");
        assert!(
            error.to_string().contains("before it starts"),
            "error was {error}"
        );
    }
}
