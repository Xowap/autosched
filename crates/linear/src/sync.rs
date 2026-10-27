//! `sync` and `fetch_by_identifiers`: pull Linear into the local cache.
//!
//! Both are async free functions taking the connection and the client —
//! dependencies are passed in, the crate has no state of its own. Cursors
//! live in the `setting` table under the keys of `docs/spec/02-linear-sync.md`:
//!
//! * `linear.viewer` — `{ id, name }` of the authenticated user, which is
//!   what `issue.is_mine` is computed against;
//! * `linear.last_sync` — the greatest `updatedAt` seen so far; an
//!   incremental run queries `updatedAt > last_sync - 5 minutes` (overlap for
//!   clock skew);
//! * `linear.unknown_identifiers` — identifiers Linear refused to return
//!   (deleted, or no access), with the instant they were recorded; they are
//!   not retried for 7 days.

use std::collections::{BTreeSet, HashMap, HashSet};

use autosched_db::repo::{issues, relations, settings};
use autosched_db::row::IssueRelationRow;
use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::DatabaseConnection;

use crate::api::{Unavailable, Viewer};
use crate::client::LinearClient;
use crate::error::Result;
use crate::model::IssueRaw;

/// `setting` key holding the `viewer { id name }` of the last sync.
pub const VIEWER_KEY: &str = "linear.viewer";

/// `setting` key holding the greatest `updatedAt` seen by a sync.
pub const LAST_SYNC_KEY: &str = "linear.last_sync";

/// `setting` key holding identifiers Linear could not return.
pub const UNKNOWN_IDENTIFIERS_KEY: &str = "linear.unknown_identifiers";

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
    /// The greatest `updatedAt` this run saw, i.e. `linear.last_sync` after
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
/// relations.
///
/// `now` is the `synced_at` timestamp and the reference point of the cursor
/// arithmetic; the caller (the composition root) owns the clock.
pub async fn sync(
    db: &DatabaseConnection,
    client: &LinearClient,
    mode: SyncMode,
    now: DateTime<Utc>,
) -> Result<SyncReport> {
    let viewer = client.viewer().await?;
    settings::set(db, VIEWER_KEY, &viewer).await?;

    let since = match mode {
        SyncMode::Full => None,
        SyncMode::Incremental => last_sync(db).await?.map(|last| last - SYNC_OVERLAP),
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
        issues_written += write_issues(db, &complete, &viewer.id, now).await?;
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
    let mut visited: HashSet<String> = mine.iter().map(|issue| issue.id.clone()).collect();
    let mut frontier = closure_frontier(&cached, &mine, &visited);
    while !frontier.is_empty() {
        let lookup: Vec<String> = frontier.iter().cloned().collect();
        let mut nodes = client.issues_by_id(&lookup).await?;
        for node in &mut nodes {
            client.complete_nested(node).await?;
        }
        issues_written += write_issues(db, &nodes, &viewer.id, now).await?;
        relations_written += write_relations(db, &nodes).await?;
        last_seen = max_updated_at(last_seen, &nodes);

        visited.extend(nodes.iter().map(|issue| issue.id.clone()));
        frontier = closure_frontier(&cached, &nodes, &visited);
    }

    // 4. The cursor is the greatest `updatedAt` seen (spec 02 §Incremental).
    if let Some(last_sync) = last_seen {
        settings::set(db, LAST_SYNC_KEY, &last_sync).await?;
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
/// [`UNKNOWN_IDENTIFIERS_KEY`] and not retried for seven days.
/// This does not touch `linear.last_sync`: it is not a sync pass.
pub async fn fetch_by_identifiers(
    db: &DatabaseConnection,
    client: &LinearClient,
    identifiers: &[String],
    now: DateTime<Utc>,
) -> Result<FetchReport> {
    let viewer = viewer(db, client).await?;

    let mut known_unknown: HashMap<String, DateTime<Utc>> = unknown_identifiers(db)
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
    let issues_written = write_issues(db, &nodes, &viewer.id, now).await?;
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
    settings::set(db, UNKNOWN_IDENTIFIERS_KEY, &known_unknown).await?;

    Ok(FetchReport {
        issues: issues_written,
        unknown,
        skipped,
    })
}

/// The `viewer` of the last sync, querying and storing it when the cache is
/// still empty.
async fn viewer(db: &DatabaseConnection, client: &LinearClient) -> Result<Viewer> {
    if let Some(viewer) = settings::get::<Viewer>(db, VIEWER_KEY).await? {
        return Ok(viewer);
    }
    let viewer = client.viewer().await?;
    settings::set(db, VIEWER_KEY, &viewer).await?;
    Ok(viewer)
}

/// `linear.last_sync`, when a sync has run before.
async fn last_sync(db: &DatabaseConnection) -> Result<Option<DateTime<Utc>>> {
    Ok(settings::get(db, LAST_SYNC_KEY).await?)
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

/// `linear.unknown_identifiers`: identifier → when it was recorded.
async fn unknown_identifiers(db: &DatabaseConnection) -> Result<HashMap<String, DateTime<Utc>>> {
    Ok(settings::get(db, UNKNOWN_IDENTIFIERS_KEY)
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
    now: DateTime<Utc>,
) -> Result<usize> {
    if nodes.is_empty() {
        return Ok(0);
    }
    let rows = nodes
        .iter()
        .map(|node| node.to_row(me, now))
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

/// Identifiers are matched case-insensitively by Linear; the record is
/// normalised so `kff-1` and `KFF-1` are the same entry.
fn normalize(identifier: &str) -> String {
    identifier.to_uppercase()
}
