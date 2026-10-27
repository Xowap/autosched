# Scheduling (`autosched-core::schedule`, `autosched-core::workhours`)

Pure and deterministic: same inputs ⇒ same output. No IO, no global clock
(`now` is a parameter).

## Inputs

```rust
pub enum SchedNode {
    Bucket { id: i64, name: String, weight: u32, children: Vec<SchedNode> },
    Sequence(SeqInfo),
}
pub struct SeqInfo {
    pub root_id: String,
    pub heads: Vec<HeadInfo>,      // heads_in_order: the head first, then the following
                                   // actionable leaves the sequence would move to
    pub priority: u8,              // max urgency among members: min non-zero Linear priority (1 = urgent)
    pub deadlines: Vec<Deadline>,  // { date: NaiveDate, hard: bool }
    pub remaining_hours: f64,      // see 03
    pub served_hours_decayed: f64, // from work intervals, see "History"
}
pub struct HeadInfo { pub issue_id: String, pub identifier: String, pub title: String, pub remaining_hours: f64 }
pub struct WorkSchedule { pub tz: chrono_tz::Tz, pub days: Vec<Weekday>, pub start: NaiveTime, pub end: NaiveTime, pub meeting_fraction: f64 }
```

The root of the tree is an implicit `Bucket { weight: 1 }` containing
top-level buckets and root-level sequences, ordered by `position`.

**`position` is the user's queue order.** The children of a bucket (child
buckets and placed sequences together, one shared position space) are kept in
the order the user wants to do them, set by dragging in the Work buckets tab
(08). It is independent of Linear priority: priority only decides where a
newly placed sequence is inserted (see §Placement order).

## Work hours

`available_focus_hours(now, deadline_date, &WorkSchedule) -> f64`
= working hours (in `tz`) between `now` and `deadline_date` at `end`, counting
only `days` and the `[start, end]` window, multiplied by
`1 − meeting_fraction`. Returns `0.0` if the deadline is past. Unit-test with
weekends, DST change (Europe/Madrid, last Sunday of October), now inside and
outside work hours, same-day deadline.

## Node weights

Priority factor `P(priority)`: urgent(1)=4.0, high(2)=2.0, medium(3)=1.0,
low(4)=0.6, none(0)=0.8.

Urgency `U` of a deadline with `A = available_focus_hours`, `R = remaining_hours`, `r = R / max(A, 0.1)`:

| case | U |
| --- | --- |
| no deadline | 1 |
| soft, not past | `min(1 + k_soft · r², 10)` |
| soft, past | 10 |
| hard, `r < 0.95` | `min(1 + k_hard · r / (1 − r), 100)` |
| hard, `r ≥ 0.95` or past | 100 |

Sequence urgency = max over its deadlines. Defaults `k_soft = 2`, `k_hard = 3`.

Size factor (quick wins only): `S = (1 / (1 + head.remaining_hours))^δ`, else 1.

**Sequence weight** `w = 10 · P^α · U^β · S` (10 makes a medium,
deadline-free sequence equal to a default bucket — "equal footing").

**Bucket weight** `w = bucket.weight · max(1, max_descendant_U)^(β · ρ)` where
`ρ ∈ [0,1]` is the urgency propagation. Buckets with weight 0 are removed
with their whole subtree. Buckets with no schedulable descendant are inactive.

## History (“overlooked” signal)

`served_hours_decayed` of a sequence = Σ over its work intervals of
`duration_hours · 0.5^(age_days / half_life_days)` (age from interval end;
intervals older than `lookback_days` ignored). A bucket's served value is the
sum of its descendants'.

## Hierarchical surplus round robin

Classic SRR per level (Adiseshu, Parulkar & Varghese 1996), nested:

- Every active child `c` of a bucket keeps a surplus counter `SC_c`.
- Quantum `Q_c = quantum_hours · w_c / Σ w_active_siblings` (default
  `quantum_hours = 2.0`).
- **Initial surplus from history**: let `T` = served of the parent, `fair_c =
  T · w_c / Σw`. `SC_c = clamp(γ · (served_c − fair_c), −3·quantum_hours, +3·quantum_hours)`.
  Positive = over-served (it will wait), negative = overlooked (it will go first).
- A round visits active children in order. On visiting `c`:
  `SC_c −= Q_c`; then **while `SC_c < 0` and `c` active**: emit one packet from
  `c` (recursively: a bucket runs one visit-step of its own SRR to emit one
  packet; a sequence emits its current head) and `SC_c += packet_hours`.
  If `c` becomes inactive, `SC_c = 0` and it leaves the rotation.
- Packet size: `packet_hours = min(head.remaining_hours, max_slice_hours)`
  (default 3.0). Emitting reduces the head's simulated remaining; when it
  reaches 0 the sequence advances to its next head (`heads[1]`…); a sequence
  with no heads left becomes inactive. Weights are **recomputed** after each
  packet (remaining hours and so urgency change).
- Every ancestor's counters are charged with the packet size by the normal
  recursion (the parent loop adds `packet_hours` to the child it visited).
- Stop when `max_suggestions` packets were emitted (default 25) or simulated
  hours ≥ `horizon_hours` (default 40) or nothing is active.
- Visit order: every round visits a bucket's active children **in queue
  order (`position`)**, each once. Weights do not reorder the visit; they set
  how much each child gets per round (its quantum) and, through the initial
  surplus, whether an over-served child is skipped this round. Done sequences
  (no heads left) leave the rotation, so the queue simply moves up.

## Placement order

When a sequence is placed into a bucket — assigned from triage, or dropped on
a bucket row (not between rows) — it is inserted **by priority** among that
bucket's sequences: just before the first sibling sequence whose priority
(`SchedSequence::priority`, Urgent > High > Medium > Low > None) is strictly
lower than its own; after all of them if there is none. Child buckets are
ignored for the comparison. So an Urgent ticket lands near the top of the
queue, a no-priority ticket at the bottom, and equal priorities keep arrival
order. Pure function in core:
`insertion_position(siblings: &[(position, Option<priority>)], priority) -> f64`
(sequences only, `None` for buckets), using the db crate's `position::between`
convention. Dropping between two rows uses that exact spot instead.

## Output

```rust
pub struct Suggestion {
    pub rank: usize,
    pub issue_id: String, pub identifier: String, pub title: String,
    pub sequence_root_id: String,
    pub bucket_path: Vec<String>,   // names from top-level bucket down
    pub bucket_weights: Vec<BucketWeight>,  // same order as bucket_path: { user_weight: u32, weight: f64 }
    pub slice_hours: f64,
    pub cumulative_hours: f64,      // simulated start offset of this slice
    pub weight: f64, pub priority_factor: f64, pub urgency: f64,
    pub size_factor: f64,           // S of this packet (1.0 while δ = 0)
    pub deadline_math: Vec<DeadlineMath>,   // {} per sequence deadline, emitted with the packet:
                                            // { date: NaiveDate, hard: bool,
                                            //   available_focus_hours: f64, remaining_hours: f64 }
    pub initial_surplus: f64,
    pub reasons: Vec<String>,       // human readable, e.g. "Hard deadline in 6.5 focus hours (needs 5h)",
                                    // "Overlooked: 0.4h in 14d vs 3.1h fair share", "Priority: Urgent"
}
```

`size_factor`, `bucket_weights` and `deadline_math` exist for the explanation
panel of 08 ("weight breakdown (P^α, U^β, S, bucket weights along the path,
initial surplus), deadline math (available focus hours vs remaining)"):
`weight` is `10 · P^α · U^β · S` of that packet — `size_factor` is the `S` it
was built with, so the panel shows the multiplicands rather than inverting the
weight formula — and the bucket weights and remaining hours are the values *at
the moment the packet was emitted*, which the simulation has already changed by
the time the list is on screen.

`schedule(root: &SchedNode, params: &StrategyParams, now, &WorkSchedule) -> Vec<Suggestion>`.

## Strategies (presets of `StrategyParams`)

| Preset | α (priority) | β (urgency) | γ (history) | ρ (propagation) | δ (size) | max slice | half-life / lookback |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Balanced (default) | 1.0 | 1.0 | 1.0 | 0.5 | 0 | 3h | 7d / 28d |
| Deadline first | 0.5 | 2.0 | 0.3 | 1.0 | 0 | 3h | 7d / 28d |
| Overlooked first | 0.7 | 0.7 | 3.0 | 0.3 | 0 | 2h | 14d / 60d |
| Priority first | 2.0 | 0.7 | 0.5 | 0.5 | 0 | 3h | 7d / 28d |
| Quick wins | 0.8 | 1.0 | 0.5 | 0.5 | 1.0 | 1.5h | 7d / 28d |
| Custom | user-edited copy of any preset | | | | | | |

`StrategyParams` also holds `k_soft`, `k_hard`, `quantum_hours`,
`max_suggestions`, `horizon_hours`, `default_estimate_hours`.

## Required tests

- Two equal sequences at root ⇒ alternate.
- Bucket weight 30 vs sibling bucket weight 10 ⇒ ≈3:1 hours over a long horizon (±10%).
- Weight 0 bucket never appears.
- Queue order: two equal sequences in a bucket, the one at the lower
  `position` is suggested first; swapping their positions swaps the order;
  Linear priority alone does not change the visit order.
- A nearly infeasible hard deadline gets the largest share of the first
  rounds' hours under all presets (but killed buckets stay excluded).
- `insertion_position`: Urgent into [High, Medium] → first; Medium into
  [Urgent, Medium, Low] → after the existing Medium; None → last; empty → append.
- Overlooked sequence (served 0) goes before an over-served equal sibling.
- Sequence advances to its next head after its head's remaining is consumed.
- Determinism: same input twice ⇒ identical output.
- Property test (`proptest`): for random trees, every suggestion's issue is a
  head of an active sequence at its emission time, and no killed bucket's
  descendants appear.
