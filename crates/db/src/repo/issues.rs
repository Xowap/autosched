//! `issue` repository: upsert the Linear cache and load it back.

use std::collections::{BTreeMap, HashMap};

use autosched_core::issue::{GraphConfig, IssueGraph};
use sea_orm::entity::prelude::*;
use sea_orm::{DatabaseConnection, QueryOrder, TransactionTrait};

use crate::entity;
use crate::error::{Error, Result};
use crate::repo::relations;
use crate::repo::util::upsert_on_primary_key;
use crate::row::{IssueRelationRow, IssueRow};

/// Insert or replace one cached issue (keyed by its Linear id).
pub async fn upsert<C>(db: &C, row: &IssueRow) -> Result<()>
where
    C: ConnectionTrait,
{
    upsert_inner(db, row).await
}

async fn upsert_inner<C>(db: &C, row: &IssueRow) -> Result<()>
where
    C: ConnectionTrait,
{
    let active: entity::issue::ActiveModel = row.into();
    entity::issue::Entity::insert(active)
        .on_conflict(upsert_on_primary_key::<entity::issue::Entity>())
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// Insert or replace many cached issues in one transaction. Returns the
/// number of rows written.
pub async fn upsert_many(db: &DatabaseConnection, rows: &[IssueRow]) -> Result<usize> {
    let rows = rows.to_vec();
    let written = db
        .transaction::<_, _, Error>(|txn| {
            Box::pin(async move {
                let mut written = 0;
                for row in &rows {
                    upsert_inner(txn, row).await?;
                    written += 1;
                }
                Ok(written)
            })
        })
        .await?;
    Ok(written)
}

/// Look an issue up by its Linear UUID.
pub async fn get<C>(db: &C, id: &str) -> Result<Option<IssueRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::issue::Entity::find_by_id(id.to_owned())
        .one(db)
        .await?
        .map(IssueRow::from))
}

/// Look an issue up by its identifier (e.g. `KFF-129`).
///
/// An identifier names one issue **per account** (spec 13), so several
/// workspaces using the same team key make it name several: this answers only
/// when it names one, and fails loudly otherwise instead of returning whichever
/// row the database happened to give first.
pub async fn get_by_identifier<C>(db: &C, identifier: &str) -> Result<Option<IssueRow>>
where
    C: ConnectionTrait,
{
    let rows = entity::issue::Entity::find()
        .filter(entity::issue::Column::Identifier.eq(identifier))
        .all(db)
        .await?;
    match <[_; 1]>::try_from(rows) {
        Ok([row]) => Ok(Some(IssueRow::from(row))),
        Err(rows) if rows.is_empty() => Ok(None),
        Err(rows) => Err(Error::AmbiguousIdentifier {
            identifier: identifier.to_owned(),
            accounts: rows.len(),
        }),
    }
}

/// Every cached issue, ordered by identifier.
pub async fn list<C>(db: &C) -> Result<Vec<IssueRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::issue::Entity::find()
        .order_by_asc(entity::issue::Column::Identifier)
        .all(db)
        .await?
        .into_iter()
        .map(IssueRow::from)
        .collect())
}

/// Every cached issue plus its `blocks` relations, as the pure
/// [`IssueGraph`] of `autosched-core` (docs/spec/03-work-sequences.md).
///
/// `config` carries the review state names and hard-deadline label of the
/// user configuration; the graph uses them in its derived predicates.
pub async fn load_issue_graph<C>(db: &C, config: &GraphConfig) -> Result<IssueGraph>
where
    C: ConnectionTrait,
{
    let rows = list(db).await?;
    graph_of(&rows, &relations::list(db).await?, config)
}

/// The graph of `docs/spec/03` built from rows already read: a caller that has
/// the cached issues in hand (the app needs their team key, description and
/// account as well, spec 13) reads the table once.
pub fn graph_of(
    rows: &[IssueRow],
    relations: &[IssueRelationRow],
    config: &GraphConfig,
) -> Result<IssueGraph> {
    let nodes = rows
        .iter()
        .map(IssueRow::to_issue_node)
        .collect::<Result<Vec<_>>>()?;

    let mut graph = IssueGraph::new(nodes);
    for relation in relations
        .iter()
        .filter(|relation| relation.relation_type == relations::BLOCKS)
    {
        graph.add_blocker(&relation.issue_id, &relation.related_issue_id);
    }
    graph.set_config(config.clone());
    Ok(graph)
}

/// What every cached identifier names across the connected Linear accounts
/// (`docs/spec/13-multi-account.md`).
///
/// A work-report marker carries an identifier, not a Linear UUID (spec 05 §1).
/// With several workspaces connected the same identifier can name a ticket in
/// two of them, and such a marker is **ambiguous**: it is never resolved to one
/// of its candidates — the identifier simply does not resolve to exactly one
/// issue, so the interval rules of spec 05 §6 ignore it (rule 1's
/// `known_tickets` is exactly this index's [`IdentifierIndex::known`]).
pub struct IdentifierIndex {
    /// identifier → the cached issues carrying it, in issue id order.
    by_identifier: BTreeMap<String, Vec<IssueRow>>,
    /// `linear_account.id` → its name, so an ambiguity can name its candidates.
    accounts: HashMap<i32, String>,
}

impl IdentifierIndex {
    /// Read every cached ticket and the accounts that cache them.
    pub async fn load<C>(db: &C) -> Result<Self>
    where
        C: ConnectionTrait,
    {
        let accounts = crate::repo::accounts::linear(db)
            .await?
            .into_iter()
            .map(|account| (account.id, account.name))
            .collect();

        let mut by_identifier: BTreeMap<String, Vec<IssueRow>> = BTreeMap::new();
        for row in list(db).await? {
            by_identifier
                .entry(row.identifier.clone())
                .or_default()
                .push(row);
        }
        // `list` orders by identifier only: the candidates of one identifier
        // are ordered by issue id, so an ambiguity reads the same every time.
        for candidates in by_identifier.values_mut() {
            candidates.sort_by(|left, right| left.id.cmp(&right.id));
        }

        Ok(Self {
            by_identifier,
            accounts,
        })
    }

    /// Every cached issue carrying `identifier`.
    pub fn issues(&self, identifier: &str) -> &[IssueRow] {
        self.by_identifier
            .get(identifier)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The issue `identifier` names, when exactly one account has it
    /// (spec 13: "the identifier matches issues of exactly one account →
    /// that issue").
    pub fn unique(&self, identifier: &str) -> Option<&IssueRow> {
        match self.issues(identifier) {
            [issue] => Some(issue),
            _ => None,
        }
    }

    /// The identifiers that resolve to exactly one issue — the
    /// `known_tickets` of spec 05 §6 rule 1 (spec 13).
    pub fn known(&self) -> impl Iterator<Item = &str> {
        self.resolved().map(|(identifier, _)| identifier)
    }

    /// The identifiers that name exactly one cached issue, with it: an
    /// identifier several accounts claim resolves to nothing (spec 13).
    pub fn resolved(&self) -> impl Iterator<Item = (&str, &IssueRow)> {
        self.by_identifier
            .iter()
            .filter_map(|(identifier, candidates)| match candidates.as_slice() {
                [issue] => Some((identifier.as_str(), issue)),
                _ => None,
            })
    }

    /// The identifiers several accounts claim, with every candidate
    /// (spec 13: "several accounts → ambiguous … with the candidate
    /// accounts").
    ///
    /// This is what `docs/spec/14-work-log.md` lists under "Ignored signals"
    /// with its reason: the candidates are the accounts the ticket exists in.
    pub fn ambiguous(&self) -> impl Iterator<Item = (&str, &[IssueRow])> {
        self.by_identifier
            .iter()
            .filter(|(_, candidates)| candidates.len() > 1)
            .map(|(identifier, candidates)| (identifier.as_str(), candidates.as_slice()))
    }

    /// The name of the account an issue was cached from. `None` for a ticket
    /// cached before the accounts existed, or from an account that is gone.
    pub fn account_name(&self, issue: &IssueRow) -> Option<&str> {
        let id = issue.account_id?;
        self.accounts.get(&id).map(String::as_str)
    }
}
