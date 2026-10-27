//! The GraphQL operations of `docs/spec/02-linear-sync.md`, on top of the
//! transport of [`crate::client`].
//!
//! Every operation is a *method* of [`LinearClient`]; the documents and the
//! fragments are the constants below. Cursor pagination is always
//! `first: 100` + `pageInfo`, and a connection that still has pages is
//! followed before the caller sees it — [`LinearClient::complete_nested`]
//! makes an issue's `children` / `relations` / `inverseRelations` complete.
//!
//! Lookups by id or identifier are batched with GraphQL aliases (≤ 50 values
//! per request, spec 02 §5). Linear declares `issue(id:): Issue!`, so one
//! unknown value can null the whole response: when a batch comes back without
//! data for a value, that batch is split in half and retried until the values
//! resolve or stand alone and report their own error.

use std::collections::{HashMap, VecDeque};

use serde::Deserialize;
use serde_json::Value;

use crate::client::{Envelope, LinearClient};
use crate::error::{Error, GraphQlError, Result};
use crate::model::{Connection, IdOnly, InverseRelationRaw, IssueRaw, PageInfo, RelationRaw};

/// The authenticated user (`viewer { id name }`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Viewer {
    /// Linear UUID.
    pub id: String,
    /// Display name.
    pub name: String,
}

/// GraphQL alias batch size of the spec.
const MAX_ALIASES: usize = 50;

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
  team { key }
  project { name }
  state { name type }
  labels(first: 100) { nodes { name } }
  parent { id }
  creator { id }
  assignee { id }
  children(first: 100) { pageInfo { hasNextPage endCursor } nodes { id } }
}
"#;

/// `relations` / `inverseRelations` of spec 02 §4.
const RELATION_FIELDS: &str = r#"
fragment RelationFields on Issue {
  relations(first: 100) {
    pageInfo { hasNextPage endCursor }
    nodes { id type relatedIssue { id } }
  }
  inverseRelations(first: 100) {
    pageInfo { hasNextPage endCursor }
    nodes { id type issue { id } }
  }
}
"#;

const VIEWER_QUERY: &str = r#"
query Viewer {
  viewer { id name }
}
"#;

const MINE_QUERY: &str = r#"
query Mine($filter: IssueFilter!, $after: String) {
  issues(filter: $filter, includeArchived: true, orderBy: updatedAt, first: 100, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes { ...IssueFields ...RelationFields }
  }
}
"#;

const CHILDREN_QUERY: &str = r#"
query Children($id: String!, $after: String) {
  issue(id: $id) {
    id
    children(first: 100, after: $after) {
      pageInfo { hasNextPage endCursor }
      nodes { id }
    }
  }
}
"#;

const RELATIONS_QUERY: &str = r#"
query Relations($id: String!, $after: String) {
  issue(id: $id) {
    id
    relations(first: 100, after: $after) {
      pageInfo { hasNextPage endCursor }
      nodes { id type relatedIssue { id } }
    }
  }
}
"#;

const INVERSE_RELATIONS_QUERY: &str = r#"
query InverseRelations($id: String!, $after: String) {
  issue(id: $id) {
    id
    inverseRelations(first: 100, after: $after) {
      pageInfo { hasNextPage endCursor }
      nodes { id type issue { id } }
    }
  }
}
"#;

/// One page of a top-level connection.
#[derive(Debug)]
pub(crate) struct Page<T> {
    pub(crate) page_info: PageInfo,
    pub(crate) nodes: Vec<T>,
}

/// `{ issues: IssueConnection! }`.
#[derive(Debug, Deserialize)]
struct MineData {
    issues: Connection<IssueRaw>,
}

/// `{ issue: { children } }`.
#[derive(Debug, Deserialize)]
struct ChildrenData {
    issue: ChildrenIssue,
}

#[derive(Debug, Deserialize)]
struct ChildrenIssue {
    children: Connection<IdOnly>,
}

/// `{ issue: { relations } }`.
#[derive(Debug, Deserialize)]
struct RelationsData {
    issue: RelationsIssue,
}

#[derive(Debug, Deserialize)]
struct RelationsIssue {
    relations: Connection<RelationRaw>,
}

/// `{ issue: { inverseRelations } }`.
#[derive(Debug, Deserialize)]
struct InverseRelationsData {
    issue: InverseRelationsIssue,
}

#[derive(Debug, Deserialize)]
struct InverseRelationsIssue {
    inverse_relations: Connection<InverseRelationRaw>,
}

/// `{ viewer: User! }`.
#[derive(Debug, Deserialize)]
struct ViewerData {
    viewer: Viewer,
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
    pub(crate) async fn viewer(&self) -> Result<Viewer> {
        let envelope: Envelope<ViewerData> =
            self.query("Viewer", VIEWER_QUERY, Value::Null).await?;
        Ok(envelope.into_data("Viewer")?.viewer)
    }

    /// One page of the "mine" issue filter.
    pub(crate) async fn mine(&self, filter: &Value, after: Option<&str>) -> Result<Page<IssueRaw>> {
        let variables = serde_json::json!({ "filter": filter, "after": after });
        let envelope: Envelope<MineData> = self
            .query(
                "Mine",
                &format!("{MINE_QUERY}{ISSUE_FIELDS}{RELATION_FIELDS}"),
                variables,
            )
            .await?;
        let connection = envelope.into_data("Mine")?.issues;
        Ok(Page {
            page_info: connection.page_info,
            nodes: connection.nodes,
        })
    }

    /// Make the nested connections of `issue` complete: the fragment asks for
    /// `first: 100`, so a bigger `children` / `relations` /
    /// `inverseRelations` needs extra requests.
    pub(crate) async fn complete_nested(&self, issue: &mut IssueRaw) -> Result<()> {
        let id = issue.id.clone();

        let mut cursor: Option<String> = None;
        while issue.children.page_info.has_next_page {
            cursor = Some(
                issue
                    .children
                    .page_info
                    .next_cursor(cursor.as_deref(), "Children")?,
            );
            let page = self.children_of(&id, cursor.as_deref()).await?;
            issue.children.nodes.extend(page.nodes);
            issue.children.page_info = page.page_info;
        }

        let mut cursor: Option<String> = None;
        while issue.relations.page_info.has_next_page {
            cursor = Some(
                issue
                    .relations
                    .page_info
                    .next_cursor(cursor.as_deref(), "Relations")?,
            );
            let page = self.relations_of(&id, cursor.as_deref()).await?;
            issue.relations.nodes.extend(page.nodes);
            issue.relations.page_info = page.page_info;
        }

        let mut cursor: Option<String> = None;
        while issue.inverse_relations.page_info.has_next_page {
            cursor = Some(
                issue
                    .inverse_relations
                    .page_info
                    .next_cursor(cursor.as_deref(), "InverseRelations")?,
            );
            let page = self.inverse_relations_of(&id, cursor.as_deref()).await?;
            issue.inverse_relations.nodes.extend(page.nodes);
            issue.inverse_relations.page_info = page.page_info;
        }

        Ok(())
    }

    async fn children_of(&self, issue_id: &str, after: Option<&str>) -> Result<Page<IdOnly>> {
        let variables = serde_json::json!({ "id": issue_id, "after": after });
        let envelope: Envelope<ChildrenData> =
            self.query("Children", CHILDREN_QUERY, variables).await?;
        let connection = envelope.into_data("Children")?.issue.children;
        Ok(Page {
            page_info: connection.page_info,
            nodes: connection.nodes,
        })
    }

    async fn relations_of(&self, issue_id: &str, after: Option<&str>) -> Result<Page<RelationRaw>> {
        let variables = serde_json::json!({ "id": issue_id, "after": after });
        let envelope: Envelope<RelationsData> =
            self.query("Relations", RELATIONS_QUERY, variables).await?;
        let connection = envelope.into_data("Relations")?.issue.relations;
        Ok(Page {
            page_info: connection.page_info,
            nodes: connection.nodes,
        })
    }

    async fn inverse_relations_of(
        &self,
        issue_id: &str,
        after: Option<&str>,
    ) -> Result<Page<InverseRelationRaw>> {
        let variables = serde_json::json!({ "id": issue_id, "after": after });
        let envelope: Envelope<InverseRelationsData> = self
            .query("InverseRelations", INVERSE_RELATIONS_QUERY, variables)
            .await?;
        let connection = envelope
            .into_data("InverseRelations")?
            .issue
            .inverse_relations;
        Ok(Page {
            page_info: connection.page_info,
            nodes: connection.nodes,
        })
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

    /// Resolve `values` with aliased `issue(id:)` lookups, ≤ 50 per request.
    async fn issue_batch(
        &self,
        values: &[String],
    ) -> Result<(HashMap<String, IssueRaw>, Vec<Unavailable>)> {
        let mut queue: VecDeque<Vec<String>> = alias_batches(values).into();
        let mut found: HashMap<String, IssueRaw> = HashMap::new();
        let mut unavailable = Vec::new();

        while let Some(batch) = queue.pop_front() {
            let outcome = self.issue_batch_request(&batch).await?;
            found.extend(outcome.resolved);

            // An error on a value is definitive: it is unknown or out of
            // reach. A value that came back with neither data nor an error
            // was nulled by a sibling's error on a non-null field
            // (`issue(id:): Issue!`), so it is retried on its own until the
            // batch narrows down to the culprit.
            let mut unexplained = Vec::new();
            for (value, error) in outcome.unavailable {
                match error {
                    Some(error) => unavailable.push(Unavailable { value, error }),
                    None => unexplained.push(value),
                }
            }
            if unexplained.is_empty() {
                continue;
            }
            if unexplained.len() == 1 {
                return Err(Error::Empty {
                    operation: "Issues",
                });
            }
            let middle = unexplained.len() / 2;
            queue.push_back(unexplained[..middle].to_vec());
            queue.push_back(unexplained[middle..].to_vec());
        }

        Ok((found, unavailable))
    }

    /// One aliased batch request.
    async fn issue_batch_request(&self, values: &[String]) -> Result<BatchOutcome> {
        let (document, variables) = batch_document(values);
        let envelope: Envelope<HashMap<String, Option<IssueRaw>>> =
            self.query("Issues", &document, variables).await?;
        let data = envelope.data.unwrap_or_default();
        let errors: HashMap<&str, &GraphQlError> = envelope
            .errors
            .iter()
            .filter_map(|error| Some((error.alias()?, error)))
            .collect();

        let mut outcome = BatchOutcome::default();
        for (index, value) in values.iter().enumerate() {
            let alias = format!("i{index}");
            match data.get(&alias).and_then(Option::as_ref) {
                Some(issue) => {
                    outcome.resolved.insert(value.clone(), issue.clone());
                }
                None => outcome.unavailable.push((
                    value.clone(),
                    errors.get(alias.as_str()).map(|e| (*e).clone()),
                )),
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
    /// The values without a node, with the error Linear attached to them (if
    /// any).
    unavailable: Vec<(String, Option<GraphQlError>)>,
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
    fn alias_batches_hold_at_most_fifty_values() {
        let values: Vec<String> = (0..120).map(|index| format!("id-{index}")).collect();
        let batches = alias_batches(&values);
        assert_eq!(
            batches.iter().map(Vec::len).collect::<Vec<_>>(),
            [50, 50, 20]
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
