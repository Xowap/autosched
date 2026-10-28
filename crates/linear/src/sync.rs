//! `sync` and `fetch_by_identifiers`: pull Linear into the local cache.
//!
//! Both are async free functions taking the connection, the client and the
//! account they belong to — dependencies are passed in, the crate has no state
//! of its own. Everything a run remembers lives in the `setting` table per
//! account (`docs/spec/13-multi-account.md`: each account has its own client,
//! API key, viewer, cursor and unknown-identifier list), under the keys of
//! `docs/spec/02-linear-sync.md`:
//!
//! * `linear.<account>.viewer` — `{ id, name }` of the authenticated user,
//!   which is what `issue.is_mine` is computed against;
//! * `linear.<account>.last_sync` — the greatest `updatedAt` seen so far; an
//!   incremental run queries `updatedAt > last_sync - 5 minutes` (overlap for
//!   clock skew);
//! * `linear.<account>.unknown_identifiers` — identifiers Linear refused to
//!   return (deleted, or no access), with the instant they were recorded; they
//!   are not retried for 7 days.
//!
//! The run also refreshes the account row's viewer and workspace, so the
//! Settings window shows what the account really is.

use std::collections::{BTreeSet, HashMap, HashSet};

use autosched_db::repo::{accounts, issues, relations, settings};
use autosched_db::row::IssueRelationRow;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use sea_orm::DatabaseConnection;

use crate::api::{Unavailable, Viewer};
use crate::client::LinearClient;
use crate::error::{Error, Result};
use crate::model::{IssueRaw, TeamStates, WorkspaceLabel, find_label};

/// `setting` key holding the `viewer { id name }` of one account's last sync
/// (`docs/spec/13-multi-account.md`: every account has its own viewer).
pub fn viewer_key(account_id: i32) -> String {
    format!("linear.{account_id}.viewer")
}

/// `setting` key holding the greatest `updatedAt` one account's sync has seen.
///
/// Per account: two workspaces have independent histories, so a shared cursor
/// would make one account's incremental sync skip the other's issues.
pub fn last_sync_key(account_id: i32) -> String {
    format!("linear.{account_id}.last_sync")
}

/// `setting` key holding the identifiers one account's Linear could not
/// return.
pub fn unknown_identifiers_key(account_id: i32) -> String {
    format!("linear.{account_id}.unknown_identifiers")
}

/// `setting` key holding the workflow states of the teams one account's sync
/// has seen (`docs/spec/02-linear-sync.md` §Mutations).
pub fn workflow_states_key(account_id: i32) -> String {
    format!("linear.{account_id}.workflow_states")
}

/// `setting` key holding the labels of one account's workspace
/// (`docs/spec/02-linear-sync.md` §Mutations).
pub fn labels_key(account_id: i32) -> String {
    format!("linear.{account_id}.labels")
}

/// The labels of `account_id`'s workspace, as the last read cached them.
///
/// A quick action looks a label up by name here **before** asking Linear again
/// (spec 02 §Mutations: the label id is "looked up by name … and cached"); the
/// write refreshes the table when the cache does not know the name, and never
/// creates a label.
pub async fn label_catalog(
    db: &DatabaseConnection,
    account_id: i32,
) -> Result<Vec<WorkspaceLabel>> {
    Ok(settings::get(db, &labels_key(account_id))
        .await?
        .unwrap_or_default())
}

/// Read the workspace's labels from Linear and cache them.
pub async fn refresh_labels(
    db: &DatabaseConnection,
    client: &LinearClient,
    account_id: i32,
) -> Result<Vec<WorkspaceLabel>> {
    let labels = client.issue_labels().await?;
    tracing::debug!(labels = labels.len(), "cached the workspace labels");
    settings::set(db, &labels_key(account_id), &labels).await?;
    Ok(labels)
}

/// The workflow states of `account_id`'s teams, as the last sync cached them.
///
/// The pages read this to offer "Mark done" / "Mark canceled"
/// (`docs/spec/02-linear-sync.md` §Mutations); a team the sync never saw has no
/// entry, and no command is offered for its tickets.
pub async fn team_states(db: &DatabaseConnection, account_id: i32) -> Result<Vec<TeamStates>> {
    Ok(settings::get(db, &workflow_states_key(account_id))
        .await?
        .unwrap_or_default())
}

/// Overlap of the incremental cursor, for clock skew (spec 02).
const SYNC_OVERLAP: TimeDelta = TimeDelta::minutes(5);

/// How long an unknown identifier is remembered (spec 02 §5).
const UNKNOWN_IDENTIFIER_TTL: TimeDelta = TimeDelta::days(7);

/// Which cursor a sync uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// Only issues updated since the last run (minus the overlap).
    Incremental,
    /// Everything, ignoring the cursor (`autosched sync --full`).
    Full,
}

/// What one sync did.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncReport {
    /// Issues written (mine plus the closure around them).
    pub issues: usize,
    /// Relations written.
    pub relations: usize,
    /// The authenticated user the sync belongs to.
    pub viewer: Viewer,
    /// The greatest `updatedAt` this run saw, i.e. the account's `last_sync` after
    /// the run; `None` when it saw no issue at all (the cursor then stays put).
    pub last_sync: Option<DateTime<Utc>>,
}

/// What [`fetch_by_identifiers`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct FetchReport {
    /// Issues written.
    pub issues: usize,
    /// Identifiers Linear did not return, now recorded as unknown.
    pub unknown: Vec<String>,
    /// Identifiers skipped because they were recorded as unknown less than
    /// seven days ago (spec 02 §5).
    pub skipped: Vec<String>,
}

/// Sync the configured user's issues, the structure around them and their
/// relations, for one Linear `account_id` (spec 13: one client, one cursor).
///
/// `now` is the `synced_at` timestamp and the reference point of the cursor
/// arithmetic; the caller (the composition root) owns the clock.
pub async fn sync(
    db: &DatabaseConnection,
    client: &LinearClient,
    account_id: i32,
    mode: SyncMode,
    now: DateTime<Utc>,
) -> Result<SyncReport> {
    let viewer = client.viewer().await?;
    settings::set(db, &viewer_key(account_id), &viewer).await?;
    // The account row keeps the workspace and user the last sync saw, so the
    // Settings window shows what the account really is (spec 12 §2).
    accounts::set_linear_viewer(db, account_id, &viewer.id, &viewer.name).await?;
    accounts::set_linear_workspace(
        db,
        account_id,
        &viewer.organization.id,
        &viewer.organization.url_key,
    )
    .await?;

    let since = match mode {
        SyncMode::Full => None,
        SyncMode::Incremental => last_sync(db, account_id)
            .await?
            .map(|last| last - SYNC_OVERLAP),
    };

    let mut issues_written = 0;
    let mut relations_written = 0;
    let mut last_seen: Option<DateTime<Utc>> = None;

    // 2. Mine, page by page; each page is written in one transaction.
    let filter = mine_filter(since);
    let mut mine: Vec<IssueRaw> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = client.mine(&filter, cursor.as_deref()).await?;
        let mut complete = Vec::with_capacity(page.nodes.len());
        for mut issue in page.nodes {
            client.complete_nested(&mut issue).await?;
            complete.push(issue);
        }
        issues_written += write_issues(db, &complete, &viewer.id, account_id, now).await?;
        relations_written += write_relations(db, &complete).await?;
        last_seen = max_updated_at(last_seen, &complete);
        mine.extend(complete);

        if !page.page_info.has_next_page {
            break;
        }
        cursor = Some(page.page_info.next_cursor(cursor.as_deref(), "Mine")?);
    }

    // 3. Structure closure around mine: walk the ancestors, descendants and
    // blockers that this sync has not seen yet, stopping at what a previous
    // sync already cached (spec 02 §3).
    let cached = cached_ids(db).await?;
    let mut fetched: Vec<IssueRaw> = Vec::new();
    let mut visited: HashSet<String> = mine.iter().map(|issue| issue.id.clone()).collect();
    let mut frontier = closure_frontier(&cached, &mine, &visited);
    while !frontier.is_empty() {
        let lookup: Vec<String> = frontier.iter().cloned().collect();
        let mut nodes = client.issues_by_id(&lookup).await?;
        for node in &mut nodes {
            client.complete_nested(node).await?;
        }
        issues_written += write_issues(db, &nodes, &viewer.id, account_id, now).await?;
        relations_written += write_relations(db, &nodes).await?;
        last_seen = max_updated_at(last_seen, &nodes);

        visited.extend(nodes.iter().map(|issue| issue.id.clone()));
        frontier = closure_frontier(&cached, &nodes, &visited);
        fetched.extend(nodes);
    }

    // 4. The workflow states of the teams this run saw: the pages offer
    // "Mark done" / "Mark canceled" from them (spec 02 §Mutations). A team
    // whose states are already cached is not asked again — the states of a team
    // change when the workspace is reconfigured, which a full resync picks up.
    let teams = teams_of(mine.iter().chain(fetched.iter()));
    let refresh = match mode {
        SyncMode::Full => TeamsRefresh::All,
        SyncMode::Incremental => TeamsRefresh::Missing,
    };
    cache_team_states(db, client, account_id, &teams, refresh).await?;

    // The workspace labels (`linear.<account>.labels`) are read on demand
    // instead: nothing in the sync needs them, and the one command that does
    // (the Hard deadline toggle, spec 02 §Mutations) asks Linear once when the
    // cached table does not name the label it needs.

    // 5. The cursor is the greatest `updatedAt` seen (spec 02 §Incremental).
    if let Some(last_sync) = last_seen {
        settings::set(db, &last_sync_key(account_id), &last_sync).await?;
    }

    Ok(SyncReport {
        issues: issues_written,
        relations: relations_written,
        viewer,
        last_sync: last_seen,
    })
}

/// Fetch the issues behind `identifiers` (e.g. `KFF-129`), used by the
/// historical backfill for tickets that are not mine (spec 02 §5, 06 §7).
///
/// Identifiers Linear cannot return are recorded in
/// [`unknown_identifiers_key`] and not retried for seven days.
/// This does not touch the account's `last_sync`: it is not a sync pass.
pub async fn fetch_by_identifiers(
    db: &DatabaseConnection,
    client: &LinearClient,
    account_id: i32,
    identifiers: &[String],
    now: DateTime<Utc>,
) -> Result<FetchReport> {
    let viewer = viewer(db, client, account_id).await?;

    let mut known_unknown: HashMap<String, DateTime<Utc>> = unknown_identifiers(db, account_id)
        .await?
        .into_iter()
        .map(|(identifier, recorded)| (normalize(&identifier), recorded))
        .collect();
    known_unknown.retain(|_, recorded| now - *recorded < UNKNOWN_IDENTIFIER_TTL);

    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    let mut seen = HashSet::new();
    for identifier in identifiers {
        let key = normalize(identifier);
        // Linear matches identifiers case-insensitively and a batch is keyed
        // by value: a repeated identifier is looked up once.
        if !seen.insert(key.clone()) {
            continue;
        }
        if known_unknown.contains_key(&key) {
            skipped.push(identifier.clone());
        } else {
            pending.push(identifier.clone());
        }
    }

    let (nodes, unavailable) = client.issues_by_identifier(&pending).await?;
    let issues_written = write_issues(db, &nodes, &viewer.id, account_id, now).await?;
    write_relations(db, &nodes).await?;

    let unknown: Vec<String> = unavailable
        .iter()
        .map(|Unavailable { value, error }| {
            tracing::warn!(identifier = value, error = %error, "linear has no such issue");
            value.clone()
        })
        .collect();
    for identifier in &unknown {
        known_unknown.insert(normalize(identifier), now);
    }
    settings::set(db, &unknown_identifiers_key(account_id), &known_unknown).await?;

    Ok(FetchReport {
        issues: issues_written,
        unknown,
        skipped,
    })
}

/// The `viewer` of the last sync, querying and storing it when the cache is
/// still empty.
async fn viewer(db: &DatabaseConnection, client: &LinearClient, account_id: i32) -> Result<Viewer> {
    let key = viewer_key(account_id);
    if let Some(viewer) = settings::get::<Viewer>(db, &key).await? {
        return Ok(viewer);
    }
    let viewer = client.viewer().await?;
    settings::set(db, &key, &viewer).await?;
    Ok(viewer)
}

/// One account's `last_sync`, when a sync has run before.
async fn last_sync(db: &DatabaseConnection, account_id: i32) -> Result<Option<DateTime<Utc>>> {
    Ok(settings::get(db, &last_sync_key(account_id)).await?)
}

/// The ids a previous sync cached: the closure walk stops when it reaches one
/// of them (spec 02 §3).
async fn cached_ids(db: &DatabaseConnection) -> Result<HashSet<String>> {
    Ok(issues::list(db)
        .await?
        .into_iter()
        .map(|row| row.id)
        .collect())
}

/// One account's `unknown_identifiers`: identifier → when it was recorded.
async fn unknown_identifiers(
    db: &DatabaseConnection,
    account_id: i32,
) -> Result<HashMap<String, DateTime<Utc>>> {
    Ok(settings::get(db, &unknown_identifiers_key(account_id))
        .await?
        .unwrap_or_default())
}

/// The filter of the "mine" query: issues I created or am assigned, updated
/// after `since` when there is a cursor.
fn mine_filter(since: Option<DateTime<Utc>>) -> serde_json::Value {
    let mut filter = serde_json::json!({
        "or": [
            { "assignee": { "isMe": { "eq": true } } },
            { "creator": { "isMe": { "eq": true } } },
        ]
    });
    if let Some(since) = since {
        let at = since.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        filter
            .as_object_mut()
            .expect("the mine filter is a JSON object")
            .insert("updatedAt".to_owned(), serde_json::json!({ "gt": at }));
    }
    filter
}

/// The ids around `nodes` that the cache is missing (ancestors, descendants)
/// plus the blockers to refresh: a blocker's state decides whether a sequence
/// has a head, so it is re-read even when it is already cached (spec 02 §3).
fn closure_frontier(
    cached: &HashSet<String>,
    nodes: &[IssueRaw],
    visited: &HashSet<String>,
) -> BTreeSet<String> {
    let mut frontier = BTreeSet::new();
    for node in nodes {
        let neighbours = node.closure_neighbours();
        for id in neighbours.parent.into_iter().chain(neighbours.children) {
            if !cached.contains(id) && !visited.contains(id) {
                frontier.insert(id.to_owned());
            }
        }
        for blocker in neighbours.blockers {
            if !visited.contains(blocker) {
                frontier.insert(blocker.to_owned());
            }
        }
    }
    frontier
}

/// Write issues of one page in a single transaction.
async fn write_issues(
    db: &DatabaseConnection,
    nodes: &[IssueRaw],
    me: &str,
    account_id: i32,
    now: DateTime<Utc>,
) -> Result<usize> {
    if nodes.is_empty() {
        return Ok(0);
    }
    let rows = nodes
        .iter()
        .map(|node| node.to_row(me, account_id, now))
        .collect::<Result<Vec<_>>>()?;
    Ok(issues::upsert_many(db, &rows).await?)
}

/// Write the relations of one page in a single transaction.
async fn write_relations(db: &DatabaseConnection, nodes: &[IssueRaw]) -> Result<usize> {
    let rows: Vec<IssueRelationRow> = nodes.iter().flat_map(IssueRaw::relation_rows).collect();
    if rows.is_empty() {
        return Ok(0);
    }
    Ok(relations::upsert_many(db, &rows).await?)
}

/// The greatest `updatedAt` of a page, folded into `current`.
fn max_updated_at(current: Option<DateTime<Utc>>, nodes: &[IssueRaw]) -> Option<DateTime<Utc>> {
    nodes
        .iter()
        .map(|node| node.updated_at)
        .chain(current)
        .max()
}

/// Move an issue to another workflow state of its team, and update the cache
/// from what Linear answers (`docs/spec/02-linear-sync.md` §Mutations).
///
/// This is the one write of the crate. The issue row is written from the
/// `issueUpdate` payload — Linear's own answer — so the cache cannot drift from
/// what the workspace holds; the relations the payload carries are written too.
pub async fn set_issue_state(
    db: &DatabaseConnection,
    client: &LinearClient,
    account_id: i32,
    issue_id: &str,
    state_id: &str,
    now: DateTime<Utc>,
) -> Result<autosched_db::row::IssueRow> {
    let viewer = viewer(db, client, account_id).await?;
    let issue = client.set_issue_state(issue_id, state_id).await?;
    let row = issue.to_row(&viewer.id, account_id, now)?;
    issues::upsert(db, &row).await?;
    relations::upsert_many(db, &issue.relation_rows()).await?;
    Ok(row)
}

/// What one **Hard deadline** command changes
/// (`docs/spec/08-ui.md` §Quick actions, `docs/spec/02-linear-sync.md`
/// §Mutations): the ticket, the label to add or remove, and the due date a
/// label being added may carry with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardDeadline<'a> {
    /// The Linear account the ticket belongs to (spec 13).
    pub account_id: i32,
    /// Linear UUID of the ticket.
    pub issue_id: &'a str,
    /// Team key, to find the team's own label of that name.
    pub team_key: &'a str,
    /// The label name the Settings configure (`hard_deadline_label`).
    pub label_name: &'a str,
    /// `true` to add it, `false` to remove it.
    pub hard: bool,
    /// The due date to set with the label; ignored when it is removed.
    pub due: Option<NaiveDate>,
}

/// Add or remove the hard-deadline label of an issue, and set its due date
/// (`docs/spec/02-linear-sync.md` §Mutations, `docs/spec/08-ui.md` §Quick
/// actions).
///
/// The label is looked up **by name** for the issue's own team, from the
/// cached catalog; when the cache does not know the name, Linear is asked once
/// and the answer cached. Nothing is ever created: a name the workspace does
/// not have is [`Error::MissingLabel`], which the page shows.
pub async fn set_hard_deadline(
    db: &DatabaseConnection,
    client: &LinearClient,
    change: &HardDeadline<'_>,
    now: DateTime<Utc>,
) -> Result<autosched_db::row::IssueRow> {
    let HardDeadline {
        account_id,
        issue_id,
        team_key,
        label_name,
        hard,
        due,
    } = *change;
    let viewer = viewer(db, client, account_id).await?;
    let team_id = team_states(db, account_id)
        .await?
        .into_iter()
        .find(|team| team.key == team_key)
        .map(|team| team.id);

    let cached = label_catalog(db, account_id).await?;
    let found = match find_label(&cached, label_name, team_id.as_deref()) {
        Some(label) => label.clone(),
        None => {
            // The cache may predate the label (or never have been filled): ask
            // Linear once rather than reporting a label that exists as missing.
            let labels = refresh_labels(db, client, account_id).await?;
            find_label(&labels, label_name, team_id.as_deref())
                .cloned()
                .ok_or_else(|| Error::MissingLabel {
                    name: label_name.to_owned(),
                })?
        }
    };

    let (added, removed) = if hard {
        (Some(found.id.as_str()), None)
    } else {
        (None, Some(found.id.as_str()))
    };
    // The due date travels with the label: the toggle's picker hands both to
    // Linear in the same write (spec 08 §Quick actions). Removing the label
    // leaves the date alone — a soft deadline is still one.
    let due = hard.then_some(due).flatten();

    let issue = client.update_issue(issue_id, added, removed, due).await?;
    let row = issue.to_row(&viewer.id, account_id, now)?;
    issues::upsert(db, &row).await?;
    relations::upsert_many(db, &issue.relation_rows()).await?;
    Ok(row)
}

/// Which teams a sync asks Linear about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TeamsRefresh {
    /// Only the teams the cache does not hold yet.
    Missing,
    /// Every team this run saw, states re-read (`SyncMode::Full`).
    All,
}

/// The teams `nodes` belong to, as `(team id, team key)`.
fn teams_of<'a>(nodes: impl Iterator<Item = &'a IssueRaw>) -> BTreeSet<(String, String)> {
    nodes
        .map(|node| (node.team.id.clone(), node.team.key.clone()))
        .collect()
}

/// Read the workflow states of `teams` and store them in the account's cache
/// (`docs/spec/02-linear-sync.md` §Mutations).
///
/// One request per team that needs it: a team's states are a short list, so a
/// sync costs as many extra requests as it saw new teams.
async fn cache_team_states(
    db: &DatabaseConnection,
    client: &LinearClient,
    account_id: i32,
    teams: &BTreeSet<(String, String)>,
    refresh: TeamsRefresh,
) -> Result<usize> {
    let cached = team_states(db, account_id).await?;
    let mut states: Vec<TeamStates> = cached.clone();
    let mut fetched = 0;

    for (id, key) in teams {
        let known = cached.iter().any(|team| &team.id == id);
        if known && refresh == TeamsRefresh::Missing {
            continue;
        }
        let team = client.team_states(id).await?;
        tracing::debug!(team = %key, states = team.states.len(), "cached the workflow states of a team");
        match states.iter_mut().find(|candidate| &candidate.id == id) {
            Some(slot) => *slot = team,
            None => states.push(team),
        }
        fetched += 1;
    }

    if fetched > 0 {
        settings::set(db, &workflow_states_key(account_id), &states).await?;
    }
    Ok(fetched)
}

/// Identifiers are matched case-insensitively by Linear; the record is
/// normalised so `kff-1` and `KFF-1` are the same entry.
fn normalize(identifier: &str) -> String {
    identifier.to_uppercase()
}
