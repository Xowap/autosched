//! `FakeLinear`: Linear's GraphQL API over a local HTTP server
//! (`docs/spec/10-e2e.md`).
//!
//! The workspace it serves **is** the demo fixture: the issues come from
//! `autosched_app::demo::issue_rows` (the rows `--demo` seeds), the relations
//! from `demo::blockers()`, the viewer from `demo::viewer()`. There is no
//! second copy of the fixture, so a sync of `FakeLinear` writes exactly what
//! the demo dataset writes.
//!
//! It implements the operations the real client sends — `Viewer`, `Mine`,
//! `Nested` and the aliased `Issues` batch — with Linear's own semantics: the
//! `mine` filter (`assignee`/`creator` `isMe`, plus the `updatedAt >` cursor of
//! an incremental sync), cursor pagination (`pageInfo`, `after`) and the
//! `issue(id:): Issue!` error shape of a batch. A scenario can force pagination
//! with [`FakeLinear::with_page_size`] and mutate the workspace with
//! [`FakeLinear::close`] and [`FakeLinear::add`] (spec 10, E2E-2 step 3).

use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use autosched_app::demo::{self, Lifecycle};
use autosched_db::row::IssueRow;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use wiremock::MockServer;

use crate::fake::{self, body};

/// A Linear GraphQL endpoint serving the demo workspace.
pub struct FakeLinear {
    runtime: Arc<tokio::runtime::Runtime>,
    server: MockServer,
    state: Arc<Mutex<Workspace>>,
}

/// Everything the fake knows: the workspace, who "me" is, and how it pages.
struct Workspace {
    viewer: Value,
    me: String,
    issues: Vec<Issue>,
    /// The largest page this fixture serves. A server may return fewer nodes
    /// than the client asked for, which is how a scenario exercises the
    /// follow-up pages without inventing a bigger workspace; a scenario lowers
    /// it with [`FakeLinear::with_page_size`].
    page_size: usize,
    /// Minutes the mutations of this fixture are ahead of the demo instant, so
    /// an incremental sync sees them (spec 02 §Incremental).
    tick: i64,
}

/// One issue of the workspace, in the shape the GraphQL fragments select.
struct Issue {
    id: String,
    identifier: String,
    title: String,
    description: Option<String>,
    url: String,
    team_key: String,
    /// The Linear project the issue belongs to (spec 01 `issue.project_name`).
    project: Option<String>,
    /// The Linear `state.name`, as `docs/spec/01-data-model.md` stores it.
    state_name: String,
    /// The slug of that state in the demo's own table
    /// ([`demo::workflow_states`]): the fake serves the demo workspace, so its
    /// state ids are the ids `--demo` caches (`KFF-done`, never `KFF-Done`).
    state_slug: String,
    state_type: String,
    priority: i32,
    estimate: Option<f64>,
    due_date: Option<String>,
    sort_order: f64,
    sub_issue_sort_order: Option<f64>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    canceled_at: Option<DateTime<Utc>>,
    archived_at: Option<DateTime<Utc>>,
    labels: Vec<String>,
    parent_id: Option<String>,
    creator_id: Option<String>,
    assignee_id: Option<String>,
    /// Ids of the direct children, in the workspace's order.
    children: Vec<String>,
    /// `(relation id, related issue id)` of the relations this issue is the
    /// source of, and of the inverse ones (spec 01: `blocks`).
    relations: Vec<(String, String)>,
    inverse_relations: Vec<(String, String)>,
}

/// The cursor prefix of this fake (`cursor:<index>`).
const CURSOR_PREFIX: &str = "cursor:";

/// Every relation of the demo workspace is a `blocks` relation
/// (`docs/spec/01-data-model.md`).
const BLOCKS: &str = "blocks";

/// The Linear UUID this fake gives one of the workspace's teams.
fn team_id_of(team_key: &str) -> String {
    format!("team-{team_key}")
}

/// The slug of the demo state Linear shows as `name` (`Done` → `done`).
///
/// The demo workspace is the only thing this fake knows
/// (`docs/spec/10-e2e.md`: the fake serves the demo fixture), so a state name
/// outside its table is a bug in the fixture, not something to guess at.
fn state_slug_of(name: &str) -> Result<String> {
    demo::state_named(name)
        .map(|(slug, _, _, _)| slug.to_owned())
        .with_context(|| format!("the demo workspace has no state named {name:?}"))
}

impl FakeLinear {
    /// Serve the demo workspace, one page of up to 100 nodes.
    pub fn start() -> Result<Self> {
        Self::with_page_size(100)
    }

    /// Serve the demo workspace, paginating every connection by `page_size`.
    pub fn with_page_size(page_size: usize) -> Result<Self> {
        if page_size == 0 {
            bail!("a page holds at least one node");
        }
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .context("starting the FakeLinear runtime")?,
        );
        let server = fake::server(&runtime);
        let state = Arc::new(Mutex::new(Workspace::demo(page_size)?));

        {
            let state = Arc::clone(&state);
            fake::mount(
                &runtime,
                &server,
                "POST",
                Some("/graphql"),
                move |request| {
                    let answer = match body(request) {
                        Ok(body) => state.lock().expect("the workspace lock").answer(&body),
                        Err(error) => Err(format!("{error}: the body was not GraphQL")),
                    };
                    match answer {
                        Ok(value) => fake::json(200, value),
                        // A document or an argument the fake does not implement is
                        // a GraphQL error, never an empty answer: a scenario must
                        // not pass against a fake that silently ignored what it was
                        // asked.
                        Err(message) => {
                            fake::json(200, json!({ "errors": [ { "message": message } ] }))
                        }
                    }
                },
            );
        }

        Ok(Self {
            runtime,
            server,
            state,
        })
    }

    /// The endpoint a Linear account is pointed at (`base_url`).
    pub fn base_url(&self) -> String {
        format!("{}/graphql", self.server.uri())
    }

    /// Close `identifier` (→ done), as if somebody had finished it.
    pub fn close(&self, identifier: &str) -> Result<()> {
        let mut state = self.state.lock().expect("the workspace lock");
        state.tick += 1;
        let now = demo::now() + TimeDelta::minutes(state.tick);
        let issue = state
            .issue_mut(identifier)
            .with_context(|| format!("FakeLinear has no issue {identifier}"))?;
        issue.state_name = Lifecycle::Completed.state_name().to_owned();
        issue.state_slug = state_slug_of(&issue.state_name)?;
        issue.state_type = Lifecycle::Completed.state_type().to_owned();
        issue.completed_at = Some(now);
        issue.updated_at = now;
        Ok(())
    }

    /// Add an issue to the workspace, under its parent when it has one.
    ///
    /// Returns the new issue's Linear UUID.
    pub fn add(&self, issue: NewIssue) -> Result<String> {
        let mut state = self.state.lock().expect("the workspace lock");
        state.tick += 1;
        let now = demo::now() + TimeDelta::minutes(state.tick);
        let (team_key, number) = split_identifier(&issue.identifier)?;
        let id = demo::issue_id(&issue.identifier);
        let me = state.me.clone();

        state.issues.push(Issue {
            id: id.clone(),
            identifier: issue.identifier.clone(),
            title: issue.title,
            description: None,
            url: format!("https://linear.app/autosched/issue/{}", issue.identifier),
            team_key,
            project: None,
            state_name: issue.state.state_name().to_owned(),
            state_slug: state_slug_of(issue.state.state_name())?,
            state_type: issue.state.state_type().to_owned(),
            priority: i32::from(issue.priority),
            estimate: None,
            due_date: None,
            sort_order: number,
            sub_issue_sort_order: None,
            created_at: now,
            updated_at: now,
            started_at: None,
            completed_at: None,
            canceled_at: None,
            archived_at: None,
            labels: Vec::new(),
            parent_id: issue.parent.clone().map(|parent| demo::issue_id(&parent)),
            creator_id: Some(me.clone()),
            assignee_id: Some(me),
            children: Vec::new(),
            relations: Vec::new(),
            inverse_relations: Vec::new(),
        });

        if let Some(parent) = &issue.parent {
            state
                .issue_mut(parent)
                .with_context(|| format!("FakeLinear has no parent {parent}"))?
                .children
                .push(id.clone());
        }
        Ok(id)
    }

    /// The identifiers of the workspace, in the order it serves them.
    pub fn identifiers(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("the workspace lock")
            .issues
            .iter()
            .map(|issue| issue.identifier.clone())
            .collect()
    }

    /// The Linear state of `identifier`, as the workspace holds it: the slug
    /// this fake builds the state id from, and the name Linear shows.
    ///
    /// Only an `issueUpdate` moves an issue here (spec 02 §Mutations), so what
    /// this answers is what the application's mutation really did.
    pub fn state_of(&self, identifier: &str) -> Result<(String, String)> {
        let state = self.state.lock().expect("the workspace lock");
        let issue = state
            .issues
            .iter()
            .find(|issue| issue.identifier == identifier)
            .with_context(|| format!("FakeLinear has no issue {identifier}"))?;
        Ok((issue.state_slug.clone(), issue.state_name.clone()))
    }

    /// How many requests the server answered (a cheap liveness check).
    pub fn requests(&self) -> usize {
        self.runtime
            .block_on(self.server.received_requests())
            .map(|requests| requests.len())
            .unwrap_or(0)
    }
}

/// An issue [`FakeLinear::add`] creates.
pub struct NewIssue {
    identifier: String,
    title: String,
    state: Lifecycle,
    priority: u8,
    parent: Option<String>,
}

impl NewIssue {
    /// An unstarted issue of no priority.
    pub fn new(identifier: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            identifier: identifier.into(),
            title: title.into(),
            state: Lifecycle::Unstarted,
            priority: 0,
            parent: None,
        }
    }

    /// The lifecycle state.
    pub fn state(mut self, state: Lifecycle) -> Self {
        self.state = state;
        self
    }

    /// Linear priority (`0` none … `4` low).
    pub fn priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    /// The parent issue, for a new member of a sequence.
    pub fn parent(mut self, parent: impl Into<String>) -> Self {
        self.parent = Some(parent.into());
        self
    }
}

impl Workspace {
    /// The demo workspace, in Linear's wire shape.
    fn demo(page_size: usize) -> Result<Self> {
        let rows = demo::issue_rows(demo::ACCOUNT_ID)?;
        let relations = demo::blockers()
            .iter()
            .map(|(blocker, blocked)| {
                (
                    demo::row_id("relation", &format!("{blocker}->{blocked}")),
                    demo::issue_id(blocker),
                    demo::issue_id(blocked),
                )
            })
            .collect::<Vec<_>>();

        let mut issues = Vec::with_capacity(rows.len());
        for row in &rows {
            let id = row.id.clone();
            let children = rows
                .iter()
                .filter(|candidate| candidate.parent_id.as_deref() == Some(id.as_str()))
                .map(|child| child.id.clone())
                .collect();
            let outgoing = relations
                .iter()
                .filter(|(_, blocker, _)| *blocker == id)
                .map(|(relation, _, blocked)| (relation.clone(), blocked.clone()))
                .collect();
            let incoming = relations
                .iter()
                .filter(|(_, _, blocked)| *blocked == id)
                .map(|(relation, blocker, _)| (relation.clone(), blocker.clone()))
                .collect();
            issues.push(Issue::from_row(row, children, outgoing, incoming)?);
        }

        Ok(Self {
            viewer: serde_json::to_value(demo::viewer()).context("serialising the demo viewer")?,
            me: demo::USER.to_owned(),
            issues,
            page_size,
            tick: 0,
        })
    }

    /// The workflow states of the team `team_id` names (spec 02 §Mutations):
    /// the demo workspace's own table, so the ids a sync caches are the ids
    /// `demo::state_id` builds (`KFF-done`) and the three `completed` states of
    /// the fixture make **Mark done** the menu of spec 08.
    fn team_states(&self, team_id: &str) -> Value {
        let key = self
            .issues
            .iter()
            .map(|issue| issue.team_key.as_str())
            .find(|key| team_id_of(key) == team_id)
            .unwrap_or_default();
        json!({
            "id": team_id,
            "key": key,
            "name": key,
            "states": {
                "pageInfo": { "hasNextPage": false, "endCursor": Value::Null },
                "nodes": demo::workflow_states()
                    .iter()
                    .map(|(slug, name, state_type, position)| json!({
                        "id": demo::state_id(key, slug),
                        "name": name,
                        "type": state_type,
                        "position": position,
                    }))
                    .collect::<Vec<_>>(),
            },
        })
    }

    /// `issueUpdate(id:, input: { stateId: })`: move an issue to another state
    /// of its team and answer the issue as Linear would (spec 02 §Mutations).
    fn set_state(&mut self, variables: &Value) -> std::result::Result<Value, String> {
        let id = variables
            .get("id")
            .and_then(Value::as_str)
            .ok_or("the mutation carries no issue id")?;
        let state = variables
            .get("stateId")
            .and_then(Value::as_str)
            .ok_or("the mutation carries no state id")?;

        let index = self
            .issues
            .iter()
            .position(|issue| issue.id == id)
            .ok_or_else(|| format!("no issue {id} is cached"))?;
        // The state is one of the issue's own team's (`team-<KEY>-<slug>`): the
        // demo table says which, and a state of another team is an error.
        let (slug, name, state_type) = demo::workflow_states()
            .iter()
            .find(|(slug, _, _, _)| demo::state_id(&self.issues[index].team_key, slug) == state)
            .map(|(slug, name, state_type, _)| (*slug, *name, *state_type))
            .ok_or_else(|| format!("no state {state} belongs to the issue {id}"))?;

        self.issues[index].state_slug = slug.to_owned();
        self.issues[index].state_name = name.to_owned();
        self.issues[index].state_type = state_type.to_owned();
        let issue = &self.issues[index];
        let limit = self.page_size;
        Ok(json!({
            "data": { "issueUpdate": { "success": true, "issue": self.node(issue, limit) } }
        }))
    }

    fn issue_mut(&mut self, identifier: &str) -> Option<&mut Issue> {
        self.issues
            .iter_mut()
            .find(|issue| issue.identifier == identifier)
    }

    /// Answer one GraphQL request.
    fn answer(&mut self, request: &Value) -> std::result::Result<Value, String> {
        let document = request
            .get("query")
            .and_then(Value::as_str)
            .ok_or("the request carries no GraphQL document")?;
        let variables = request.get("variables").cloned().unwrap_or(Value::Null);
        let limit = self.page_limit(document);

        if document.contains("query Viewer") {
            return Ok(json!({ "data": { "viewer": self.viewer } }));
        }
        if document.contains("query Mine") {
            return Ok(json!({ "data": { "issues": self.mine(&variables, limit)? } }));
        }
        if document.contains("query Nested") {
            return Ok(json!({ "data": { "issue": self.nested(&variables, limit)? } }));
        }
        if document.contains("query Issues") {
            return self.batch(document, &variables, limit);
        }
        if document.contains("query TeamStates") {
            let team = variables
                .get("id")
                .and_then(Value::as_str)
                .ok_or("the TeamStates query carries no team id")?;
            return Ok(json!({ "data": { "team": self.team_states(team) } }));
        }
        if document.contains("mutation SetState") {
            return self.set_state(&variables);
        }
        Err(format!(
            "FakeLinear does not implement this document: {}",
            document.lines().next().unwrap_or("")
        ))
    }

    /// The page this fixture serves for a request: its own size, never more
    /// nodes than the `first:` the document asks for.
    fn page_limit(&self, document: &str) -> usize {
        requested_first(document).map_or(self.page_size, |first| self.page_size.min(first))
    }

    /// `issues(filter:, after:, first:)`.
    fn mine(&self, variables: &Value, limit: usize) -> std::result::Result<Value, String> {
        let filter = MineFilter::parse(variables.get("filter").unwrap_or(&Value::Null))?;
        let matching: Vec<&Issue> = self
            .issues
            .iter()
            .filter(|issue| filter.accepts(issue, &self.me))
            .collect();
        let page = self.page(
            &matching,
            variables.get("after").and_then(Value::as_str),
            limit,
        )?;
        Ok(json!({
            "pageInfo": { "hasNextPage": page.has_next, "endCursor": page.end_cursor },
            "nodes": page
                .nodes
                .iter()
                .map(|issue| self.node(issue, limit))
                .collect::<Vec<_>>(),
        }))
    }

    /// `issue(id:, children:, relations:, inverseRelations:)`.
    fn nested(&self, variables: &Value, limit: usize) -> std::result::Result<Value, String> {
        let id = variables
            .get("id")
            .and_then(Value::as_str)
            .ok_or("the Nested query carries no id")?;
        let issue = self
            .lookup(id)
            .ok_or_else(|| format!("Entity not found: Issue {id}"))?;
        Ok(json!({
            "id": issue.id,
            "children": self.children(
                issue,
                variables.get("children").and_then(Value::as_str),
                limit,
            )?,
            "relations": self.relations(
                issue,
                variables.get("relations").and_then(Value::as_str),
                limit,
            )?,
            "inverseRelations": self.inverse_relations(
                issue,
                variables.get("inverseRelations").and_then(Value::as_str),
                limit,
            )?,
        }))
    }

    /// The aliased `issue(id: $iN)` batch lookups.
    fn batch(
        &self,
        document: &str,
        variables: &Value,
        limit: usize,
    ) -> std::result::Result<Value, String> {
        let aliases = aliases_of(document);
        if aliases.is_empty() {
            return Err("the Issues document has no aliased lookups".to_owned());
        }

        let mut data = serde_json::Map::new();
        let mut errors = Vec::new();
        for (alias, variable) in aliases {
            let value = variables
                .get(&variable)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("the batch binds no value to ${variable}"))?;
            match self.lookup(value) {
                Some(issue) => {
                    data.insert(alias, self.node(issue, limit));
                }
                None => {
                    // Linear declares `issue(id:): Issue!`: an unknown value is
                    // an error attached to the alias, which is how the client
                    // records an unknown identifier (spec 02 §5).
                    data.insert(alias.clone(), Value::Null);
                    errors.push(json!({
                        "message": format!("Entity not found: Issue {value}"),
                        "path": [alias],
                    }));
                }
            }
        }

        let mut response = json!({ "data": data });
        if !errors.is_empty() {
            response
                .as_object_mut()
                .expect("the response is an object")
                .insert("errors".to_owned(), Value::Array(errors));
        }
        Ok(response)
    }

    /// The issue looked up by Linear UUID or by identifier (`issue(id:)`
    /// accepts both).
    fn lookup(&self, value: &str) -> Option<&Issue> {
        self.issues
            .iter()
            .find(|issue| issue.id == value)
            .or_else(|| {
                self.issues
                    .iter()
                    .find(|issue| issue.identifier.eq_ignore_ascii_case(value))
            })
    }

    /// One issue, with the connections of the `IssueFields` fragment.
    fn node(&self, issue: &Issue, limit: usize) -> Value {
        json!({
            "id": issue.id,
            "identifier": issue.identifier,
            "title": issue.title,
            "description": issue.description,
            "url": issue.url,
            "priority": f64::from(issue.priority),
            "estimate": issue.estimate,
            "dueDate": issue.due_date,
            "sortOrder": issue.sort_order,
            "subIssueSortOrder": issue.sub_issue_sort_order,
            "createdAt": issue.created_at,
            "updatedAt": issue.updated_at,
            "startedAt": issue.started_at,
            "completedAt": issue.completed_at,
            "canceledAt": issue.canceled_at,
            "archivedAt": issue.archived_at,
            "team": { "id": team_id_of(&issue.team_key), "key": issue.team_key },
            "project": issue.project.as_ref().map(|name| json!({ "name": name })),
            "state": {
                "id": demo::state_id(&issue.team_key, &issue.state_slug),
                "name": issue.state_name,
                "type": issue.state_type,
            },
            "labels": {
                "nodes": issue
                    .labels
                    .iter()
                    .map(|name| json!({ "name": name }))
                    .collect::<Vec<_>>(),
            },
            "parent": issue.parent_id.as_ref().map(|id| json!({ "id": id })),
            "creator": issue.creator_id.as_ref().map(|id| json!({ "id": id })),
            "assignee": issue.assignee_id.as_ref().map(|id| json!({ "id": id })),
            "children": self
                .children(issue, None, limit)
                .expect("an unambiguous inner page"),
            "relations": self
                .relations(issue, None, limit)
                .expect("an unambiguous inner page"),
            "inverseRelations": self
                .inverse_relations(issue, None, limit)
                .expect("an unambiguous inner page"),
        })
    }

    fn children(
        &self,
        issue: &Issue,
        after: Option<&str>,
        limit: usize,
    ) -> std::result::Result<Value, String> {
        let page = self.page(&issue.children, after, limit)?;
        Ok(json!({
            "pageInfo": { "hasNextPage": page.has_next, "endCursor": page.end_cursor },
            "nodes": page
                .nodes
                .iter()
                .map(|id| json!({ "id": id }))
                .collect::<Vec<_>>(),
        }))
    }

    fn relations(
        &self,
        issue: &Issue,
        after: Option<&str>,
        limit: usize,
    ) -> std::result::Result<Value, String> {
        let page = self.page(&issue.relations, after, limit)?;
        Ok(json!({
            "pageInfo": { "hasNextPage": page.has_next, "endCursor": page.end_cursor },
            "nodes": page
                .nodes
                .iter()
                .map(|(id, related)| json!({
                    "id": id,
                    "type": BLOCKS,
                    "relatedIssue": { "id": related },
                }))
                .collect::<Vec<_>>(),
        }))
    }

    fn inverse_relations(
        &self,
        issue: &Issue,
        after: Option<&str>,
        limit: usize,
    ) -> std::result::Result<Value, String> {
        let page = self.page(&issue.inverse_relations, after, limit)?;
        Ok(json!({
            "pageInfo": { "hasNextPage": page.has_next, "endCursor": page.end_cursor },
            "nodes": page
                .nodes
                .iter()
                .map(|(id, source)| json!({
                    "id": id,
                    "type": BLOCKS,
                    "issue": { "id": source },
                }))
                .collect::<Vec<_>>(),
        }))
    }

    /// One page of `items`, starting after the cursor Linear handed out.
    fn page<'a, T>(
        &self,
        items: &'a [T],
        after: Option<&str>,
        limit: usize,
    ) -> std::result::Result<Page<'a, T>, String> {
        let start = match after {
            None => 0,
            Some(cursor) => cursor
                .strip_prefix(CURSOR_PREFIX)
                .and_then(|index| index.parse::<usize>().ok())
                .filter(|start| *start <= items.len())
                .ok_or_else(|| {
                    format!("unknown cursor {cursor:?}: this fake pages by {CURSOR_PREFIX}<index>")
                })?,
        };
        let end = (start + limit).min(items.len());
        Ok(Page {
            nodes: &items[start..end],
            has_next: end < items.len(),
            end_cursor: (end < items.len()).then(|| format!("{CURSOR_PREFIX}{end}")),
        })
    }
}

/// One page of a connection.
struct Page<'a, T> {
    nodes: &'a [T],
    has_next: bool,
    end_cursor: Option<String>,
}

/// The `mine` filter of `docs/spec/02-linear-sync.md`.
struct MineFilter {
    /// The user fields whose `{ isMe: { eq: true } }` counts as mine.
    fields: Vec<Field>,
    /// The `updatedAt >` cursor of an incremental sync.
    updated_after: Option<DateTime<Utc>>,
}

/// One user field of the filter.
#[derive(Clone, Copy)]
enum Field {
    Assignee,
    Creator,
}

impl MineFilter {
    /// Read the filter the client sends, failing loudly on anything this fake
    /// does not implement.
    fn parse(filter: &Value) -> std::result::Result<Self, String> {
        let object = filter
            .as_object()
            .ok_or_else(|| format!("the issue filter is not an object: {filter}"))?;
        let mut parsed = Self {
            fields: Vec::new(),
            updated_after: None,
        };
        for (key, value) in object {
            match key.as_str() {
                "or" => {
                    let alternatives = value
                        .as_array()
                        .ok_or_else(|| format!("`or` is not an array: {value}"))?;
                    for alternative in alternatives {
                        let entry = alternative.as_object().ok_or_else(|| {
                            format!("an `or` entry is not an object: {alternative}")
                        })?;
                        for (user_key, user_value) in entry {
                            let field = match user_key.as_str() {
                                "assignee" => Field::Assignee,
                                "creator" => Field::Creator,
                                other => return Err(format!("unsupported `or` key {other}")),
                            };
                            if !is_me(user_value) {
                                return Err(format!(
                                    "unsupported `or` condition on {user_key}: {user_value}"
                                ));
                            }
                            parsed.fields.push(field);
                        }
                    }
                }
                "updatedAt" => {
                    let after = value
                        .get("gt")
                        .and_then(Value::as_str)
                        .ok_or_else(|| format!("unsupported updatedAt filter {value}"))?;
                    parsed.updated_after = Some(
                        DateTime::parse_from_rfc3339(after)
                            .map_err(|error| {
                                format!("updatedAt {after:?} is not a timestamp ({error})")
                            })?
                            .with_timezone(&Utc),
                    );
                }
                other => return Err(format!("unsupported issue filter key {other}")),
            }
        }
        if parsed.fields.is_empty() {
            return Err("the mine filter names no user field".to_owned());
        }
        Ok(parsed)
    }

    /// Whether `issue` passes the filter for the viewer `me`.
    fn accepts(&self, issue: &Issue, me: &str) -> bool {
        let mine = self.fields.iter().any(|field| match field {
            Field::Assignee => issue.assignee_id.as_deref() == Some(me),
            Field::Creator => issue.creator_id.as_deref() == Some(me),
        });
        if !mine {
            return false;
        }
        match self.updated_after {
            None => true,
            Some(after) => issue.updated_at > after,
        }
    }
}

/// The smallest `first:` a GraphQL document asks for, when it names one.
///
/// The client hard-codes its page sizes in the documents (`first: 25` for the
/// issues connection, `50` per nested connection and the labels of a fragment,
/// spec 02) rather than passing them as variables, and Linear answers a
/// connection with at most that many nodes: a fixture that served more would
/// let a client bug through.
fn requested_first(document: &str) -> Option<usize> {
    let mut smallest: Option<usize> = None;
    let mut rest = document;
    while let Some(at) = rest.find("first: ") {
        let after = &rest[at + "first: ".len()..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(value) = digits.parse::<usize>() {
            smallest = Some(smallest.map_or(value, |current| current.min(value)));
        }
        rest = after;
    }
    smallest
}

/// `i3: issue(id: $i3) { … }` of a batch document → `("i3", "i3")`.
fn aliases_of(document: &str) -> Vec<(String, String)> {
    const PATTERN: &str = ": issue(id: $";
    let mut aliases = Vec::new();
    let mut rest = document;
    while let Some(at) = rest.find(PATTERN) {
        let alias = rest[..at]
            .rsplit(|c: char| c.is_whitespace() || c == '{' || c == ',')
            .next()
            .unwrap_or("")
            .to_owned();
        let after = &rest[at + PATTERN.len()..];
        let variable: String = after
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !alias.is_empty() && !variable.is_empty() {
            aliases.push((alias, variable));
        }
        rest = &rest[at + PATTERN.len()..];
    }
    aliases
}

/// The value of `{ isMe: { eq: true } }`.
fn is_me(value: &Value) -> bool {
    value
        .get("isMe")
        .and_then(|is_me| is_me.get("eq"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// `KFF-129` → `("KFF", 129.0)`, the team key and the sort order.
fn split_identifier(identifier: &str) -> Result<(String, f64)> {
    let (team, number) = identifier
        .split_once('-')
        .with_context(|| format!("{identifier} is not <TEAM>-<number>"))?;
    let number: f64 = number
        .parse()
        .with_context(|| format!("{identifier} is not <TEAM>-<number>"))?;
    Ok((team.to_owned(), number))
}

impl Issue {
    fn from_row(
        row: &IssueRow,
        children: Vec<String>,
        relations: Vec<(String, String)>,
        inverse_relations: Vec<(String, String)>,
    ) -> Result<Self> {
        let labels: Vec<String> = serde_json::from_str(&row.labels_json)
            .with_context(|| format!("the labels of {}", row.identifier))?;
        Ok(Self {
            id: row.id.clone(),
            identifier: row.identifier.clone(),
            title: row.title.clone(),
            description: row.description.clone(),
            url: row.url.clone(),
            team_key: row.team_key.clone(),
            project: row.project_name.clone().filter(|name| !name.is_empty()),
            state_name: row.state_name.clone(),
            state_slug: state_slug_of(&row.state_name)?,
            state_type: row.state_type.clone(),
            priority: row.priority,
            estimate: row.linear_estimate,
            due_date: row.due_date.map(|date| date.to_string()),
            sort_order: row.sort_order,
            sub_issue_sort_order: row.sub_issue_sort_order,
            created_at: row.created_at,
            updated_at: row.updated_at,
            started_at: row.started_at,
            completed_at: row.completed_at,
            canceled_at: row.canceled_at,
            archived_at: row.archived_at,
            labels,
            parent_id: row.parent_id.clone(),
            creator_id: row.creator_id.clone(),
            assignee_id: row.assignee_id.clone(),
            children,
            relations,
            inverse_relations,
        })
    }
}

/// A scenario prints a fixture in its failure messages; the endpoint is the
/// only part of it that is not derived from the workspace.
impl std::fmt::Debug for FakeLinear {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FakeLinear")
            .field("endpoint", &self.base_url())
            .finish_non_exhaustive()
    }
}
