//! The GraphQL nodes Linear sends, and their conversion to the cached rows of
//! `docs/spec/01-data-model.md`.
//!
//! These types mirror the wire format one to one (hence the `camelCase`
//! renames) so that [`IssueRaw::to_row`] can keep the node verbatim in
//! `issue.raw_json`. Conversions fail loudly on anything Linear should never
//! send: a workflow state outside the six of the data model, a priority
//! outside `0..=4`, a `dueDate` that is not `YYYY-MM-DD`.

use autosched_core::issue::StateType;
use autosched_db::repo::relations::BLOCKS;
use autosched_db::row::{IssueRelationRow, IssueRow};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// `PageInfo` of a cursor-paginated connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageInfo {
    pub(crate) has_next_page: bool,
    #[serde(default)]
    pub(crate) end_cursor: Option<String>,
}

impl PageInfo {
    /// The cursor to follow, failing when Linear claims there is a next page
    /// without offering a cursor that moves forward (which would loop).
    pub(crate) fn next_cursor(
        &self,
        previous: Option<&str>,
        operation: &'static str,
    ) -> Result<String> {
        match self.end_cursor.as_deref() {
            Some(cursor) if Some(cursor) != previous => Ok(cursor.to_owned()),
            _ => Err(Error::MissingEndCursor { operation }),
        }
    }
}

/// A Relay connection as far as this crate needs it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Connection<T> {
    pub(crate) page_info: PageInfo,
    pub(crate) nodes: Vec<T>,
}

/// `relationship #label` — just the id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct IdOnly {
    pub(crate) id: String,
}

/// `team { id key }`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct TeamRaw {
    pub(crate) id: String,
    pub(crate) key: String,
}

/// `project { name }`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ProjectRaw {
    pub(crate) name: String,
}

/// `state { id name type }`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StateRaw {
    pub(crate) id: String,
    pub(crate) name: String,
    #[serde(rename = "type")]
    pub(crate) state_type: String,
}

/// One workflow state of a team (`docs/spec/02-linear-sync.md` §Mutations).
///
/// The states are what the "Mark done" and "Mark canceled" commands offer: the
/// id is what an `issueUpdate` sends, the type says which of the two commands
/// a state answers, and the position is Linear's own order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowState {
    /// Linear UUID.
    pub id: String,
    /// Name as configured in Linear, e.g. `In Production`.
    pub name: String,
    /// `triage` / `backlog` / `unstarted` / `started` / `completed` /
    /// `canceled` / `duplicate`.
    #[serde(rename = "type")]
    pub state_type: String,
    /// Linear's order of the states inside the team.
    pub position: f64,
}

/// The workflow states of one team, as the sync caches them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamStates {
    /// Linear UUID of the team.
    pub id: String,
    /// Team key, e.g. `KFF`.
    pub key: String,
    /// Team name.
    pub name: String,
    /// Every state of the team, in Linear's order.
    pub states: Vec<WorkflowState>,
}

/// `labels { nodes { name } }`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LabelsRaw {
    pub(crate) nodes: Vec<LabelRaw>,
}

/// One label of an issue: the fragment of spec 02 §4 only asks for its name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LabelRaw {
    pub(crate) name: String,
}

/// One `IssueLabel` of the workspace, as the label catalog caches it
/// (`docs/spec/02-linear-sync.md` §Mutations).
///
/// Linear has labels at the workspace level and per team; a quick action looks
/// one up **by name**, never creating it, so the cache has to keep the id the
/// write will send and the team the label belongs to (`None` = workspace-wide).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceLabel {
    /// Linear UUID, what `issueUpdate(addedLabelIds:)` sends.
    pub id: String,
    /// Name as configured in Linear, e.g. `Hard Deadline`.
    pub name: String,
    /// Linear UUID of the owning team; `None` for a workspace-level label.
    pub team_id: Option<String>,
}

/// One node of `issueLabels`, in Linear's wire shape.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IssueLabelRaw {
    pub(crate) id: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) team: Option<IdOnly>,
}

impl IssueLabelRaw {
    pub(crate) fn into_label(self) -> WorkspaceLabel {
        WorkspaceLabel {
            id: self.id,
            name: self.name,
            team_id: self.team.map(|team| team.id),
        }
    }
}

/// The label named `name` that applies to an issue of `team_id`
/// (`docs/spec/02-linear-sync.md` §Mutations).
///
/// Linear scopes labels to a team or to the whole workspace, and a name can
/// exist in both; the team's own label wins, because that is the one the issue's
/// team sees. Nothing is ever created here: a name Linear does not have is an
/// error the page shows.
pub(crate) fn find_label<'a>(
    labels: &'a [WorkspaceLabel],
    name: &str,
    team_id: Option<&str>,
) -> Option<&'a WorkspaceLabel> {
    let same_name = |label: &WorkspaceLabel| label.name.eq_ignore_ascii_case(name);
    labels
        .iter()
        .find(|label| same_name(label) && label.team_id.as_deref() == team_id)
        .or_else(|| {
            labels
                .iter()
                .find(|label| same_name(label) && label.team_id.is_none())
        })
        .or_else(|| labels.iter().find(|label| same_name(label)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn label(id: &str, name: &str, team: Option<&str>) -> WorkspaceLabel {
        WorkspaceLabel {
            id: id.to_owned(),
            name: name.to_owned(),
            team_id: team.map(str::to_owned),
        }
    }

    #[test]
    fn a_labels_team_wins_over_the_workspace_one_with_the_same_name() {
        let labels = vec![
            label("global", "Hard Deadline", None),
            label("team", "hard deadline", Some("T1")),
            label("other", "Hard Deadline", Some("T2")),
        ];

        assert_eq!(
            find_label(&labels, "Hard Deadline", Some("T1")).unwrap().id,
            "team",
            "the team's own label is the one its issues see"
        );
        assert_eq!(
            find_label(&labels, "hard deadline", Some("T2")).unwrap().id,
            "other"
        );
        assert_eq!(
            find_label(&labels, "HARD DEADLINE", Some("T3")).unwrap().id,
            "global",
            "a team without its own label uses the workspace one"
        );
        assert_eq!(find_label(&labels, "Urgent", Some("T1")), None);
    }

    /// Linear always sends the close timestamp of a closed issue; the row the
    /// sync writes keeps it (spec 08 §Work buckets reads it).
    #[test]
    fn a_closed_issue_keeps_its_close_timestamp() {
        let raw: IssueRaw = serde_json::from_value(serde_json::json!({
            "id": "id-1", "identifier": "KFF-1", "title": "Done",
            "url": "https://linear.app/KFF-1", "priority": 3.0, "sortOrder": 1.0,
            "createdAt": "2026-10-01T08:00:00.000Z",
            "updatedAt": "2026-10-05T08:00:00.000Z",
            "completedAt": "2026-10-04T08:00:00.000Z",
            "canceledAt": null,
            "team": {"id": "t1", "key": "KFF"},
            "state": {"id": "s1", "name": "Done", "type": "completed"},
            "labels": {"nodes": []},
            "children": {"pageInfo": {"hasNextPage": false}, "nodes": []},
            "relations": {"pageInfo": {"hasNextPage": false}, "nodes": []},
            "inverseRelations": {"pageInfo": {"hasNextPage": false}, "nodes": []}
        }))
        .unwrap();

        let row = raw
            .to_row("user-me", 1, "2026-10-05T00:00:00Z".parse().unwrap())
            .unwrap();
        assert_eq!(
            row.completed_at,
            Some("2026-10-04T08:00:00Z".parse().unwrap())
        );
        assert_eq!(row.canceled_at, None);
        assert_eq!(
            row.to_issue_node().unwrap().closed_at,
            Some("2026-10-04T08:00:00Z".parse().unwrap()),
            "the graph node carries the completed_at of the row"
        );
    }
}

/// One entry of `relations`: this issue is the source of the relation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RelationRaw {
    pub(crate) id: String,
    #[serde(rename = "type")]
    pub(crate) relation_type: String,
    pub(crate) related_issue: IdOnly,
}

/// One entry of `inverseRelations`: this issue is the target of the relation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InverseRelationRaw {
    pub(crate) id: String,
    #[serde(rename = "type")]
    pub(crate) relation_type: String,
    pub(crate) issue: IdOnly,
}

/// An `Issue` node as the fragment of `docs/spec/02-linear-sync.md` selects it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IssueRaw {
    pub(crate) id: String,
    pub(crate) identifier: String,
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) description: Option<String>,
    pub(crate) url: String,
    /// Linear priority: `0` none … `4` low (a `Float!` on the wire).
    pub(crate) priority: f64,
    #[serde(default)]
    pub(crate) estimate: Option<f64>,
    #[serde(default)]
    pub(crate) due_date: Option<String>,
    pub(crate) sort_order: f64,
    #[serde(default)]
    pub(crate) sub_issue_sort_order: Option<f64>,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) updated_at: DateTime<Utc>,
    #[serde(default)]
    pub(crate) started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub(crate) completed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub(crate) canceled_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub(crate) archived_at: Option<DateTime<Utc>>,
    pub(crate) team: TeamRaw,
    #[serde(default)]
    pub(crate) project: Option<ProjectRaw>,
    pub(crate) state: StateRaw,
    pub(crate) labels: LabelsRaw,
    #[serde(default)]
    pub(crate) parent: Option<IdOnly>,
    #[serde(default)]
    pub(crate) creator: Option<IdOnly>,
    #[serde(default)]
    pub(crate) assignee: Option<IdOnly>,
    pub(crate) children: Connection<IdOnly>,
    pub(crate) relations: Connection<RelationRaw>,
    pub(crate) inverse_relations: Connection<InverseRelationRaw>,
}

impl IssueRaw {
    /// The Linear UUID of the creator, when there is one.
    pub(crate) fn creator_id(&self) -> Option<&str> {
        self.creator.as_ref().map(|user| user.id.as_str())
    }

    /// The Linear UUID of the assignee, when there is one.
    pub(crate) fn assignee_id(&self) -> Option<&str> {
        self.assignee.as_ref().map(|user| user.id.as_str())
    }

    /// The row to cache for this node.
    ///
    /// `me` is the Linear user id of the sync (the account's `viewer`),
    /// `account_id` the Linear account it was pulled for, `now` the
    /// `synced_at` timestamp.
    pub(crate) fn to_row(&self, me: &str, account_id: i32, now: DateTime<Utc>) -> Result<IssueRow> {
        let priority = self.priority()?;
        let due_date = self.due_date()?;
        let labels = self
            .labels
            .nodes
            .iter()
            .map(|label| label.name.clone())
            .collect::<Vec<_>>();
        Ok(IssueRow {
            id: self.id.clone(),
            identifier: self.identifier.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            url: self.url.clone(),
            team_key: self.team.key.clone(),
            project_name: self.project.as_ref().map(|project| project.name.clone()),
            state_name: self.state.name.clone(),
            state_id: Some(self.state.id.clone()),
            state_type: self.validated_state_type()?.to_owned(),
            priority,
            linear_estimate: self.estimate,
            due_date,
            labels_json: serde_json::to_string(&labels)?,
            parent_id: self.parent.as_ref().map(|parent| parent.id.clone()),
            sort_order: self.sort_order,
            sub_issue_sort_order: self.sub_issue_sort_order,
            creator_id: self.creator_id().map(str::to_owned),
            assignee_id: self.assignee_id().map(str::to_owned),
            created_at: self.created_at,
            updated_at: self.updated_at,
            started_at: self.started_at,
            completed_at: self.completed_at,
            canceled_at: self.canceled_at,
            archived_at: self.archived_at,
            is_mine: self.creator_id() == Some(me) || self.assignee_id() == Some(me),
            // The account this run syncs (`docs/spec/13-multi-account.md`:
            // one `sync` call per account), so a row knows which workspace it
            // came from.
            account_id: Some(account_id),
            // The node exactly as Linear sent it (plus any nested page this
            // crate had to fetch separately to make it complete).
            raw_json: serde_json::to_string(self)?,
            synced_at: now,
        })
    }

    /// `issue_relation` rows of this node: the relations it is the source of,
    /// plus the inverse ones (where it is the target). The row is always
    /// `(source, target, type)`, so `blocks` reads "`issue_id` blocks
    /// `related_issue_id`" (`docs/spec/01-data-model.md`).
    ///
    /// Relations can be listed twice (once from each side); the upsert is
    /// keyed by the Linear relation id, so that is harmless.
    pub(crate) fn relation_rows(&self) -> Vec<IssueRelationRow> {
        let outgoing = self
            .relations
            .nodes
            .iter()
            .map(|relation| IssueRelationRow {
                id: relation.id.clone(),
                issue_id: self.id.clone(),
                related_issue_id: relation.related_issue.id.clone(),
                relation_type: relation.relation_type.clone(),
            });
        let incoming = self
            .inverse_relations
            .nodes
            .iter()
            .map(|relation| IssueRelationRow {
                id: relation.id.clone(),
                issue_id: relation.issue.id.clone(),
                related_issue_id: self.id.clone(),
                relation_type: relation.relation_type.clone(),
            });
        outgoing.chain(incoming).collect()
    }

    /// Ids of the issues that must be cached for this node to be usable
    /// (spec 02 §3): its ancestors and descendants, and both sides of every
    /// `blocks` relation it takes part in.
    pub(crate) fn closure_neighbours(&self) -> ClosureNeighbours<'_> {
        let blockers = self
            .relations
            .nodes
            .iter()
            .filter(|relation| relation.relation_type == BLOCKS)
            .map(|relation| relation.related_issue.id.as_str())
            .chain(
                self.inverse_relations
                    .nodes
                    .iter()
                    .filter(|relation| relation.relation_type == BLOCKS)
                    .map(|relation| relation.issue.id.as_str()),
            );
        ClosureNeighbours {
            parent: self.parent.as_ref().map(|parent| parent.id.as_str()),
            children: self
                .children
                .nodes
                .iter()
                .map(|child| child.id.as_str())
                .collect(),
            blockers: blockers.collect(),
        }
    }

    /// Linear's priority as the `0..=4` integer of the data model.
    fn priority(&self) -> Result<i32> {
        let integral = self.priority.fract() == 0.0;
        if integral && (0.0..=4.0).contains(&self.priority) {
            return Ok(self.priority as i32);
        }
        Err(self.invalid(format!(
            "priority {} is outside Linear's 0..=4",
            self.priority
        )))
    }

    /// Linear's `TimelessDate` as the `YYYY-MM-DD` of the data model.
    fn due_date(&self) -> Result<Option<NaiveDate>> {
        let Some(value) = self.due_date.as_deref() else {
            return Ok(None);
        };
        NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map(Some)
            .map_err(|_| self.invalid(format!("dueDate {value:?} is not YYYY-MM-DD")))
    }

    /// `state.type` checked against the values of the data model.
    fn validated_state_type(&self) -> Result<&str> {
        let value = self.state.state_type.as_str();
        if serde_json::from_value::<StateType>(serde_json::Value::String(value.to_owned())).is_err()
        {
            return Err(self.invalid(format!("unknown workflow state type {value:?}")));
        }
        Ok(value)
    }

    fn invalid(&self, message: String) -> Error {
        Error::InvalidIssue {
            identifier: self.identifier.clone(),
            message,
        }
    }
}

/// The ids `docs/spec/02-linear-sync.md` §3 asks to fetch around an issue.
pub(crate) struct ClosureNeighbours<'a> {
    /// The parent, when the issue has one.
    pub(crate) parent: Option<&'a str>,
    /// The direct children.
    pub(crate) children: Vec<&'a str>,
    /// Both sides of every `blocks` relation the issue takes part in.
    pub(crate) blockers: Vec<&'a str>,
}
