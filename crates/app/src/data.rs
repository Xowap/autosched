//! Loading what the views render.
//!
//! This is the app's *Assembler* (GoF): `autosched-db` returns rows and core
//! types, `autosched-core` holds the algorithms, and this module turns the two
//! into the data the UI works on — the issue graph of the connected accounts
//! (`docs/spec/03`, `docs/spec/13`), the working week of the settings
//! (`docs/spec/04` §Work hours) and the scheduling tree of
//! `docs/spec/04` §Inputs.
//!
//! It also owns the rows of that tree: their identity ([`RowId`]), their order
//! ([`children_by_parent`]), where a row placed in a bucket lands
//! ([`Placement`], [`priority_placement`]) and the one write of a placement
//! ([`write_placement`]) — so the tabs that move a row cannot disagree about
//! what they are writing.
//!
//! It lives in the app because it mixes several repositories with the
//! algorithms and the clock: `autosched-db` stays a persistence layer and
//! nothing else consumes the tree.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result, bail};
use autosched_core::issue::{GraphConfig, IssueGraph};
use autosched_core::schedule::{
    SchedNode, ScheduleFocusHours, SeqInfo, StrategyParams, StrategyPreset, Suggestion,
    apply_hard_deadlines, schedule, served_hours_by_ticket, served_hours_decayed,
};
use autosched_core::sequence::{self, WorkSequence};
use autosched_core::snooze::Snoozes;
use autosched_core::workhours::WorkSchedule;
use autosched_core::worklog::{
    Attribution, ManualWork, WorkInterval, worked_hours, worked_hours_between,
};
use autosched_db::position;
use autosched_db::repo::tree::ChildRef;
use autosched_db::row::{BucketRow, IssueRow, LinearAccountRow, PlacementRow};
use autosched_db::{Settings, repo};
use chrono::{DateTime, Duration, Utc};
use sea_orm::DatabaseConnection;

use crate::issue_state::StateCatalog;
use crate::quick_actions::QuickIssue;

/// Bucket id of the implicit root of the scheduling tree (spec 04: weight 1,
/// no name; database bucket ids start at 1).
const ROOT_BUCKET_ID: i64 = 0;

/// Weight of the implicit root bucket (spec 04).
const ROOT_BUCKET_WEIGHT: u32 = 1;

/// The issue-graph configuration of `docs/spec/03` for the connected accounts.
///
/// "Mine" is per account (`docs/spec/13-multi-account.md`): the viewers of the
/// Linear accounts are what the graph treats as me. A database without
/// accounts has no viewers — the first-start state, not an error; the pages
/// then say so (spec 12 §2).
pub async fn graph_config(db: &DatabaseConnection, settings: &Settings) -> Result<GraphConfig> {
    let mut config = settings.graph_config();
    config.me = repo::accounts::viewers(db).await?;
    Ok(config)
}

/// The connected Linear accounts and the account of every cached ticket
/// (`docs/spec/13-multi-account.md`).
///
/// From the app's point of view the workspaces are one (triage, buckets and
/// scheduling merge them); this is the only thing that remembers where a ticket
/// comes from, so an issue row can say so — and only when it is worth saying:
/// with a single account the tag would repeat what the identifier already
/// tells.
#[derive(Clone, Debug)]
pub struct Accounts {
    /// `linear_account.id` → its name.
    names: HashMap<i32, String>,
    /// Cached issue id → the name of the account it was synced from.
    by_issue: HashMap<String, String>,
}

impl Accounts {
    /// From the cached ticket rows and the connected accounts, already read.
    pub fn new(issues: &[IssueRow], accounts: &[LinearAccountRow]) -> Self {
        let names: HashMap<i32, String> = accounts
            .iter()
            .map(|account| (account.id, account.name.clone()))
            .collect();
        let by_issue = issues
            .iter()
            .filter_map(|row| {
                let name = names.get(&row.account_id?)?;
                Some((row.id.clone(), name.clone()))
            })
            .collect();
        Self { names, by_issue }
    }

    /// Whether any Linear account is connected (spec 12 §2 empty states).
    pub fn any(&self) -> bool {
        !self.names.is_empty()
    }

    /// The account tag of the issue `issue_id`, e.g. `Primagaz`.
    ///
    /// `None` when one account at most is configured (spec 13: "the account
    /// name as a small tag when more than one account is configured") and for a
    /// ticket cached before the accounts existed, which belongs to none.
    pub fn tag(&self, issue_id: &str) -> Option<&str> {
        if self.names.len() < 2 {
            return None;
        }
        self.by_issue.get(issue_id).map(String::as_str)
    }
}

/// The Linear facts of one cached ticket that the issue graph does not carry
/// (`docs/spec/01`): the account it was synced from, its team key and the UUID
/// of the workflow state it is in (spec 02 §Mutations).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketFacts {
    /// Linear account the ticket belongs to (spec 13).
    pub account_id: i32,
    /// Team key, e.g. `KFF`.
    pub team_key: String,
    /// Linear UUID of the workflow state, when the cache has one.
    pub state_id: Option<String>,
}

/// The facts of every ticket an account claims, by issue id.
pub fn ticket_facts(issues: &[IssueRow]) -> HashMap<String, TicketFacts> {
    issues
        .iter()
        .filter_map(|issue| {
            Some((
                issue.id.clone(),
                TicketFacts {
                    account_id: issue.account_id?,
                    team_key: issue.team_key.clone(),
                    state_id: issue.state_id.clone(),
                },
            ))
        })
        .collect()
}

/// Everything that comes from the `issue` table, read once: the cached tickets
/// (spec 01), the graph of spec 03 built from them, the Linear account each
/// comes from (spec 13) and the workflow states their commands offer
/// (spec 02 §Mutations).
struct Cache {
    /// Every cached ticket, ordered by identifier.
    issues: Vec<IssueRow>,
    /// The work sequences of the connected accounts.
    graph: IssueGraph,
    /// Where each ticket comes from.
    accounts: Accounts,
    /// The workflow states the last sync cached, per account and team.
    states: StateCatalog,
}

/// Read the `issue` table once and derive what the views render from it.
async fn load_cache(db: &DatabaseConnection, settings: &Settings) -> Result<Cache> {
    let issues = repo::issues::list(db).await?;
    let graph = repo::issues::graph_of(
        &issues,
        &repo::relations::list(db).await?,
        &graph_config(db, settings).await?,
    )?;
    let account_rows = repo::accounts::linear(db).await?;
    let accounts = Accounts::new(&issues, &account_rows);
    let states = StateCatalog::load(db, &account_rows).await?;
    Ok(Cache {
        issues,
        graph,
        accounts,
        states,
    })
}

/// The data the triage and scheduling commands work on.
pub struct Dataset {
    /// The cached issues of the configured user (spec 01), already read: the
    /// Triage tab's details pane shows their team key, description and account.
    pub issues: Vec<IssueRow>,
    /// The work sequences of the connected accounts.
    pub graph: IssueGraph,
    /// Estimated hours per issue id (spec 06); leaves that are missing fall
    /// back to the core default.
    pub estimates: HashMap<String, f64>,
    /// Worked hours per ticket identifier (spec 05).
    pub worked: HashMap<String, f64>,
    /// Root issue ids placed in a bucket.
    pub placed: HashSet<String>,
    /// Root issue ids discarded from triage.
    pub discarded: HashSet<String>,
    /// The connected Linear accounts and where each ticket comes from
    /// (spec 13): the pages say "connect Linear" instead of "nothing to do"
    /// when there are none (spec 12 §2), and their rows tag a ticket's account
    /// when several are configured.
    pub accounts: Accounts,
    /// The workflow states the last sync cached: what "Mark done" and "Mark
    /// canceled" offer (spec 02 §Mutations).
    pub states: StateCatalog,
    /// What this machine declared it is working on with **Start working**
    /// (`docs/spec/08-ui.md` §Quick actions); `None` when nothing is.
    pub working: Option<ManualWork>,
    /// The tickets snoozed until the next working morning (spec 03 §Snoozed
    /// tickets), already filtered to the ones in force at the load's `now`.
    pub snoozes: Snoozes,
}

impl Dataset {
    /// Load the whole dataset from the database and the configuration.
    pub async fn load(
        db: &DatabaseConnection,
        settings: &Settings,
        now: DateTime<Utc>,
    ) -> Result<Self> {
        let cache = load_cache(db, settings).await?;
        let (mean, _) = estimates(db).await?;
        Ok(Self {
            issues: cache.issues,
            graph: cache.graph,
            accounts: cache.accounts,
            states: cache.states,
            working: crate::quick_actions::working_now(db, &settings.work_reports.machine_name)
                .await?,
            snoozes: active_snoozes(db, now).await?,
            estimates: mean,
            worked: worked(db).await?,
            placed: repo::placements::placed_issue_ids(db)
                .await?
                .into_iter()
                .collect(),
            discarded: repo::discards::discarded_issue_ids(db)
                .await?
                .into_iter()
                .collect(),
        })
    }
}

/// The snoozes in force at `now` (spec 03 §Snoozed tickets), ready for the
/// core's predicates.
pub async fn active_snoozes(db: &DatabaseConnection, now: DateTime<Utc>) -> Result<Snoozes> {
    Ok(Snoozes::new(
        repo::snoozes::active(db, now)
            .await?
            .into_iter()
            .map(|row| (row.issue_id, row.until)),
    ))
}

/// The estimated hours of every issue, keyed by issue id, at the estimate's
/// mean and at its `p90` (spec 06): one read of the table fills both.
///
/// The scheduler needs them side by side: a soft deadline is weighed with the
/// mean and a hard one with the worst case of the work it requires, which is
/// also what the promise is measured against (spec 04 §Hard deadlines are
/// guarantees).
async fn estimates(
    db: &DatabaseConnection,
) -> Result<(HashMap<String, f64>, HashMap<String, f64>)> {
    let mut mean = HashMap::new();
    let mut p90 = HashMap::new();
    for estimate in repo::estimates::estimates(db).await? {
        mean.insert(estimate.issue_id.clone(), estimate.hours);
        p90.insert(estimate.issue_id, estimate.p90);
    }
    Ok((mean, p90))
}

/// Worked hours per ticket identifier (spec 05: the union of the work
/// intervals of a ticket).
pub async fn worked(db: &DatabaseConnection) -> Result<HashMap<String, f64>> {
    let intervals = repo::worklog::intervals(db).await?;
    Ok(worked_hours(&intervals, Attribution::Full))
}

/// Build the scheduling tree of `docs/spec/04` §Inputs from the database.
///
/// The tree mirrors the bucket tree, with the placed sequences as leaves; the
/// implicit root bucket (weight 1, no name) holds the top-level buckets and
/// the placements in the root. Sequences without an actionable head are
/// dropped, like idle sequences are excluded from scheduling (spec 03).
///
/// `now` is the instant the history decay is measured from; the caller reads
/// it from the injected [`Clock`](autosched_core::clock::Clock).
pub async fn load_sched_tree(
    db: &DatabaseConnection,
    settings: &Settings,
    params: &StrategyParams,
    now: DateTime<Utc>,
) -> Result<SchedNode> {
    BucketData::load(db, settings, now)
        .await?
        .sched_tree(params)
}

// ----- the Scheduling tab -------------------------------------------------

/// How long after a work interval ended the Scheduling tab still counts it as
/// the current work (spec 08, "Working now" banner).
const WORKING_NOW_MINUTES: i64 = 10;

/// Everything the Scheduling tab renders for one set of strategy parameters
/// (spec 08, "Scheduling tab").
#[derive(Debug, Clone, PartialEq)]
pub struct Scheduling {
    /// The suggestions of `docs/spec/04`, in rank order.
    pub suggestions: Vec<Suggestion>,
    /// The rank-1 suggestion of every strategy (spec 08, "Top pick per
    /// strategy"), in the order the strategies are offered.
    pub top_picks: Vec<TopPick>,
    /// Linear url per issue id, for "Open in Linear".
    pub urls: HashMap<String, String>,
    /// Linear project per issue id, when the ticket has one (spec 08).
    pub projects: HashMap<String, String>,
    /// The work interval that just ended, when the user is probably still on
    /// that ticket (spec 08, "Working now" banner).
    pub working_now: Option<WorkingNow>,
    /// Why nothing is schedulable; `None` whenever `suggestions` is not empty.
    pub unschedulable: Option<Unschedulable>,
    /// What this machine declared it is working on now (spec 08 §Quick
    /// actions), which the page shows above the list.
    pub working: Option<ManualWork>,
    /// The quick actions of every cached ticket, by issue id (spec 08 §Quick
    /// actions): the explanation panel acts on the suggested ticket with them.
    pub quick: HashMap<String, QuickIssue>,
}

/// What one strategy would suggest first (spec 08, "Top pick per strategy").
///
/// One per preset, plus the user's tuned parameters when they are the ones on
/// screen: strategies that agree on this pick are grouped by the UI, so this
/// stays the raw rank 1 of each strategy.
#[derive(Debug, Clone, PartialEq)]
pub struct TopPick {
    /// The preset this pick comes from; `None` for the tuned parameters, which
    /// match no preset (spec 04 §Strategies: "Custom").
    pub strategy: Option<StrategyPreset>,
    /// The suggestion this strategy would rank first.
    pub suggestion: Suggestion,
}

/// A work interval that ended less than ten minutes ago.
///
/// The derived intervals of `docs/spec/05` close a session after a gap, so an
/// interval that ended a moment ago means the user is very likely still working
/// on that ticket.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkingNow {
    /// Ticket identifier of the interval (e.g. `GAZ-103`).
    pub ticket: String,
    /// Title of the ticket, when the cache knows it.
    pub title: Option<String>,
    /// Start of the interval.
    pub start: DateTime<Utc>,
    /// End of the interval.
    pub end: DateTime<Utc>,
}

/// Why the Scheduling tab has nothing to suggest (spec 08, empty state).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unschedulable {
    /// No work sequence is placed in a bucket yet.
    NothingPlaced,
    /// Every placed sequence is idle: it has no actionable leaf (`spec 03`).
    AllIdle,
    /// Every placed sequence sits in a bucket that is killed (weight `0`) or
    /// below one.
    AllKilled,
    /// Every placed sequence's work is snoozed until the next working morning
    /// (spec 03 §Snoozed tickets).
    AllSnoozed,
    /// Several reasons at once, with their counts.
    Mixed {
        /// Placed sequences without an actionable leaf.
        idle: usize,
        /// Placed sequences below a killed bucket.
        killed: usize,
        /// Placed sequences whose only heads are snoozed.
        snoozed: usize,
    },
}

/// Load the Scheduling tab: the suggestion list for `params`, plus what the
/// view shows around it.
///
/// The rows come from the same [`BucketData`] the Work buckets tab renders, so
/// the two tabs always agree about the tree; `now` is the instant the history
/// decay and the work-hours computation are measured from, read by the caller
/// from the injected [`Clock`](autosched_core::clock::Clock).
pub async fn scheduling(
    db: &DatabaseConnection,
    settings: &Settings,
    params: &StrategyParams,
    now: DateTime<Utc>,
) -> Result<Scheduling> {
    let data = BucketData::load(db, settings, now).await?;
    let focus = ScheduleFocusHours::new(now, &data.schedule);
    let suggestions = schedule(&data.sched_tree(params)?, params, &focus);
    let top_picks = top_picks(&data, &focus, params)?;

    let unschedulable = if suggestions.is_empty() {
        Some(unschedulable_reason(&data)?)
    } else {
        None
    };

    let (urls, projects) = issue_facts(db).await?;
    Ok(Scheduling {
        working: data.working.clone(),
        quick: data.quick_issues(),
        suggestions,
        top_picks,
        urls,
        projects,
        working_now: working_now(&data.intervals, &data.graph, now),
        unschedulable,
    })
}

/// The rank-1 suggestion of every strategy the Scheduling tab offers
/// (spec 08, "Top pick per strategy").
///
/// The tree is rebuilt per strategy because the history it carries depends on
/// the parameters (the half-life and lookback of spec 04 §Strategies differ per
/// preset); the database is read once, by the caller, and each strategy is one
/// `schedule` call on the data already in memory.
///
/// A strategy with nothing to suggest contributes no pick: there is no rank 1
/// to show.
fn top_picks(
    data: &BucketData,
    focus: &ScheduleFocusHours,
    params: &StrategyParams,
) -> Result<Vec<TopPick>> {
    let mut strategies: Vec<(Option<StrategyPreset>, StrategyParams)> = StrategyPreset::ALL
        .into_iter()
        .map(|preset| (Some(preset), preset.params()))
        .collect();
    // The tuned parameters are a strategy of their own while they are the ones
    // on screen: they match no preset, so nothing else would show what they
    // pick first.
    if StrategyPreset::detect(params).is_none() {
        strategies.push((None, params.clone()));
    }

    let mut picks = Vec::with_capacity(strategies.len());
    for (strategy, params) in strategies {
        let tree = data.sched_tree(&params)?;
        if let Some(suggestion) = schedule(&tree, &params, focus).into_iter().next() {
            picks.push(TopPick {
                strategy,
                suggestion,
            });
        }
    }
    Ok(picks)
}

/// Why no sequence is schedulable, for the empty state of spec 08.
///
/// Every placement is either idle (no actionable leaf, spec 03) or below a
/// killed bucket; a placement the scheduler would have suggested is a bug in
/// the caller (it only asks when the tree came out empty) and is an error.
fn unschedulable_reason(data: &BucketData) -> Result<Unschedulable> {
    if data.placements.is_empty() {
        return Ok(Unschedulable::NothingPlaced);
    }

    let (mut idle, mut killed, mut snoozed) = (0usize, 0usize, 0usize);
    for placement in &data.placements {
        if is_killed(&data.buckets, placement.bucket_id)? {
            killed += 1;
        } else if has_actionable_head(&data.graph, &placement.issue_id, &data.snoozes) {
            bail!(
                "the scheduling tree is empty but {} is schedulable",
                placement.issue_id
            );
        } else if has_actionable_head(&data.graph, &placement.issue_id, &Snoozes::default()) {
            snoozed += 1;
        } else {
            idle += 1;
        }
    }

    let total = data.placements.len();
    Ok(if killed == total {
        Unschedulable::AllKilled
    } else if idle == total {
        Unschedulable::AllIdle
    } else if snoozed == total {
        Unschedulable::AllSnoozed
    } else {
        Unschedulable::Mixed {
            idle,
            killed,
            snoozed,
        }
    })
}

/// Whether `bucket_id` or one of its ancestors is killed (weight `0`).
///
/// A bucket the placement points at but that is not loaded is a broken
/// placement — the tree would silently drop it — so it is an error here.
fn is_killed(buckets: &[BucketRow], bucket_id: Option<i32>) -> Result<bool> {
    let mut current = bucket_id;
    while let Some(id) = current {
        let bucket = buckets
            .iter()
            .find(|bucket| bucket.id == id)
            .with_context(|| format!("a placement points at bucket {id}, which does not exist"))?;
        if bucket.weight == 0 {
            return Ok(true);
        }
        current = bucket.parent_id;
    }
    Ok(false)
}

/// Whether the sequence rooted at `root_id` has an actionable leaf the
/// scheduler could suggest (spec 03).
fn has_actionable_head(graph: &IssueGraph, root_id: &str, snoozes: &Snoozes) -> bool {
    sequence::sequence_for_root(graph, root_id).is_some_and(|sequence| {
        !sequence::heads_in_order(graph, &sequence, &HashSet::new(), snoozes).is_empty()
    })
}

/// The Linear url and the project of every cached ticket, by issue id: one
/// read of the `issue` table for the two things the Scheduling tab names
/// (spec 08).
async fn issue_facts(
    db: &DatabaseConnection,
) -> Result<(HashMap<String, String>, HashMap<String, String>)> {
    let issues = repo::issues::list(db).await?;
    let urls = issues
        .iter()
        .map(|issue| (issue.id.clone(), issue.url.clone()))
        .collect();
    Ok((urls, projects_of(&issues)))
}

/// The Linear project of every ticket that has one, by issue id.
pub fn projects_of(issues: &[IssueRow]) -> HashMap<String, String> {
    issues
        .iter()
        .filter_map(|issue| {
            Some((
                issue.id.clone(),
                issue.project_name.clone().filter(|name| !name.is_empty())?,
            ))
        })
        .collect()
}

/// The interval that ended less than [`WORKING_NOW_MINUTES`] before `now`.
///
/// An interval that is still open has not ended and is not shown.
fn working_now(
    intervals: &[WorkInterval],
    graph: &IssueGraph,
    now: DateTime<Utc>,
) -> Option<WorkingNow> {
    let window = Duration::minutes(WORKING_NOW_MINUTES);
    intervals
        .iter()
        .filter(|interval| interval.end <= now && now - interval.end < window)
        .max_by_key(|interval| interval.end)
        .map(|interval| WorkingNow {
            ticket: interval.ticket.clone(),
            title: graph
                .nodes()
                .find(|node| node.identifier == interval.ticket)
                .map(|node| node.title.clone()),
            start: interval.start,
            end: interval.end,
        })
}

/// One child of a bucket: the row and its `position` among its siblings.
#[derive(Clone, Debug, PartialEq)]
pub struct BucketChild {
    /// The child itself.
    pub row: RowId,
    /// `bucket.position` / `placement.position` (spec 01).
    pub position: f64,
}

/// Identification of one row of the bucket tree, as the Work buckets tab
/// (`docs/spec/08-ui.md`) and the tree order of `docs/spec/04` §Inputs name it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RowId {
    /// The implicit root bucket: weight 1, no name, not deletable (spec 00).
    Root,
    /// A bucket, by id.
    Bucket(i32),
    /// A placed work sequence, by the root issue id of the sequence (spec 03).
    Sequence(String),
}

/// The children of every bucket (and of the implicit root), in queue order.
///
/// Buckets and placements live in two tables but share one position space
/// (`docs/spec/04` §Inputs): every write path numbers them together
/// (`autosched_db::repo::tree`) and the migration renumbered the rows written
/// before that, so no two children of a bucket hold the same position and the
/// order has no tie to break. The two lists arrive sorted by position then id
/// (`repo::buckets::list`, `repo::placements::list`) and come buckets first, so
/// a row an older version left behind still reads deterministically.
pub fn children_by_parent(
    buckets: &[BucketRow],
    placements: &[PlacementRow],
) -> HashMap<Option<i32>, Vec<BucketChild>> {
    let mut children: HashMap<Option<i32>, Vec<BucketChild>> = HashMap::new();
    for bucket in buckets {
        children
            .entry(bucket.parent_id)
            .or_default()
            .push(BucketChild {
                row: RowId::Bucket(bucket.id),
                position: bucket.position,
            });
    }
    for placement in placements {
        children
            .entry(placement.bucket_id)
            .or_default()
            .push(BucketChild {
                row: RowId::Sequence(placement.issue_id.clone()),
                position: placement.position,
            });
    }
    for siblings in children.values_mut() {
        siblings.sort_by(|left, right| left.position.total_cmp(&right.position));
    }
    children
}

/// Where the work sequence rooted at `root_id` lands when it is placed in
/// `bucket` (`None` = the implicit root) — assigned from triage or dropped on
/// the bucket's row (`docs/spec/04` §Placement order).
///
/// The queue of a bucket is its children in `position` order (`docs/spec/04`
/// §Inputs) and [`autosched_core::schedule::insertion_index`] gives the slot:
/// just before the first sibling sequence of a strictly lower priority, child
/// buckets ignored. The [`Placement`] that comes back writes that slot — one
/// free position, or a renumbering of the bucket when its neighbours leave no
/// `f64` in their gap. `exclude` is the row a move is about: a sequence dropped
/// inside its own bucket is not one of its own neighbours.
pub fn priority_placement(
    graph: &IssueGraph,
    buckets: &[BucketRow],
    placements: &[PlacementRow],
    bucket: Option<i32>,
    exclude: Option<&RowId>,
    root_id: &str,
) -> Result<Placement> {
    let placing = priority(graph, root_id)
        .with_context(|| format!("the placed sequence {root_id} is not in the issue graph"))?;
    let by_parent = children_by_parent(buckets, placements);
    let children: Vec<&BucketChild> = by_parent
        .get(&bucket)
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .filter(|child| exclude != Some(&child.row))
        .collect();
    // One entry per child, so an index into this list names the child too (the
    // two lists are parallel).
    let siblings: Vec<(f64, Option<u8>)> = children
        .iter()
        .map(|child| match &child.row {
            RowId::Sequence(root_id) => (child.position, priority(graph, root_id)),
            // A child bucket carries no priority: the comparison ignores it.
            RowId::Bucket(_) | RowId::Root => (child.position, None),
        })
        .collect();

    // The slot the core picked, as the children it lies between: the index is
    // the core's answer itself — a position could round onto a neighbour and
    // name the wrong gap (spec 04 §Placement order).
    let index = autosched_core::schedule::insertion_index(&siblings, placing);
    Ok(Placement::at(
        bucket,
        &children,
        index,
        &RowId::Sequence(root_id.to_owned()),
    ))
}

/// How a row of the tree is written into its parent — the two writes of
/// `docs/spec/01` §positions, and the one place they are told apart.
///
/// The child buckets and the placements of a bucket share one position space
/// (`docs/spec/04` §Inputs), so a row is written either at one position none of
/// its siblings holds, or by renumbering the whole sibling list in one index
/// space when the two neighbours it lands between leave no `f64` between them.
#[derive(Clone, Debug, PartialEq)]
pub enum Placement {
    /// Write this position on the row, in `parent` (`None` = the implicit root).
    At {
        /// The bucket the row goes into.
        parent: Option<i32>,
        /// The position it takes among the children of `parent`.
        position: f64,
    },
    /// Renumber every child of `parent` as `order` — the row that moves
    /// included — with [`autosched_db::repo::tree::reorder`].
    Renumber {
        /// The bucket whose children are renumbered.
        parent: Option<i32>,
        /// Its children, in the order they take, the moved row included.
        order: Vec<RowId>,
    },
}

impl Placement {
    /// The placement of `source` at `index` among `siblings`, the children of
    /// `parent` (`index <= siblings.len()`; `siblings` does not contain
    /// `source`).
    ///
    /// [`autosched_db::position::between`] gives the midpoint of the two
    /// neighbours it lands between; when it refuses — equal or inverted
    /// neighbours, a gap no `f64` lands in — the answer is the same: the
    /// siblings are renumbered and `source` takes its slot in the new
    /// numbering, in one write.
    pub fn at(
        parent: Option<i32>,
        siblings: &[&BucketChild],
        index: usize,
        source: &RowId,
    ) -> Self {
        let prev = index
            .checked_sub(1)
            .and_then(|index| siblings.get(index))
            .map(|child| child.position);
        let next = siblings.get(index).map(|child| child.position);

        match position::between(prev, next) {
            Ok(position) => Placement::At { parent, position },
            Err(_) => {
                let mut order: Vec<RowId> =
                    siblings.iter().map(|child| child.row.clone()).collect();
                order.insert(index, source.clone());
                Placement::Renumber { parent, order }
            }
        }
    }
}

/// Write `placement` — the one write that puts a row of the tree into a bucket.
///
/// The drop of the Work buckets tab and the assignment of Triage both come
/// through here, so [`autosched_db::position::between`] running out of room
/// means one and the same thing in both tabs: renumber, through
/// [`autosched_db::repo::tree::reorder`].
pub async fn write_placement(
    db: &DatabaseConnection,
    row: &RowId,
    placement: &Placement,
    now: DateTime<Utc>,
) -> Result<()> {
    match placement {
        Placement::At { parent, position } => match row {
            RowId::Root => bail!("the implicit root cannot be moved"),
            RowId::Bucket(id) => {
                repo::buckets::move_bucket_to(db, *id, *parent, *position, now).await?;
            }
            RowId::Sequence(root_id) => {
                repo::placements::place(db, root_id, *parent, *position, now).await?;
            }
        },
        Placement::Renumber { parent, order } => {
            let order: Result<Vec<ChildRef>> = order.iter().map(child_ref).collect();
            repo::tree::reorder(db, *parent, &order?, now).await?;
        }
    }
    Ok(())
}

/// How the database names a row of the tree. The implicit root is not a child
/// of any bucket (`docs/spec/00` §Glossary), so it has no name.
fn child_ref(row: &RowId) -> Result<ChildRef> {
    Ok(match row {
        RowId::Bucket(id) => ChildRef::Bucket(*id),
        RowId::Sequence(root_id) => ChildRef::Placement(root_id.clone()),
        RowId::Root => bail!("the implicit root is never a child of a bucket"),
    })
}

/// The priority of the work sequence rooted at `root_id` (spec 04 `SeqInfo`), or
/// `None` when the root is not cached (spec 03).
fn priority(graph: &IssueGraph, root_id: &str) -> Option<u8> {
    sequence::sequence_for_root(graph, root_id)
        .map(|sequence| sequence::sequence_priority(graph, &sequence))
}

/// The rows of the bucket tree plus the issue graph and the work history every
/// row, both inspectors and the scheduling tree read.
///
/// The Work buckets tab (`docs/spec/08-ui.md` §Work buckets) renders it and the
/// Scheduling tab builds its tree from the same value, so the two tabs can
/// never disagree about the buckets, the placements or the history.
pub struct BucketData {
    /// Every bucket, ordered by position then id.
    pub buckets: Vec<BucketRow>,
    /// Every placement, ordered by bucket then position.
    pub placements: Vec<PlacementRow>,
    /// The cached issues of the configured user (spec 03).
    pub graph: IssueGraph,
    /// Estimated hours per issue id (spec 06).
    pub estimates: HashMap<String, f64>,
    /// The `p90` of those estimates, per issue id (spec 06): the worst case a
    /// hard deadline is promised against (spec 04).
    pub estimates_p90: HashMap<String, f64>,
    /// The derived work intervals (spec 05): the scheduling history, the
    /// "Working now" banner and both worked-hour maps come from this one list.
    pub intervals: Vec<WorkInterval>,
    /// Worked hours per ticket identifier, all time (spec 05).
    pub worked: HashMap<String, f64>,
    /// Worked hours per ticket identifier inside [`WORKED_WINDOW_DAYS`] (spec 08).
    pub worked_recent: HashMap<String, f64>,
    /// The working week of the configuration (spec 04 §Work hours).
    pub schedule: WorkSchedule,
    /// The connected Linear accounts and where each ticket comes from
    /// (spec 13): the rows of the tree tag them when several are configured.
    pub accounts: Accounts,
    /// The Linear project of every cached ticket, by issue id (`docs/spec/01`,
    /// `issue.project_name`): the rows and the inspectors name it when the
    /// ticket has one (spec 08).
    pub projects: HashMap<String, String>,
    /// The Linear account, team and workflow state of every cached ticket
    /// (spec 02 §Mutations): what "Mark done" / "Mark canceled" send.
    pub facts: HashMap<String, TicketFacts>,
    /// The workflow states the last sync cached.
    pub states: StateCatalog,
    /// What this machine declared it is working on (spec 08 §Quick actions).
    pub working: Option<ManualWork>,
    /// The snoozes in force at [`BucketData::now`] (spec 03 §Snoozed
    /// tickets).
    pub snoozes: Snoozes,
    /// The instant the data was loaded at.
    pub now: DateTime<Utc>,
}

/// How far back the Work buckets inspector counts worked hours
/// (spec 08 §Work buckets: "worked hours (last 14 days)").
pub const WORKED_WINDOW_DAYS: i64 = 14;

impl BucketData {
    /// Load everything the Work buckets tab shows.
    ///
    /// A configuration whose working week cannot be built is an error, not an
    /// empty tab: the deadline urgency of the inspector needs it.
    pub async fn load(
        db: &DatabaseConnection,
        settings: &Settings,
        now: DateTime<Utc>,
    ) -> Result<Self> {
        let intervals = repo::worklog::intervals(db).await?;
        let cache = load_cache(db, settings).await?;
        let from = now - Duration::days(WORKED_WINDOW_DAYS);
        let (estimates, estimates_p90) = estimates(db).await?;
        Ok(Self {
            buckets: repo::buckets::list(db).await?,
            placements: repo::placements::list(db).await?,
            graph: cache.graph,
            accounts: cache.accounts,
            projects: projects_of(&cache.issues),
            facts: ticket_facts(&cache.issues),
            states: cache.states,
            working: crate::quick_actions::working_now(db, &settings.work_reports.machine_name)
                .await?,
            snoozes: active_snoozes(db, now).await?,
            estimates,
            estimates_p90,
            worked: worked_hours(&intervals, Attribution::Full),
            worked_recent: worked_hours_between(&intervals, from, now),
            intervals,
            schedule: settings.work_schedule()?,
            now,
        })
    }

    /// The quick actions of every cached ticket, by issue id
    /// (`docs/spec/08-ui.md` §Quick actions).
    pub fn quick_issues(&self) -> HashMap<String, QuickIssue> {
        self.facts
            .iter()
            .filter_map(|(issue_id, facts)| {
                let node = self.graph.node(issue_id)?;
                Some((
                    issue_id.clone(),
                    QuickIssue::new(node, facts, self.graph.config())
                        .with_close(self.states.commands(
                            issue_id,
                            &node.identifier,
                            Some(facts.account_id),
                            &facts.team_key,
                            facts.state_id.as_deref(),
                        ))
                        .with_working(self.working.as_ref())
                        .with_snooze(&self.snoozes),
                ))
            })
            .collect()
    }

    /// The scheduling tree of `docs/spec/04` §Inputs for `params`.
    ///
    /// The hard-deadline promises are split out of their regular sequences
    /// first ([`apply_hard_deadlines`], spec 04 §Hard deadlines are
    /// guarantees), so a carrier behind unfinished siblings jumps ahead on its
    /// own and a sibling never inherits the hard date.
    pub fn sched_tree(&self, params: &StrategyParams) -> Result<SchedNode> {
        let tree = SchedNode::Bucket {
            id: ROOT_BUCKET_ID,
            name: String::new(),
            weight: ROOT_BUCKET_WEIGHT,
            children: Assembly::of(self, params).build(None)?,
        };
        // The decayed served hours per ticket, so the split can hand the promise
        // the history of the tickets it claims and leave the rest behind
        // (spec 04 §History).
        let served = served_hours_by_ticket(&self.intervals, self.now, params);
        Ok(apply_hard_deadlines(
            &self.graph,
            tree,
            &self.estimates,
            &self.estimates_p90,
            &self.worked,
            &served,
            &self.snoozes,
        ))
    }
}

/// Everything the tree assembly reads, resolved once.
struct Assembly<'a> {
    graph: &'a IssueGraph,
    params: &'a StrategyParams,
    now: DateTime<Utc>,
    estimates: &'a HashMap<String, f64>,
    estimates_p90: &'a HashMap<String, f64>,
    worked: &'a HashMap<String, f64>,
    intervals: &'a [WorkInterval],
    snoozes: &'a Snoozes,
    buckets: HashMap<i32, &'a BucketRow>,
    children: HashMap<Option<i32>, Vec<BucketChild>>,
}

impl<'a> Assembly<'a> {
    /// The assembly of `data`'s tree, with its sibling order resolved once.
    fn of(data: &'a BucketData, params: &'a StrategyParams) -> Self {
        Self {
            graph: &data.graph,
            params,
            now: data.now,
            estimates: &data.estimates,
            estimates_p90: &data.estimates_p90,
            worked: &data.worked,
            intervals: &data.intervals,
            snoozes: &data.snoozes,
            buckets: data
                .buckets
                .iter()
                .map(|bucket| (bucket.id, bucket))
                .collect(),
            children: children_by_parent(&data.buckets, &data.placements),
        }
    }
}

impl Assembly<'_> {
    /// The children of `parent` (`None` = implicit root).
    fn build(&self, parent: Option<i32>) -> Result<Vec<SchedNode>> {
        let Some(children) = self.children.get(&parent) else {
            return Ok(Vec::new());
        };

        let mut nodes = Vec::with_capacity(children.len());
        for child in children {
            match &child.row {
                RowId::Bucket(id) => {
                    let bucket = self.buckets.get(id).with_context(|| {
                        format!(
                            "bucket {id} is a child of {parent:?} but is not in the bucket list"
                        )
                    })?;
                    let weight = u32::try_from(bucket.weight).with_context(|| {
                        format!("bucket {} has weight {}", bucket.id, bucket.weight)
                    })?;
                    nodes.push(SchedNode::Bucket {
                        id: i64::from(bucket.id),
                        name: bucket.name.clone(),
                        weight,
                        children: self.build(Some(bucket.id))?,
                    });
                }
                RowId::Sequence(root_id) => {
                    if let Some(node) = self.sequence(root_id) {
                        nodes.push(node);
                    }
                }
                RowId::Root => bail!("the implicit root is never a child of a bucket"),
            }
        }
        Ok(nodes)
    }

    /// One placed sequence, or `None` when it must not appear in the tree.
    ///
    /// A placement whose root is not cached (or whose root was canceled in
    /// Linear) has no sequence anymore: spec 03 gives a canceled root no
    /// sequence at all, so the placement is skipped with a warning. A sequence
    /// without an actionable head is idle and never schedulable (spec 03), so
    /// it is skipped as well — the bucket tree of the UI keeps showing it,
    /// which is why the tree built here is the *schedulable* tree.
    fn sequence(&self, root_id: &str) -> Option<SchedNode> {
        let Some(seq) = sequence::sequence_for_root(self.graph, root_id) else {
            tracing::warn!(
                issue = root_id,
                "placement of an unknown or canceled sequence is ignored"
            );
            return None;
        };

        let mut info = SeqInfo::of(
            self.graph,
            &seq,
            self.estimates,
            self.estimates_p90,
            self.worked,
            self.snoozes,
        )?;
        // The hard-deadline promises are split out of this tree by
        // `apply_hard_deadlines` (spec 04 §Hard deadlines are guarantees).
        info.served_hours_decayed = self.served_hours(&seq);
        Some(SchedNode::Sequence(info))
    }

    /// Served hours of `seq`, decayed (spec 04 §History).
    fn served_hours(&self, seq: &WorkSequence) -> f64 {
        let tickets: HashSet<&str> = seq
            .members
            .iter()
            .filter_map(|member_id| self.graph.node(member_id))
            .map(|member| member.identifier.as_str())
            .collect();
        let intervals: Vec<(DateTime<Utc>, DateTime<Utc>)> = self
            .intervals
            .iter()
            .filter(|interval| tickets.contains(interval.ticket.as_str()))
            .map(|interval| (interval.start, interval.end))
            .collect();

        served_hours_decayed(&intervals, self.now, self.params)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::demo;
    use chrono::Duration;

    /// A database seeded with the demo dataset.
    async fn demo_db() -> DatabaseConnection {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");
        db
    }

    /// The demo settings: what a first start with the spec defaults looks
    /// like, plus this machine's name.
    fn fresh_settings() -> Settings {
        demo::settings()
    }

    /// The identifier of a tree node (buckets by name, sequences by root id).
    fn node_name<'a>(graph: &'a IssueGraph, node: &'a SchedNode) -> &'a str {
        match node {
            SchedNode::Bucket { name, .. } => name.as_str(),
            SchedNode::Sequence(info) => graph
                .node(&info.root_id)
                .expect("a seeded sequence root is cached")
                .identifier
                .as_str(),
        }
    }

    fn children_of<'a>(tree: &'a SchedNode, name: &str) -> &'a [SchedNode] {
        match tree {
            SchedNode::Bucket { children, .. } if name.is_empty() => children,
            SchedNode::Bucket { children, .. } => children
                .iter()
                .find(|child| matches!(child, SchedNode::Bucket { name: child_name, .. } if child_name == name))
                .and_then(|child| match child {
                    SchedNode::Bucket { children, .. } => Some(children.as_slice()),
                    SchedNode::Sequence(_) => None,
                })
                .expect("the bucket exists"),
            SchedNode::Sequence(_) => panic!("the root of the tree is a bucket"),
        }
    }

    /// Asserts that two hour figures are within `tolerance`.
    fn assert_close(left: f64, right: f64, tolerance: f64) {
        assert!(
            (left - right).abs() < tolerance,
            "expected {left} to be within {tolerance} of {right}"
        );
    }

    fn sequence<'a>(tree: &'a SchedNode, root: &str) -> &'a SeqInfo {
        find_sequence(tree, root).unwrap_or_else(|| panic!("sequence {root} is in the tree"))
    }

    fn find_sequence<'a>(tree: &'a SchedNode, root: &str) -> Option<&'a SeqInfo> {
        fn find<'a>(nodes: &'a [SchedNode], root: &str) -> Option<&'a SeqInfo> {
            for node in nodes {
                match node {
                    SchedNode::Bucket { children, .. } => {
                        if let Some(found) = find(children, root) {
                            return Some(found);
                        }
                    }
                    SchedNode::Sequence(info) if info.root_id == demo::issue_id(root) => {
                        return Some(info);
                    }
                    SchedNode::Sequence(_) => {}
                }
            }
            None
        }

        find(
            match tree {
                SchedNode::Bucket { children, .. } => children,
                SchedNode::Sequence(_) => std::slice::from_ref(tree),
            },
            root,
        )
    }

    /// The virtual sequence of the hard-deadline promise carried by
    /// `carrier` (spec 04 §Hard deadlines are guarantees).
    fn promise<'a>(tree: &'a SchedNode, carrier: &str) -> &'a SeqInfo {
        fn find<'a>(nodes: &'a [SchedNode], carrier: &str) -> Option<&'a SeqInfo> {
            for node in nodes {
                match node {
                    SchedNode::Bucket { children, .. } => {
                        if let Some(found) = find(children, carrier) {
                            return Some(found);
                        }
                    }
                    SchedNode::Sequence(info)
                        if info
                            .hard_set
                            .as_ref()
                            .is_some_and(|hard| hard.carrier == carrier) =>
                    {
                        return Some(info);
                    }
                    SchedNode::Sequence(_) => {}
                }
            }
            None
        }

        find(
            match tree {
                SchedNode::Bucket { children, .. } => children,
                SchedNode::Sequence(_) => std::slice::from_ref(tree),
            },
            carrier,
        )
        .unwrap_or_else(|| panic!("the promise of {carrier} is in the tree"))
    }

    /// Everything the Work buckets tab and the scheduling tree read.
    async fn bucket_data(db: &DatabaseConnection) -> BucketData {
        BucketData::load(db, &fresh_settings(), demo::now())
            .await
            .expect("the rows")
    }

    async fn demo_tree(params: &StrategyParams) -> (DatabaseConnection, IssueGraph, SchedNode) {
        let db = demo_db().await;
        let graph = load_cache(&db, &fresh_settings())
            .await
            .expect("graph")
            .graph;
        let tree = load_sched_tree(&db, &fresh_settings(), params, demo::now())
            .await
            .expect("tree");
        (db, graph, tree)
    }

    #[tokio::test]
    async fn the_graph_config_carries_the_viewers_of_the_accounts() {
        let db = demo_db().await;
        let settings = fresh_settings();

        assert!(loaded_accounts(&db).await.any());
        let config = graph_config(&db, &settings).await.expect("config");
        assert_eq!(config.me, vec![demo::USER.to_owned()]);
        assert_eq!(
            config.hard_deadline_label,
            settings.scheduling.hard_deadline_label
        );
    }

    #[tokio::test]
    async fn a_database_without_an_account_has_no_viewer_and_says_so() {
        let db = autosched_db::testing::memory_db().await;
        assert!(!loaded_accounts(&db).await.any());
        assert_eq!(
            graph_config(&db, &fresh_settings())
                .await
                .expect("config")
                .me,
            Vec::<String>::new(),
            "no account is a state, not an error"
        );
    }

    /// The row tag of spec 13 appears with the *second* account only, and names
    /// the ticket's own workspace.
    #[tokio::test]
    async fn a_ticket_is_tagged_with_its_account_only_beyond_one() {
        let db = demo_db().await;
        let root = demo::issue_id("KFF-300");

        let accounts = loaded_accounts(&db).await;
        assert!(accounts.any());
        assert_eq!(
            accounts.tag(&root),
            None,
            "one account: the tag would only repeat the identifier"
        );

        let second = autosched_db::repo::accounts::create_linear(
            &db,
            "Personal workspace",
            "https://api.linear.app/graphql",
            demo::now(),
        )
        .await
        .expect("the second account");
        let accounts = loaded_accounts(&db).await;
        assert_eq!(
            accounts.tag(&root),
            Some(demo::ACCOUNT_NAME),
            "the ticket stays with the workspace it was synced from"
        );
        assert_eq!(
            accounts.tag("an-issue-no-account-cached"),
            None,
            "a ticket no account claims has no tag"
        );

        // The ticket of the second workspace says so.
        let mut issue = autosched_db::repo::issues::get(&db, &root)
            .await
            .expect("the ticket")
            .expect("cached");
        issue.account_id = Some(second.id);
        autosched_db::repo::issues::upsert(&db, &issue)
            .await
            .expect("the ticket moves");
        let accounts = loaded_accounts(&db).await;
        assert_eq!(accounts.tag(&root), Some("Personal workspace"));
    }

    /// The account tags as the pages load them: the cached tickets and the
    /// connected accounts, read once.
    async fn loaded_accounts(db: &DatabaseConnection) -> Accounts {
        load_cache(db, &fresh_settings())
            .await
            .expect("the cache")
            .accounts
    }

    #[test]
    fn the_default_working_week_comes_from_the_settings() {
        let mut settings = Settings::default();
        settings.work_reports.machine_name = "zbook".to_owned();
        assert_eq!(
            settings.work_schedule().expect("the defaults are valid"),
            WorkSchedule::default()
        );
    }

    #[tokio::test]
    async fn a_working_week_that_cannot_be_built_is_an_error() {
        let db = demo_db().await;
        let mut settings = fresh_settings();
        settings.work_hours.end = "08:00".to_owned();

        let error = BucketData::load(&db, &settings, demo::now())
            .await
            .err()
            .expect("the working day ends before it starts");
        assert!(
            error.to_string().contains("work_hours.end"),
            "error was {error}"
        );
    }

    #[tokio::test]
    async fn the_tree_mirrors_the_buckets_and_the_placements() {
        let params = StrategyParams::default();
        let (_, graph, tree) = demo_tree(&params).await;

        let SchedNode::Bucket {
            id, name, weight, ..
        } = &tree
        else {
            panic!("the root of the tree is a bucket")
        };
        assert_eq!((*id, name.as_str(), *weight), (0, "", 1));

        // Top level: the three top-level buckets, then the root placements —
        // one queue, one position space (spec 04 §Inputs). REMY-20 is idle, so
        // it is not schedulable.
        assert_eq!(
            children_of(&tree, "")
                .iter()
                .map(|node| node_name(&graph, node))
                .collect::<Vec<_>>(),
            [
                "Clients", "Internal", "Someday", "LOG-20", "LOG-32", "REMY-5"
            ]
        );

        // `Clients` holds its two buckets, in position order.
        assert_eq!(
            children_of(&tree, "Clients")
                .iter()
                .map(|node| node_name(&graph, node))
                .collect::<Vec<_>>(),
            ["Primagaz", "Food@Home"]
        );
        let weights: Vec<u32> = children_of(&tree, "Clients")
            .iter()
            .map(|node| match node {
                SchedNode::Bucket { weight, .. } => *weight,
                SchedNode::Sequence(_) => panic!("Primagaz and Food@Home are buckets"),
            })
            .collect();
        assert_eq!(weights, [10, 10]);

        // A bucket with weight 0 stays in the tree (the UI shows it killed);
        // the scheduler drops it.
        let someday = children_of(&tree, "Someday");
        assert_eq!(someday.len(), 1);
        assert!(matches!(someday[0], SchedNode::Sequence(_)));
        assert!(!matches!(
            children_of(&tree, "Someday")[0],
            SchedNode::Bucket { .. }
        ));
    }

    #[tokio::test]
    async fn a_sequence_carries_heads_priority_deadlines_and_history() {
        let params = StrategyParams::default();
        let (_, _, tree) = demo_tree(&params).await;

        // Primagaz: the head skips the blocked GAZ-102 and the leaf assigned
        // to somebody else; remaining hours come from the estimates and the
        // worked intervals.
        let primagaz = sequence(&tree, "GAZ-100");
        assert_eq!(
            primagaz
                .heads
                .iter()
                .map(|head| head.identifier.as_str())
                .collect::<Vec<_>>(),
            ["GAZ-103"],
            "only GAZ-103 is actionable"
        );
        // GAZ-103 is estimated at 4 h and has ~1 h of derived work intervals
        // (the trailing pad of the interval derivation adds a few minutes).
        assert_close(primagaz.heads[0].remaining_hours, 3.0, 0.2);
        assert_eq!(primagaz.priority, 2);
        assert_eq!(
            primagaz.deadlines,
            vec![sequence::Deadline {
                date: demo::date() + Duration::days(14),
                hard: false
            }],
            "the soft deadline of GAZ-103"
        );
        // GAZ-102 5.0 + GAZ-103 (4.0 − its worked hours) ≈ 7.9. GAZ-100 and
        // GAZ-101 are not leaves.
        assert_close(primagaz.remaining_hours, 7.9, 0.2);
        assert!(
            primagaz.served_hours_decayed > 0.0,
            "GAZ-100, GAZ-101 and GAZ-103 have work intervals"
        );

        // Food@Home: FAH-52 is the only leaf of FAH-50 and carries the hard
        // deadline, so the split (spec 04 §Hard deadlines are guarantees) gives
        // it its own promise and the regular sequence is empty — it is not in
        // the schedulable tree anymore.
        assert!(
            find_sequence(&tree, "FAH-50").is_none(),
            "FAH-50 has no leaf left outside the promise"
        );
        let food = promise(&tree, "FAH-52");
        assert_eq!(food.heads[0].identifier, "FAH-52");
        assert_eq!(
            food.heads[0].remaining_hours, 6.0,
            "FAH-52 has no work history, so its estimate is its remaining work"
        );
        assert_eq!(
            food.deadlines,
            vec![sequence::Deadline {
                date: demo::date() + Duration::days(3),
                hard: true
            }]
        );

        // Logistics: an overdue soft deadline and a resolved blocker.
        let logistics = sequence(&tree, "LOG-20");
        assert_eq!(logistics.heads[0].identifier, "LOG-22");
        assert_eq!(
            logistics.deadlines,
            vec![sequence::Deadline {
                date: demo::date() - Duration::days(3),
                hard: false
            }]
        );

        // Kerfufoo: a canceled spike is not part of the sequence, and the
        // head follows the review state of KFF-302.
        let kerfufoo = sequence(&tree, "KFF-300");
        assert_eq!(
            kerfufoo
                .heads
                .iter()
                .map(|head| head.identifier.as_str())
                .collect::<Vec<_>>(),
            ["KFF-301", "KFF-303"],
            "KFF-302 is in review, KFF-303 follows once KFF-301 is done"
        );
    }

    #[tokio::test]
    async fn a_sequence_without_work_history_has_no_served_hours() {
        let params = StrategyParams::default();
        let (_, _, tree) = demo_tree(&params).await;
        assert_eq!(sequence(&tree, "FAH-61").served_hours_decayed, 0.0);
    }

    #[tokio::test]
    async fn the_scheduler_never_suggests_a_killed_bucket() {
        let params = StrategyParams::default();
        let (_, _, tree) = demo_tree(&params).await;
        let work_schedule = WorkSchedule::default();
        let focus = autosched_core::schedule::ScheduleFocusHours::new(demo::now(), &work_schedule);

        let suggestions = autosched_core::schedule::schedule(&tree, &params, &focus);
        assert!(!suggestions.is_empty());
        for suggestion in &suggestions {
            assert!(
                !suggestion.bucket_path.iter().any(|name| name == "Someday"),
                "{} came from a killed bucket",
                suggestion.identifier
            );
            assert_ne!(suggestion.identifier, "FAH-61");
        }
        assert!(
            suggestions
                .iter()
                .any(|suggestion| suggestion.identifier == "GAZ-103"),
            "the placed sequences are schedulable"
        );
    }

    #[tokio::test]
    async fn a_placement_of_an_unknown_sequence_is_ignored() {
        let params = StrategyParams::default();
        let (db, _, tree) = demo_tree(&params).await;

        repo::placements::append(&db, "some-issue-that-is-not-cached", None, demo::now())
            .await
            .expect("place");
        let with_stray = load_sched_tree(&db, &fresh_settings(), &params, demo::now())
            .await
            .expect("tree");

        assert_eq!(
            children_of(&with_stray, "").len(),
            children_of(&tree, "").len(),
            "the stray placement adds no node"
        );
    }

    #[tokio::test]
    async fn the_dataset_maps_discards_and_placements() {
        let db = demo_db().await;
        let dataset = Dataset::load(&db, &fresh_settings(), demo::now())
            .await
            .expect("dataset");
        assert_eq!(dataset.placed.len(), 9);
        assert_eq!(dataset.discarded.len(), 2);
        assert_eq!(dataset.estimates.len(), 28);
        assert!(dataset.worked["GAZ-100"] > 0.0);
        assert_eq!(dataset.graph.config().me, vec![demo::USER.to_owned()]);

        let triage = sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded);
        assert_eq!(triage.len(), 8);
    }

    /// A work interval over `ticket`, ending `minutes` before the demo instant.
    fn interval(ticket: &str, minutes: i64) -> WorkInterval {
        let end = demo::now() - Duration::minutes(minutes);
        WorkInterval {
            ticket: ticket.to_owned(),
            start: end - Duration::minutes(30),
            end,
            session_id: format!("ses-{ticket}"),
            machine: "laptop".to_owned(),
        }
    }

    #[tokio::test]
    async fn the_working_now_banner_needs_a_recent_interval() {
        let (_, graph, _) = demo_tree(&StrategyParams::default()).await;
        let now = demo::now();

        let recent = vec![interval("GAZ-103", 3), interval("LOG-22", 40)];
        let working = working_now(&recent, &graph, now).expect("the recent interval");
        assert_eq!(working.ticket, "GAZ-103");
        assert_eq!(
            working.title.as_deref(),
            Some("Écran de contrôle des factures"),
            "the banner names the ticket"
        );
        assert_eq!(working.end, now - Duration::minutes(3));

        // Ten minutes is the window's edge: an older interval says nothing.
        assert!(working_now(&[interval("GAZ-103", 10)], &graph, now).is_none());
        assert!(working_now(&[interval("GAZ-103", 9)], &graph, now).is_some());
        // An interval that has not ended is not "ended minutes ago".
        assert!(working_now(&[interval("GAZ-103", -5)], &graph, now).is_none());
        assert!(working_now(&[], &graph, now).is_none());
        // An interval of a ticket the cache does not know has no title.
        let unknown = working_now(&[interval("NOPE-1", 1)], &graph, now).expect("the interval");
        assert_eq!(unknown.title, None);
    }

    #[tokio::test]
    async fn nothing_placed_is_the_reason_of_an_empty_schedule() {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");

        for placement in repo::placements::list(&db).await.expect("placements") {
            repo::placements::remove(&db, &placement.issue_id)
                .await
                .expect("remove");
        }

        assert_eq!(
            unschedulable_reason(&bucket_data(&db).await).expect("a reason"),
            Unschedulable::NothingPlaced
        );
        let params = StrategyParams::default();
        let scheduling = scheduling(&db, &fresh_settings(), &params, demo::now())
            .await
            .expect("the tab");
        assert!(scheduling.suggestions.is_empty());
        assert_eq!(scheduling.unschedulable, Some(Unschedulable::NothingPlaced));
    }

    #[tokio::test]
    async fn a_killed_bucket_is_the_reason_of_an_empty_schedule() {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");

        // Move every placement into the killed `Someday` bucket.
        let someday = repo::buckets::list(&db)
            .await
            .expect("buckets")
            .into_iter()
            .find(|bucket| bucket.name == "Someday")
            .expect("the demo dataset has a killed bucket");
        assert_eq!(someday.weight, 0);
        for placement in repo::placements::list(&db).await.expect("placements") {
            repo::placements::append(&db, &placement.issue_id, Some(someday.id), demo::now())
                .await
                .expect("place");
        }

        assert_eq!(
            unschedulable_reason(&bucket_data(&db).await).expect("a reason"),
            Unschedulable::AllKilled
        );
    }

    #[tokio::test]
    async fn an_idle_placement_is_the_reason_of_an_empty_schedule() {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");

        // The only placement left is a finished ticket: its sequence has no
        // actionable leaf and is idle (spec 03).
        let completed = repo::issues::get_by_identifier(&db, "KFF-290")
            .await
            .expect("the issue row")
            .expect("the cached issue");
        for placement in repo::placements::list(&db).await.expect("placements") {
            repo::placements::remove(&db, &placement.issue_id)
                .await
                .expect("remove");
        }
        repo::placements::append(&db, &completed.id, None, demo::now())
            .await
            .expect("place");

        assert_eq!(
            unschedulable_reason(&bucket_data(&db).await).expect("a reason"),
            Unschedulable::AllIdle
        );
    }

    #[tokio::test]
    async fn a_snoozed_ticket_is_not_scheduled_until_its_morning() {
        use autosched_core::next_workday_start;

        let params = StrategyParams::default();
        let (db, _, _) = demo_tree(&params).await;
        let before = scheduling(&db, &fresh_settings(), &params, demo::now())
            .await
            .expect("the tab");
        let head = before.suggestions[0].clone();

        let schedule = fresh_settings().work_schedule().expect("the working week");
        let until = next_workday_start(demo::now(), &schedule).expect("a working morning");
        assert!(until > demo::now());
        repo::snoozes::snooze(&db, &head.issue_id, until, demo::now())
            .await
            .expect("snooze");

        let during = scheduling(&db, &fresh_settings(), &params, demo::now())
            .await
            .expect("the tab");
        assert!(
            during
                .suggestions
                .iter()
                .all(|suggestion| suggestion.issue_id != head.issue_id),
            "a snoozed ticket is not a candidate for scheduling"
        );
        assert_eq!(
            during.quick[&head.issue_id].snoozed_until,
            Some(until),
            "the page knows the end its tag shows"
        );

        // The morning after: the snooze has ended, so the ticket is back.
        let after = scheduling(
            &db,
            &fresh_settings(),
            &params,
            until + Duration::minutes(1),
        )
        .await
        .expect("the tab");
        assert!(
            after
                .suggestions
                .iter()
                .any(|suggestion| suggestion.issue_id == head.issue_id),
            "the ticket returns when its snooze ends"
        );
    }

    #[tokio::test]
    async fn a_snoozed_sequence_is_the_reason_of_an_empty_schedule() {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");

        // One placement left, and its whole sequence snoozed.
        let placements = repo::placements::list(&db).await.expect("placements");
        let kept = placements
            .first()
            .expect("the demo has placements")
            .issue_id
            .clone();
        for placement in &placements[1..] {
            repo::placements::remove(&db, &placement.issue_id)
                .await
                .expect("remove");
        }
        let until = demo::now() + Duration::hours(18);
        repo::snoozes::snooze(&db, &kept, until, demo::now())
            .await
            .expect("snooze");

        assert_eq!(
            unschedulable_reason(&bucket_data(&db).await).expect("a reason"),
            Unschedulable::AllSnoozed
        );
    }

    #[tokio::test]
    async fn every_strategy_shows_the_pick_it_would_make_first() {
        let params = StrategyParams::default();
        let (db, _, _) = demo_tree(&params).await;
        let scheduling = scheduling(&db, &fresh_settings(), &params, demo::now())
            .await
            .expect("the tab");

        // One pick per preset — "Custom" is not among them while the parameters
        // are a preset — and each pick is that strategy's rank 1.
        let strategies: Vec<_> = scheduling
            .top_picks
            .iter()
            .map(|pick| pick.strategy)
            .collect();
        assert_eq!(
            strategies,
            StrategyPreset::ALL.map(Some).to_vec(),
            "the balanced parameters add no Custom pick"
        );
        for pick in &scheduling.top_picks {
            assert_eq!(pick.suggestion.rank, 1, "a top pick is the rank 1");
        }
        assert_eq!(
            scheduling.top_picks[0].suggestion.issue_id, scheduling.suggestions[0].issue_id,
            "the pick of the strategy on screen is its first row"
        );
    }

    /// Every top pick is its own strategy's rank 1: the picks are recomputed
    /// with that strategy's parameters, never copied from the list on screen.
    #[tokio::test]
    async fn a_strategy_is_computed_with_its_own_parameters() {
        let params = StrategyParams::default();
        let (db, _, _) = demo_tree(&params).await;
        let data = bucket_data(&db).await;
        let focus = ScheduleFocusHours::new(demo::now(), &data.schedule);
        let scheduling = scheduling(&db, &fresh_settings(), &params, demo::now())
            .await
            .expect("the tab");

        for pick in &scheduling.top_picks {
            let strategy = pick.strategy.expect("Balanced is a preset");
            let tree = data.sched_tree(&strategy.params()).expect("the tree");
            let own = schedule(&tree, &strategy.params(), &focus);
            assert_eq!(
                pick.suggestion, own[0],
                "{strategy:?} must pick the rank 1 of its own plan"
            );
        }
    }

    #[tokio::test]
    async fn the_tuned_parameters_are_a_strategy_of_their_own() {
        let params = StrategyParams {
            alpha: 1.234,
            ..StrategyParams::default()
        };
        let (db, _, _) = demo_tree(&params).await;
        let scheduling = scheduling(&db, &fresh_settings(), &params, demo::now())
            .await
            .expect("the tab");

        let last = scheduling.top_picks.last().expect("a pick");
        assert_eq!(
            last.strategy, None,
            "the tuned parameters match no preset and are shown as their own strategy"
        );
        assert_eq!(last.suggestion.issue_id, scheduling.suggestions[0].issue_id);
    }

    #[tokio::test]
    async fn a_strategy_with_nothing_to_suggest_makes_no_pick() {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");
        for placement in repo::placements::list(&db).await.expect("placements") {
            repo::placements::remove(&db, &placement.issue_id)
                .await
                .expect("remove");
        }

        let scheduling = scheduling(
            &db,
            &fresh_settings(),
            &StrategyParams::default(),
            demo::now(),
        )
        .await
        .expect("the tab");

        assert!(scheduling.suggestions.is_empty());
        assert!(
            scheduling.top_picks.is_empty(),
            "an empty schedule has no rank 1 to show"
        );
    }

    #[tokio::test]
    async fn the_tree_and_the_tab_agree_about_what_is_placed() {
        let params = StrategyParams::default();
        let (db, _, _) = demo_tree(&params).await;
        let scheduling = scheduling(&db, &fresh_settings(), &params, demo::now())
            .await
            .expect("the tab");

        assert_eq!(scheduling.suggestions.len(), 14, "the demo suggestions");
        assert!(
            scheduling.unschedulable.is_none(),
            "a list with suggestions needs no reason"
        );
        assert!(
            scheduling
                .urls
                .contains_key(&scheduling.suggestions[0].issue_id),
            "every suggested ticket has its Linear url"
        );

        // The demo's hard deadline (FAH-52, Friday) is not met by the plain
        // round robin, so the *Hard deadlines* super bucket serves it first,
        // ahead of the queue (spec 04 §Hard deadlines are guarantees).
        let first = &scheduling.suggestions[0];
        assert_eq!(first.identifier, "FAH-52");
        assert!(
            first.reasons[0]
                .starts_with("In Hard deadlines: needs 9.6h (p90) of 17.5 focus hours left — "),
            "reasons: {:?}",
            first.reasons
        );
        assert_eq!(
            first.bucket_path,
            vec!["Clients".to_owned(), "Food@Home".to_owned()]
        );
        assert!(
            (first.deadline_math[0].remaining_hours - 9.6).abs() < 1e-9,
            "a hard deadline is weighed with the p90 of its work: {:?}",
            first.deadline_math[0]
        );

        // The overdue soft deadline of the logistics sequence is still the
        // reason its own row is up there.
        let overdue = scheduling
            .suggestions
            .iter()
            .find(|suggestion| suggestion.identifier == "LOG-22")
            .expect("LOG-22 is scheduled");
        assert!(
            overdue
                .deadline_math
                .iter()
                .all(|deadline| deadline.available_focus_hours == 0.0),
            "the overdue soft deadline has no focus hours left"
        );
    }

    /// A bucket row of the tests.
    fn test_bucket(id: i32, parent: Option<i32>, position: f64) -> BucketRow {
        BucketRow {
            id,
            parent_id: parent,
            name: format!("B{id}"),
            weight: 10,
            position,
            created_at: DateTime::from_timestamp(0, 0).expect("epoch"),
            updated_at: DateTime::from_timestamp(0, 0).expect("epoch"),
        }
    }

    /// A placement row of the tests.
    fn test_placement(root_id: &str, bucket: Option<i32>, position: f64) -> PlacementRow {
        PlacementRow {
            issue_id: root_id.to_owned(),
            bucket_id: bucket,
            position,
            placed_at: DateTime::from_timestamp(0, 0).expect("epoch"),
        }
    }

    /// The issue graph of the demo dataset: the placement order reads the
    /// priority of each sequence (spec 04 §Placement order).
    async fn demo_graph() -> IssueGraph {
        let db = demo_db().await;
        load_cache(&db, &fresh_settings())
            .await
            .expect("graph")
            .graph
    }

    /// The position the sequence of `identifier` is placed at among the
    /// children of the root, `buckets` + `placements` (spec 04 §Placement
    /// order).
    fn placed_at(
        graph: &IssueGraph,
        buckets: &[BucketRow],
        placements: &[PlacementRow],
        exclude: Option<&RowId>,
        identifier: &str,
    ) -> f64 {
        match priority_placement(
            graph,
            buckets,
            placements,
            None,
            exclude,
            &demo::issue_id(identifier),
        )
        .expect("the demo rows")
        {
            Placement::At { position, .. } => position,
            Placement::Renumber { .. } => panic!("the demo positions leave room"),
        }
    }

    #[tokio::test]
    async fn the_insertion_puts_a_sequence_in_its_priority_slot() {
        // KFF-300 is High (2), LOG-32 Medium (3), FAH-60 Urgent (1), GAZ-100
        // High (2), KFF-321 has no priority. The children of a bucket share one
        // position space (spec 04 §Inputs), so their neighbours are distinct.
        let graph = demo_graph().await;
        let buckets = vec![test_bucket(1, None, 1.0)];
        let placements = vec![
            test_placement(&demo::issue_id("KFF-300"), None, 2.0),
            test_placement(&demo::issue_id("LOG-32"), None, 3.0),
        ];

        // Urgent goes before the first sequence of a strictly lower priority:
        // the High. The child bucket before it stays where it is — the
        // comparison ignores a bucket.
        assert_eq!(
            placed_at(&graph, &buckets, &placements, None, "FAH-60"),
            1.5
        );
        // An equal priority keeps arrival order: after the High, before the
        // Medium.
        assert_eq!(
            placed_at(&graph, &buckets, &placements, None, "GAZ-100"),
            2.5
        );
        // No priority goes after the last child, the bucket included.
        assert_eq!(
            placed_at(&graph, &buckets, &placements, None, "KFF-321"),
            4.0
        );
    }

    #[tokio::test]
    async fn the_insertion_appends_to_an_empty_bucket() {
        let graph = demo_graph().await;
        assert_eq!(placed_at(&graph, &[], &[], None, "KFF-300"), 1.0);
    }

    /// A priority slot whose neighbours leave no `f64` between them renumbers
    /// the bucket's children instead of writing a position one of them holds
    /// (`docs/spec/01` §positions, `Error::NoSpaceBetween`).
    #[tokio::test]
    async fn a_priority_slot_without_room_renumbers_the_siblings() {
        let graph = demo_graph().await;
        // FAH-60 (Urgent) and LOG-32 (Medium) sit one `f64` step apart, so the
        // High ticket that lands between them has no free position to take.
        let placements = vec![
            test_placement(&demo::issue_id("FAH-60"), None, 2.0),
            test_placement(
                &demo::issue_id("LOG-32"),
                None,
                f64::from_bits(2.0_f64.to_bits() + 1),
            ),
        ];

        match priority_placement(
            &graph,
            &[],
            &placements,
            None,
            None,
            &demo::issue_id("GAZ-100"),
        )
        .expect("the demo rows")
        {
            Placement::At { position, .. } => panic!("{position} is not free"),
            Placement::Renumber { parent, order } => {
                assert_eq!(parent, None);
                assert_eq!(
                    order,
                    vec![
                        RowId::Sequence(demo::issue_id("FAH-60")),
                        RowId::Sequence(demo::issue_id("GAZ-100")),
                        RowId::Sequence(demo::issue_id("LOG-32")),
                    ],
                    "the High takes its slot in one index space"
                );
            }
        }
    }

    #[tokio::test]
    async fn the_insertion_ignores_the_row_it_moves() {
        // A sequence dropped inside its own bucket is not one of its own
        // neighbours: the High lands in the slot its own row left.
        let graph = demo_graph().await;
        let placements = vec![
            test_placement(&demo::issue_id("KFF-300"), None, 1.0),
            test_placement(&demo::issue_id("LOG-32"), None, 2.0),
        ];
        assert_eq!(
            placed_at(
                &graph,
                &[],
                &placements,
                Some(&RowId::Sequence(demo::issue_id("KFF-300"))),
                "KFF-300"
            ),
            1.0
        );
    }
}
