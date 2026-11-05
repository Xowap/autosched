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

`remaining_hours(seq, estimates, worked)` = Σ over leaves that are mine and not
done-ish of `max(estimate_hours − worked_hours, 0.25 × estimate_hours, 0.25)`;
leaves without an estimate use `default_estimate_hours = 2.0`.

The same sum with the estimate's `p90` instead of its mean gives
`remaining_hours_p90`: the scheduler weighs a hard deadline with it
(04 §Hard deadlines are guarantees).

## Work required by a hard deadline

`hard_deadline_work(seq, estimates, estimates_p90, worked)` = for every hard
deadline of the sequence (see §Deadline of a sequence) the sum, over the
unfinished members that must be done for it, of their remaining work — all the
sub-issues of a member that has members below it, the members before it in
sequence order plus itself for anything else — at the mean estimates and at the
`p90`, with the number of members the work covers. Several members sharing a
hard date require the union of their work. The scheduler decides from the
`p90` and serves the mean (04 §Hard deadlines are guarantees).

## Deadline of a sequence

Earliest `due_date` among the sequence's non-done-ish members (root
included). `is_hard` = that member (or any member sharing the same earliest
date) has the hard-deadline label. If both a hard and a soft deadline exist on
different dates, the scheduler evaluates both and keeps the larger urgency.

## Unit tests (required)

Build graphs with a small `GraphBuilder` test helper. Cover: single ticket;
(table-driven) who carries a hard deadline: a parent requires its whole
subtree, a leaf the members before it plus itself; done and non-mine leaves
never count; soft deadlines require nothing;
nested tree flattening order; head skips in-review and done; head skips leaf
assigned to someone else; blocker on leaf; blocker on ancestor; blocker that is
completed (not active); unknown blocker; root stops at non-mine parent;
canceled children ignored; triage excludes placed/discarded/closed; triage
ordering.
