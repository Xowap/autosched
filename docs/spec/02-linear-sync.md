# Linear sync (`autosched-linear`)

Runs **per Linear account** (spec 13): each account has its own client,
API key (keyring), viewer, cursor and unknown-identifier list.

Read-only, except the quick-action writes of §Mutations. GraphQL endpoint `https://api.linear.app/graphql`, header
`Authorization: <LINEAR_API_KEY>` (personal API keys are sent without
`Bearer`). HTTP via `reqwest` (rustls). Pagination with `first: N` (25 issues per page, 50 per nested connection, so a query stays under Linear's complexity limit of 10 000) +
`pageInfo { hasNextPage endCursor }`. Respect rate limits: on HTTP 429 or a
`RATELIMITED` GraphQL error, back off exponentially (1s, 2s, 4s … max 60s).

## What to sync

1. `viewer { id name }` → store `setting["linear.<account id>.viewer"]`
   (spec 13: every account has its own viewer).
2. **Mine**: `issues(filter: { or: [ {assignee: {isMe: {eq: true}}}, {creator: {isMe: {eq: true}}} ], updatedAt: {gt: $since} }, includeArchived: true)`.
3. **Structure closure**: for every mine issue, fetch missing **ancestors**
   (walk `parent` until null or already cached) and **descendants**
   (`children`) recursively, plus every issue referenced by a `blocks`
   relation pointing at a cached issue (to know if the blocker is done).
   These are cached with `is_mine` computed normally.
4. Relations: `relations { nodes { id type relatedIssue { id } } }` and
   `inverseRelations { … issue { id } }`, upserted into `issue_relation`.

Issue fields fragment: `id identifier title description url priority estimate
dueDate sortOrder subIssueSortOrder createdAt updatedAt startedAt completedAt
canceledAt archivedAt team { id key } project { name } state { id name type }
labels { nodes { name } } parent { id } creator { id } assignee { id }
children { nodes { id } }`.

5. `fetch_by_identifiers(&[String])`: `issue(id: "KFF-129")` accepts
   identifiers; batch with GraphQL aliases (≤ 20 per request, same complexity budget). Used by the
   historical backfill (06 §7) for tickets that are not mine. Unknown
   identifiers (deleted / no access) are recorded in
   `setting["linear.<account id>.unknown_identifiers"]` and not retried for
   7 days.

## Incremental sync

- `setting["linear.<account id>.last_sync"]` = max `updatedAt` seen, per
  account (spec 13: two workspaces have independent histories). Incremental
  runs query `updatedAt > last_sync - 5 minutes` (overlap for clock skew).
- A full resync (Settings › Linear › account › **Full resync**) ignores the cursor.
- Upsert by `id` in a single transaction per page.
- After sync, publish `DataChanged::Issues`.

## Mutations

The writes to Linear are the ones the pages' quick actions send (spec 08
§Quick actions): **Mark done** / **Mark canceled**, and the **Hard deadline**
toggle.

- `issueUpdate(id: $id, input: { stateId: $stateId }) { success issue { … } }`
  — the payload carries the whole issue (the same fragment as the sync), so the
  cache is updated from Linear's own answer instead of a guess, and the ticket's
  sequence head (03) advances as soon as the row lands. `success: false` is an
  error, never a silent no-op; a failed write says so and offers the previous
  state back (undo).
- The target state is a state of the issue's **team** with type `completed` or
  `canceled`. The team's states are fetched with the sync —
  `team(id:) { id key name states { nodes { id name type position } } }`, one
  request per team the sync saw, cached in
  `setting["linear.<account id>.workflow_states"]`; a full resync re-reads them,
  an incremental run only asks for teams it has never seen. A team with several
  states of a type (Done, In Production, Merged…) makes the action a **menu** of
  them, in Linear's own `position` order; with a single one it is a plain
  command. No cached states for the team ⇒ no action is offered (nothing fake).
- **Hard deadline** (spec 08 §Quick actions) adds or removes the label the
  Settings name (`config.scheduling.hard_deadline_label`, spec 00 §Glossary) and
  sets the ticket's due date with it:
  `issueUpdate(id:, input: { addedLabelIds | removedLabelIds, dueDate? })`,
  which names the one label to change without the caller having to know the
  issue's others. The label id is looked up **by name** for the issue's own
  team: the workspace's labels are read from `issueLabels(first: 100, after:)`
  (id, name, owning team) and cached in
  `setting["linear.<account id>.labels"]`; the team's own label wins over a
  workspace one of the same name, and a name the workspace does not have is an
  error the page reports — **nothing is ever created in Linear**. Removing the
  label leaves the due date alone. Undoable, like the state change.
  A ticket that has no due date is asked for one (a date picker) before the
  label is set: Linear makes `dueDate` a strict constraint of a hard deadline
  (spec 00 §Glossary), and a hard deadline nothing can be measured against is
  not one.
- Linear is never asked to write anything else, and never from a background job:
  the mutation runs when the user asks for it, on the same view task as the
  other commands.

## Testability

- `LinearClient` is a trait-free struct wrapping a `base_url`, so tests point
  it at a local mock server (`wiremock` crate) serving recorded fixtures from
  `crates/linear/tests/fixtures/*.json`.
- Sync runs as a background job (spec 12 §5) per account; its summary
  (`synced N issues, M relations`) is recorded in Activity.
