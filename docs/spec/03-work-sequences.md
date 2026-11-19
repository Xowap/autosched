# Work sequences, heads, triage (`autosched-core::sequence`)

All functions here are **pure** and take an `IssueGraph` built from cached
issues + relations (`autosched-db` provides `load_issue_graph(conn)`).

## Definitions

```rust
pub struct IssueNode {
    pub id: String, pub identifier: String, pub title: String,
    pub state_type: StateType,   // Triage, Backlog, Unstarted, Started, Completed, Canceled
    pub state_name: String,
    pub priority: u8,            // 0..=4, Linear semantics
    pub due_date: Option<NaiveDate>,
    pub labels: Vec<String>,
    pub parent_id: Option<String>,
    pub sub_issue_sort_order: Option<f64>, pub sort_order: f64,
    pub assignee_id: Option<String>, pub creator_id: Option<String>,
    pub is_mine: bool,
    pub archived: bool,
    pub closed_at: Option<DateTime<Utc>>, // completed_at, else canceled_at
    pub created_at: DateTime<Utc>,
}
pub struct IssueGraph { /* nodes by id, children (sorted), blockers by blocked id */ }
pub struct GraphConfig { pub me: String, pub review_state_names: Vec<String>, pub hard_deadline_label: String }
```

- **Closed**: `state_type ∈ {Completed, Canceled}` or archived.
- **Hidden from the buckets tree**: a ticket whose `state_type` is
  `Completed`/`Canceled`/`Duplicate` and whose `closed_at` is **more than
  7 days** before the page's `now` (`IssueNode::hidden_from_buckets`). Fixed by
  the spec, not a setting. A closed row without a `closed_at` — cached before
  the column existed — stays visible until the next sync fills it.
- **In review**: not closed and `state_name` matches one of
  `review_state_names` case-insensitively.
- **Done-ish** = closed or in review.
- **Children** of a node are sorted by `(sub_issue_sort_order ?? sort_order, created_at, id)`.
  Canceled children are ignored entirely.

## Root of an issue

`root(i)` = walk up `parent_id` while the parent exists in the graph **and is
mine**; return the highest mine ancestor (or `i` itself). Each mine issue
belongs to exactly one work sequence: `sequence_of(i) = root(i)`.

## Work sequence

`WorkSequence { root_id, members: Vec<id> (pre-order DFS from root, only
non-canceled), leaves: Vec<id> }`. A member is a **leaf** if it has no
non-canceled children. A sequence whose root has no children is a
single-ticket sequence (root is its own leaf).

## Head

Iterate `leaves` in DFS order and return the first leaf `l` such that:
1. `l` is not done-ish;
2. `l.assignee_id == me`, or (`l.assignee_id` is None and `l.creator_id == me`);
3. neither `l` nor any of its ancestors (up to and including the root) has an
   **active blocker** (a `blocks` relation from an issue that is not closed;
   unknown blockers — not in graph — count as active).

`head(seq) -> Option<id>`. A sequence with no head is **idle** (shown greyed
in buckets, excluded from scheduling). Also expose
`heads_in_order(seq, simulated_done: &HashSet<id>)` used by the scheduler to
advance a sequence after it simulates finishing its head.

## Snoozed tickets

A **snooze** is a ticket the user deferred with the **Snooze** quick action
(08 §Quick actions): a row in `snooze` (01) whose `until` is the next working
morning — the next local `start` of the configured `WorkSchedule` strictly
after the click (04 §Work hours, `workhours::next_workday_start`). While
`until > now` the ticket is **snoozed** and:

- it is not a head: `head` / `heads_in_order` skip a leaf whose issue **or any
  ancestor** is snoozed, so a snoozed parent defers its whole subtree and a
  snoozed leaf lets the sequence advance to the next one;
- it is not remaining work (`remaining_hours`, and both the `run` and `p90`
  figures);
- it is not part of a hard-deadline promise: a snoozed carrier has no promise,
  a snoozed promise leaf is not served nor counted, and a snoozed blocker
  leaves what it gates unservable (it is deferred, not done — 04 §Hard
  deadlines are guarantees).

A snooze is **not** a close and not a review state: it does not move the ticket
in Linear, it stays in Triage, it still blocks what it blocks, and nothing else
about its sequence changes. When the end passes, the next load (any
`DataChanged`) sees it as work again; the scheduler itself filters with its own
`now`, so a stale page cannot schedule past a snooze. The app shows the label
`Snoozed until <Day HH:MM>` on the ticket's rows and details (08), and the same
control offers **Unsnooze**, which deletes the row.

## Triage set

`triage(graph, placements, discards)` returns sequences whose root is:
mine, **not closed**, not placed, not discarded. Sorted by
`(priority rank, due date asc nulls last, created_at desc)` where priority
rank maps Urgent=0, High=1, Medium=2, Low=3, None=4.

If a placed root gets a new mine ancestor later (re-parenting in Linear), the
placement of the old root is kept but the sequence is rendered under the new
root's placement if any, else the new root appears in triage carrying a
"contains placed sub-sequence" hint. (Edge case, keep simple: log it.)

## Remaining work of a sequence (used by urgency)

`remaining_hours(seq, estimates, worked)` = Σ over leaves that are mine, not
done-ish and not snoozed of
`max(estimate_hours − worked_hours, 0.25 × estimate_hours, 0.25)`;
leaves without an estimate use `default_estimate_hours = 2.0`.

The same sum with the estimate's `p90` instead of its mean gives
`remaining_hours_p90`: the scheduler weighs a hard deadline with it
(04 §Hard deadlines are guarantees).

## Deadlines of a sequence (rows)

`sequence_deadlines(graph, seq)` is the *row* view: the earliest `due_date`
among the sequence's non-done-ish members (root included), plus, separately, a
possibly later earliest date a member carries the hard-deadline label on.
`is_hard` marks a date some member with that date carries the label on. It is
what the triage and bucket rows badge (`Hard`, 08). The *scheduler* does not
use it for promises: a hard deadline has its own scope below
(04 §Hard deadlines are guarantees).

## Hard deadlines: scope and blockers

A **hard deadline** is a promise. It is carried by a member with the
hard-deadline label *and* a due date, and its scope is that carrier's
**subtree only** — the carrier plus its non-canceled descendants. The members
before it in sequence order, and its siblings, are **not** part of the promise
and get no hard urgency, no `p90` weighting, no calendar floor and no promotion
from it. The hard ticket jumps ahead on its own when its promise is at risk
(04); its siblings keep their normal place in the round robin.

`hard_deadline_sets(graph, placed_roots, estimates, estimates_p90, worked)`
returns one [`HardSet`] per `(sequence root, hard date)`, for the carriers
that live in a placed sequence (a promise is only scheduled when its carrier is
placed — like any sequence, it is not in the round-robin's plan otherwise):

- `carriers`: the label-carrying members sharing that date.
- `heads`: the promise's servable leaves, in service order. A `HardSetHead`
  is either a leaf of a carrier's subtree, or an inherited blocker
  (`blocks = Some(carrier identifier)`). **Blockers first**: to start a leaf
  its blockers (and the blockers of its ancestors, §Head step 3) must be done,
  so an inherited blocker's own subtree is served before what it blocks. A
  `blocks` cycle is broken deterministically (a back-edge is skipped) instead
  of looping.
- `hours` / `hours_p90`: the remaining work of the promise's leaves
  ([`remaining_hours`] terms) at the mean and at the `p90`. Blocker work counts
  in both. A leaf that is not actionable by me (§Head step 2), or whose active
  blockers are not all in the promise, stays in `hours` but is not a head: it
  cannot be started.
- `members`: how many leaves that work covers.
- `foreign_blockers`: active blockers that are not actionable by me (not
  assigned to me and not unassigned-and-created-by-me, §Head step 2). They are
  not work and are not served; the explanation names them.

**Blockers inherit.** Any issue that *blocks* a promise member — directly or
transitively (a blocker of a blocker), including a blocker of an ancestor of
the carrier (it blocks the whole subtree, §Head step 3) — is itself hard with
the **same date**, and its own non-canceled subtree joins the promise's work. A
blocker that blocks promises on several dates inherits the earliest one. A
blocker that is closed is not active and is ignored. A blocker keeps its own
place in its own sequence otherwise.

A promise claims every issue id in it (`HardSet::claims`): the carrier and
blocker subtrees. Promises never overlap: when an issue is already claimed by
an earlier promise (the earliest date wins — a nested hard carrier, or a
blocker shared by two promises), a later promise leaves it and its subtree to
that one. The app removes those from their regular sequences and serves
the promise as its own virtual sequence (04 §Hard deadlines are guarantees).

## Unit tests (required)

Build graphs with a small `GraphBuilder` test helper. Cover: single ticket;
nested tree flattening order; head skips in-review and done; head skips leaf
assigned to someone else; blocker on leaf; blocker on ancestor; blocker that is
completed (not active); unknown blocker; root stops at non-mine parent;
canceled children ignored; triage excludes placed/discarded/closed; triage
ordering. For hard deadlines (table-driven): a carrier leaf after unfinished
siblings requires only the carrier; a carrier parent requires its subtree; a
sibling never inherits the hard date; a direct blocker, a transitive blocker, a
blocker of an ancestor and a blocker in Triage are inherited (served before
what they block); a blocker that is not mine is foreign (named, not served); a
`blocks` cycle terminates. For snoozed tickets: a snoozed leaf is skipped while
its sibling stays the head and its hours do not count; a snoozed parent defers
its subtree; a snoozed carrier has no promise, and a snoozed blocker leaves what
it gates unservable.
