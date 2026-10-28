//! The GraphQL operations of `docs/spec/02-linear-sync.md`, on top of the
//! transport of [`crate::client`].
//!
//! Every operation is a *method* of [`LinearClient`]; the documents and the
//! fragments are the constants below. Cursor pagination is
//! `first: 25` (issues) / `first: 50` (nested) + `pageInfo`, under Linear's
//! complexity limit of 10 000: the top-level `issues` connection is followed by
//! [`crate::sync`], and the nested `children` / `relations` /
//! `inverseRelations` of an issue are completed by
//! [`LinearClient::complete_nested`] — one request per round of follow-up
//! pages.
//!
//! Lookups by id or identifier are batched with GraphQL aliases (≤ 20 values
//! per request, spec 02 §5). Linear declares `issue(id:): Issue!`, so one
//! unknown value can null the whole response: a value that came back with
//! neither a node nor an error was nulled by a sibling's error and is looked
//! up again without the values Linear blamed.

use std::collections::HashMap;

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::Value;

use crate::client::{Envelope, LinearClient};
use crate::error::{Error, GraphQlError, Result};
use crate::model::{
    Connection, IdOnly, InverseRelationRaw, IssueLabelRaw, IssueRaw, RelationRaw, TeamStates,
    WorkflowState, WorkspaceLabel,
};

/// The authenticated user (`viewer { id name organization }`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Viewer {
    /// Linear UUID.
    pub id: String,
    /// Display name.
    pub name: String,
    /// The workspace the user belongs to (spec 13: the account's detected
    /// workspace).
    pub organization: Organization,
}

/// The workspace of a viewer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Organization {
    /// Linear UUID of the workspace.
    pub id: String,
    /// Short name of the workspace in its Linear URLs
    /// (`organization.urlKey`), the one the Settings window shows.
    pub url_key: String,
}

/// GraphQL alias batch size.
///
/// Linear rejects a query whose complexity exceeds 10 000, and every alias
/// costs a full issue with its four nested connections (~ 200 points with
/// `first: 50`): 20 aliases stay well inside the budget (spec 02 §5).
const MAX_ALIASES: usize = 20;

/// `issue` fields of spec 02 §4.
const ISSUE_FIELDS: &str = r#"
fragment IssueFields on Issue {
  id
  identifier
  title
  description
  url
  priority
  estimate
  dueDate
  sortOrder
  subIssueSortOrder
  createdAt
  updatedAt
  startedAt
  completedAt
  canceledAt
  archivedAt
  team { id key }
  project { name }
  state { id name type }
  labels(first: 50) { nodes { name } }
  parent { id }
  creator { id }
  assignee { id }
  children(first: 50) { pageInfo { hasNextPage endCursor } nodes { id } }
}
"#;

/// `relations` / `inverseRelations` of spec 02 §4.
const RELATION_FIELDS: &str = r#"
fragment RelationFields on Issue {
  relations(first: 50) {
    pageInfo { hasNextPage endCursor }
    nodes { id type relatedIssue { id } }
  }
  inverseRelations(first: 50) {
    pageInfo { hasNextPage endCursor }
    nodes { id type issue { id } }
  }
}
"#;

/// The document of a mutation that answers with an issue: the operation plus
/// the two fragments every field [`IssueRaw`] decodes lives in.
///
/// Linear answers only what the document selects, so a mutation that reads its
/// payload as a whole issue must select both — an unselected fragment is a
/// `missing field relations` on a real account.
fn issue_document(operation: &str) -> String {
    format!("{operation}{ISSUE_FIELDS}{RELATION_FIELDS}")
}

/// The workflow states of one team (`docs/spec/02-linear-sync.md` §Mutations).
///
/// One request per team, and only for the teams the sync has not cached yet:
/// a team has a handful of states, so this stays far inside the complexity
/// budget of §1 (a single `team` costs ~ 50).
const TEAM_STATES_QUERY: &str = r#"
query TeamStates($id: String!, $after: String) {
  team(id: $id) {
    id
    key
    name
    states(first: 100, after: $after) {
      pageInfo { hasNextPage endCursor }
      nodes { id name type position }
    }
  }
}
"#;

/// The first write of the sync (`docs/spec/02-linear-sync.md` §Mutations): move
/// an issue to another workflow state of its team.
///
/// The payload is the whole issue, so the cache is updated from what Linear
/// answers instead of guessing what the write did.
const SET_STATE_MUTATION: &str = r#"
mutation SetState($id: String!, $stateId: String!) {
  issueUpdate(id: $id, input: { stateId: $stateId }) {
    success
    issue { ...IssueFields ...RelationFields }
  }
}
"#;

/// Every issue label of the workspace (`docs/spec/02-linear-sync.md`
/// §Mutations).
///
/// A quick action looks a label up **by name** to send its id, so the sync
/// caches this table: its nodes carry the id the write needs and the team the
/// label belongs to (`null` = workspace-wide, `team.id` otherwise).
const ISSUE_LABELS_QUERY: &str = r#"
query IssueLabels($after: String) {
  issueLabels(first: 100, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes { id name team { id } }
  }
}
"#;

/// The second write of the app (`docs/spec/02-linear-sync.md` §Mutations): the
/// Hard deadline toggle, which adds or removes one label and — when the user
/// picked a due date for it — sets `dueDate` in the same request.
///
/// `addedLabelIds` / `removedLabelIds` name the label to change without the
/// caller having to know the issue's other labels, and Linear answers with the
/// whole issue, so the cache follows Linear's own answer like it does for a
/// state change.
const UPDATE_ISSUE_MUTATION: &str = r#"
mutation UpdateIssue($id: String!, $input: IssueUpdateInput!) {
  issueUpdate(id: $id, input: $input) {
    success
    issue { ...IssueFields ...RelationFields }
  }
}
"#;

const VIEWER_QUERY: &str = r#"
query Viewer {
  viewer { id name organization { id urlKey } }
}
"#;

const MINE_QUERY: &str = r#"
query Mine($filter: IssueFilter!, $after: String) {
  issues(filter: $filter, includeArchived: true, orderBy: updatedAt, first: 25, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes { ...IssueFields ...RelationFields }
  }
}
"#;

/// The nested connections of one issue, for the pages after the first.
///
/// A connection the fragment already completed is asked without a cursor (its
/// first page is ignored), so one round of follow-up pages costs one request.
const NESTED_QUERY: &str = r#"
query Nested($id: String!, $children: String, $relations: String, $inverseRelations: String) {
  issue(id: $id) {
    id
    children(first: 100, after: $children) {
      pageInfo { hasNextPage endCursor }
      nodes { id }
    }
    relations(first: 100, after: $relations) {
      pageInfo { hasNextPage endCursor }
      nodes { id type relatedIssue { id } }
    }
    inverseRelations(first: 100, after: $inverseRelations) {
      pageInfo { hasNextPage endCursor }
      nodes { id type issue { id } }
    }
  }
}
"#;

/// `{ issues: IssueConnection! }`.
#[derive(Debug, Deserialize)]
struct MineData {
    issues: Connection<IssueRaw>,
}

/// `{ issue: { children relations inverseRelations } }`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NestedPages {
    children: Connection<IdOnly>,
    relations: Connection<RelationRaw>,
    inverse_relations: Connection<InverseRelationRaw>,
}

/// `{ issue: { … } }` of [`NESTED_QUERY`].
#[derive(Debug, Deserialize)]
struct NestedData {
    issue: NestedPages,
}

/// `{ issueLabels: IssueLabelConnection! }`.
#[derive(Debug, Deserialize)]
struct IssueLabelsData {
    #[serde(rename = "issueLabels")]
    labels: Connection<IssueLabelRaw>,
}

/// `{ viewer: User! }`.
#[derive(Debug, Deserialize)]
struct ViewerData {
    viewer: Viewer,
}

/// `{ team: { id key name states { nodes } } }`.
#[derive(Debug, Deserialize)]
struct TeamStatesData {
    team: TeamStatesRaw,
}

/// One team as [`TEAM_STATES_QUERY`] selects it: the states are a connection on
/// the wire and a list in the cache.
#[derive(Debug, Deserialize)]
struct TeamStatesRaw {
    id: String,
    key: String,
    name: String,
    states: Connection<WorkflowState>,
}

impl TeamStatesRaw {
    fn into_team(self) -> TeamStates {
        TeamStates {
            id: self.id,
            key: self.key,
            name: self.name,
            states: self.states.nodes,
        }
    }
}

/// `{ issueUpdate: { success issue } }`.
#[derive(Debug, Deserialize)]
struct IssueUpdateData {
    #[serde(rename = "issueUpdate")]
    update: IssueUpdate,
}

/// The payload of an `issueUpdate` (`success` is `false` when Linear refused
/// the change without an error).
#[derive(Debug, Deserialize)]
struct IssueUpdate {
    success: bool,
    #[serde(default)]
    issue: Option<IssueRaw>,
}

/// A value of an aliased batch lookup that Linear could not return.
#[derive(Debug, Clone)]
pub(crate) struct Unavailable {
    /// The id or identifier that was looked up.
    pub(crate) value: String,
    /// What Linear answered for it.
    pub(crate) error: GraphQlError,
}

impl LinearClient {
    /// The authenticated user (`viewer`).
    ///
    /// The Settings window's **Test connection** button runs exactly this
    /// (`docs/spec/12-application.md` §2); `sync` stores the same viewer as the
    /// account's detected user (`docs/spec/13-multi-account.md`).
    pub async fn viewer(&self) -> Result<Viewer> {
        let envelope: Envelope<ViewerData> =
            self.query("Viewer", VIEWER_QUERY, Value::Null).await?;
        Ok(envelope.into_data("Viewer")?.viewer)
    }

    /// The workflow states of one team, by Linear team UUID.
    ///
    /// The sync caches them (`linear.<account>.workflow_states`); the app reads
    /// the cache to offer "Mark done" / "Mark canceled"
    /// (`docs/spec/02-linear-sync.md` §Mutations).
    pub async fn team_states(&self, team_id: &str) -> Result<TeamStates> {
        let mut after: Option<String> = None;
        let mut team: Option<TeamStates> = None;
        loop {
            let mut variables = serde_json::json!({ "id": team_id });
            if let Some(cursor) = &after {
                variables["after"] = serde_json::json!(cursor);
            }
            let envelope: Envelope<TeamStatesData> = self
                .query("TeamStates", TEAM_STATES_QUERY, variables)
                .await?;
            let raw = envelope.into_data("TeamStates")?.team;
            let page = raw.states.page_info.clone();
            match team.as_mut() {
                Some(team) => team.states.extend(raw.states.nodes),
                None => team = Some(raw.into_team()),
            }
            if !page.has_next_page {
                break;
            }
            after = Some(page.next_cursor(after.as_deref(), "TeamStates")?);
        }
        Ok(team.expect("the loop runs at least once"))
    }

    /// Every issue label of the workspace, page by page
    /// (`docs/spec/02-linear-sync.md` §Mutations).
    ///
    /// One request per 100 labels; the app caches the result per account and
    /// looks a label up by name, never creating it.
    pub async fn issue_labels(&self) -> Result<Vec<WorkspaceLabel>> {
        let mut after: Option<String> = None;
        let mut labels: Vec<WorkspaceLabel> = Vec::new();
        loop {
            let mut variables = serde_json::Map::new();
            if let Some(cursor) = &after {
                variables.insert("after".to_owned(), serde_json::json!(cursor));
            }
            let envelope: Envelope<IssueLabelsData> = self
                .query("IssueLabels", ISSUE_LABELS_QUERY, Value::Object(variables))
                .await?;
            let page = envelope.into_data("IssueLabels")?.labels;
            let next = page.page_info.clone();
            labels.extend(page.nodes.into_iter().map(IssueLabelRaw::into_label));
            if !next.has_next_page {
                break;
            }
            after = Some(next.next_cursor(after.as_deref(), "IssueLabels")?);
        }
        Ok(labels)
    }

    /// Change the labels of `issue_id` (adding and removing one label each at
    /// most) and optionally its due date, handing back the issue as Linear now
    /// knows it (`docs/spec/02-linear-sync.md` §Mutations).
    ///
    /// A `success: false` is an error here like it is for a state change: the
    /// caller must not tell the user the ticket changed.
    pub(crate) async fn update_issue(
        &self,
        issue_id: &str,
        added_label: Option<&str>,
        removed_label: Option<&str>,
        due_date: Option<NaiveDate>,
    ) -> Result<IssueRaw> {
        let mut input = serde_json::Map::new();
        if let Some(label) = added_label {
            input.insert("addedLabelIds".to_owned(), serde_json::json!([label]));
        }
        if let Some(label) = removed_label {
            input.insert("removedLabelIds".to_owned(), serde_json::json!([label]));
        }
        if let Some(date) = due_date {
            input.insert("dueDate".to_owned(), serde_json::json!(date.to_string()));
        }
        let variables = serde_json::json!({ "id": issue_id, "input": input });
        let document = issue_document(UPDATE_ISSUE_MUTATION);
        let envelope: Envelope<IssueUpdateData> =
            self.query("UpdateIssue", &document, variables).await?;
        let update = envelope.into_data("UpdateIssue")?.update;
        if !update.success {
            return Err(Error::UpdateRefused {
                id: issue_id.to_owned(),
            });
        }
        update.issue.ok_or(Error::Empty {
            operation: "UpdateIssue",
        })
    }

    /// Move `issue_id` to `state_id` and hand back the issue as Linear knows
    /// it now (`docs/spec/02-linear-sync.md` §Mutations).
    ///
    /// A `success: false` — Linear accepted the query and refused the change —
    /// is an error here: the caller must not tell the user the ticket moved.
    ///
    /// [`crate::set_issue_state`] is what the app calls: it writes the answer
    /// into the cache, which is the crate's own business.
    pub(crate) async fn set_issue_state(&self, issue_id: &str, state_id: &str) -> Result<IssueRaw> {
        let variables = serde_json::json!({ "id": issue_id, "stateId": state_id });
        let document = issue_document(SET_STATE_MUTATION);
        let envelope: Envelope<IssueUpdateData> =
            self.query("SetState", &document, variables).await?;
        let update = envelope.into_data("SetState")?.update;
        if !update.success {
            return Err(Error::StateUpdateRefused {
                id: issue_id.to_owned(),
                state_id: state_id.to_owned(),
            });
        }
        update.issue.ok_or(Error::Empty {
            operation: "SetState",
        })
    }

    /// One page of the "mine" issue filter.
    pub(crate) async fn mine(
        &self,
        filter: &Value,
        after: Option<&str>,
    ) -> Result<Connection<IssueRaw>> {
        let variables = serde_json::json!({ "filter": filter, "after": after });
        let envelope: Envelope<MineData> = self
            .query(
                "Mine",
                &format!("{MINE_QUERY}{ISSUE_FIELDS}{RELATION_FIELDS}"),
                variables,
            )
            .await?;
        Ok(envelope.into_data("Mine")?.issues)
    }

    /// Make the nested connections of `issue` complete: the fragments ask for
    /// `first: 50`, so a bigger `children` / `relations` /
    /// `inverseRelations` needs follow-up pages — the closure needs every
    /// descendant and every relation (spec 02 §3).
    pub(crate) async fn complete_nested(&self, issue: &mut IssueRaw) -> Result<()> {
        let mut cursors = NestedCursors::default();
        while let Some(request) = NestedCursors::next(issue, &cursors)? {
            let page = self.nested_pages(&issue.id, &request).await?;
            page.merge_into(issue, &request);
            cursors = request;
        }
        Ok(())
    }

    /// The nested connections of one issue, from the cursors of `request`.
    async fn nested_pages(&self, issue_id: &str, request: &NestedCursors) -> Result<NestedPages> {
        let variables = serde_json::json!({
            "id": issue_id,
            "children": request.children,
            "relations": request.relations,
            "inverseRelations": request.inverse_relations,
        });
        let envelope: Envelope<NestedData> = self.query("Nested", NESTED_QUERY, variables).await?;
        Ok(envelope.into_data("Nested")?.issue)
    }

    /// Issues by Linear UUID; every id must resolve.
    ///
    /// Returns them in the order of `ids`.
    pub(crate) async fn issues_by_id(&self, ids: &[String]) -> Result<Vec<IssueRaw>> {
        let (found, unavailable) = self.issue_batch(ids).await?;
        if let Some(first) = unavailable.first() {
            return Err(Error::MissingIssue {
                id: first.value.clone(),
                message: first.error.to_string(),
            });
        }
        order_by_lookup(found, ids.iter().map(String::as_str), &[])
    }

    /// Issues by identifier (e.g. `KFF-129`); identifiers Linear cannot
    /// return are handed back instead of failing, so the caller can record
    /// them (spec 02 §5).
    pub(crate) async fn issues_by_identifier(
        &self,
        identifiers: &[String],
    ) -> Result<(Vec<IssueRaw>, Vec<Unavailable>)> {
        let (found, unavailable) = self.issue_batch(identifiers).await?;
        let unknown: Vec<&str> = unavailable
            .iter()
            .map(|unavailable| unavailable.value.as_str())
            .collect();
        let resolved = order_by_lookup(found, identifiers.iter().map(String::as_str), &unknown)?;
        Ok((resolved, unavailable))
    }

    /// Resolve `values` with aliased `issue(id:)` lookups, ≤ 20 per request.
    async fn issue_batch(
        &self,
        values: &[String],
    ) -> Result<(HashMap<String, IssueRaw>, Vec<Unavailable>)> {
        let mut found: HashMap<String, IssueRaw> = HashMap::new();
        let mut unavailable = Vec::new();

        for batch in alias_batches(values) {
            let mut pending = batch;
            while !pending.is_empty() {
                let outcome = self.issue_batch_request(&pending).await?;
                found.extend(outcome.resolved);
                unavailable.extend(outcome.errored);
                if outcome.unresolved.len() == pending.len() {
                    // Linear failed the batch without blaming a value: nothing
                    // here can resolve, and retrying would loop forever.
                    return Err(Error::Empty {
                        operation: "Issues",
                    });
                }
                pending = outcome.unresolved;
            }
        }

        Ok((found, unavailable))
    }

    /// One aliased batch request.
    async fn issue_batch_request(&self, values: &[String]) -> Result<BatchOutcome> {
        let (document, variables) = batch_document(values);
        let envelope: Envelope<HashMap<String, Option<IssueRaw>>> =
            self.query("Issues", &document, variables).await?;

        let errors: HashMap<&str, &GraphQlError> = envelope
            .errors
            .iter()
            .filter_map(|error| Some((error.alias()?, error)))
            .collect();
        if errors.len() != envelope.errors.len() {
            // An error Linear did not blame on a value says nothing about
            // which looked-up value is at fault.
            return Err(Error::GraphQl {
                operation: "Issues",
                errors: envelope.errors,
            });
        }

        let data = envelope.data.unwrap_or_default();
        let mut outcome = BatchOutcome::default();
        for (index, value) in values.iter().enumerate() {
            let alias = format!("i{index}");
            match data.get(&alias).and_then(Option::as_ref) {
                Some(issue) => {
                    outcome.resolved.insert(value.clone(), issue.clone());
                }
                None => match errors.get(alias.as_str()) {
                    Some(error) => outcome.errored.push(Unavailable {
                        value: value.clone(),
                        error: (*error).clone(),
                    }),
                    None => outcome.unresolved.push(value.clone()),
                },
            }
        }
        Ok(outcome)
    }
}

/// What one aliased batch request produced.
#[derive(Debug, Default)]
struct BatchOutcome {
    /// The nodes that came back, keyed by the value they were looked up with.
    resolved: HashMap<String, IssueRaw>,
    /// The values Linear reported an error for.
    errored: Vec<Unavailable>,
    /// The values with neither a node nor an error: nulled by a sibling's
    /// error (`issue(id:): Issue!`), to look up again without it.
    unresolved: Vec<String>,
}

/// The next-page cursors of one round of [`LinearClient::complete_nested`]:
/// `Some` for the connections that still have pages, `None` for the ones that
/// are already complete.
#[derive(Debug, Default)]
struct NestedCursors {
    children: Option<String>,
    relations: Option<String>,
    inverse_relations: Option<String>,
}

impl NestedCursors {
    /// What to request next, or `None` once every connection is complete.
    fn next(issue: &IssueRaw, previous: &Self) -> Result<Option<Self>> {
        let next = Self {
            children: next_cursor(&issue.children, previous.children.as_deref(), "Children")?,
            relations: next_cursor(&issue.relations, previous.relations.as_deref(), "Relations")?,
            inverse_relations: next_cursor(
                &issue.inverse_relations,
                previous.inverse_relations.as_deref(),
                "InverseRelations",
            )?,
        };
        let complete =
            next.children.is_none() && next.relations.is_none() && next.inverse_relations.is_none();
        Ok(if complete { None } else { Some(next) })
    }
}

impl NestedPages {
    /// Append the pages that were requested to `issue`; the connections that
    /// were complete are left untouched.
    fn merge_into(self, issue: &mut IssueRaw, requested: &NestedCursors) {
        if requested.children.is_some() {
            issue.children.nodes.extend(self.children.nodes);
            issue.children.page_info = self.children.page_info;
        }
        if requested.relations.is_some() {
            issue.relations.nodes.extend(self.relations.nodes);
            issue.relations.page_info = self.relations.page_info;
        }
        if requested.inverse_relations.is_some() {
            issue
                .inverse_relations
                .nodes
                .extend(self.inverse_relations.nodes);
            issue.inverse_relations.page_info = self.inverse_relations.page_info;
        }
    }
}

/// The cursor to request next for one nested connection, `None` when it is
/// complete.
fn next_cursor<T>(
    connection: &Connection<T>,
    previous: Option<&str>,
    operation: &'static str,
) -> Result<Option<String>> {
    if !connection.page_info.has_next_page {
        return Ok(None);
    }
    connection
        .page_info
        .next_cursor(previous, operation)
        .map(Some)
}

/// Split lookup values into alias batches of at most [`MAX_ALIASES`].
fn alias_batches(values: &[String]) -> Vec<Vec<String>> {
    values.chunks(MAX_ALIASES).map(<[String]>::to_vec).collect()
}

/// Build the aliased document and its variables for up to [`MAX_ALIASES`]
/// values.
fn batch_document(values: &[String]) -> (String, Value) {
    let mut declarations = Vec::with_capacity(values.len());
    let mut selections = String::new();
    let mut variables = serde_json::Map::new();
    for (index, value) in values.iter().enumerate() {
        declarations.push(format!("$i{index}: String!"));
        selections.push_str(&format!(
            "  i{index}: issue(id: $i{index}) {{ ...IssueFields ...RelationFields }}\n"
        ));
        variables.insert(format!("i{index}"), Value::String(value.clone()));
    }
    let document = format!(
        "query Issues({}) {{\n{selections}}}\n{ISSUE_FIELDS}{RELATION_FIELDS}",
        declarations.join(", ")
    );
    (document, Value::Object(variables))
}

/// Put the batch results back in the order of the lookup values, skipping the
/// ones the caller knows are unavailable.
fn order_by_lookup<'a>(
    mut found: HashMap<String, IssueRaw>,
    values: impl Iterator<Item = &'a str>,
    skip: &[&str],
) -> Result<Vec<IssueRaw>> {
    let mut ordered = Vec::new();
    for value in values {
        if skip.contains(&value) {
            continue;
        }
        match found.remove(value) {
            Some(issue) => ordered.push(issue),
            None => {
                return Err(Error::MissingIssue {
                    id: value.to_owned(),
                    message: "linear returned no node for it".to_owned(),
                });
            }
        }
    }
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mutations_select_everything_an_issue_is_decoded_from() {
        // Linear answers only what the document selects: every mutation whose
        // payload is read as a whole issue needs both fragments (a real
        // `SetState` and a real hard-deadline write failed on `missing field
        // relations`, because their fixtures carried the field the document
        // never asked for).
        for operation in [SET_STATE_MUTATION, UPDATE_ISSUE_MUTATION] {
            let document = issue_document(operation);
            assert!(
                document.contains("issue { ...IssueFields ...RelationFields }"),
                "{document}"
            );
            assert!(
                document.contains("fragment IssueFields on Issue"),
                "{document}"
            );
            assert!(
                document.contains("fragment RelationFields on Issue"),
                "{document}"
            );
        }
    }

    #[test]
    fn alias_batches_hold_at_most_twenty_values() {
        let values: Vec<String> = (0..120).map(|index| format!("id-{index}")).collect();
        let batches = alias_batches(&values);
        assert_eq!(
            batches.iter().map(Vec::len).collect::<Vec<_>>(),
            [20, 20, 20, 20, 20, 20]
        );
        assert_eq!(batches.concat(), values);
        assert!(alias_batches(&[]).is_empty());
    }

    #[test]
    fn a_batch_document_aliases_the_fragment_and_binds_every_value() {
        let values = ["KFF-1".to_owned(), "KFF-2".to_owned()];
        let (document, variables) = batch_document(&values);

        assert!(document.starts_with("query Issues($i0: String!, $i1: String!)"));
        assert!(document.contains("i0: issue(id: $i0) { ...IssueFields ...RelationFields }"));
        assert!(document.contains("i1: issue(id: $i1) { ...IssueFields ...RelationFields }"));
        assert!(document.contains("fragment IssueFields on Issue"));
        assert!(document.contains("fragment RelationFields on Issue"));
        assert_eq!(
            variables,
            serde_json::json!({ "i0": "KFF-1", "i1": "KFF-2" })
        );
    }
}
