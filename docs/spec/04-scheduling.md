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
    pub deadline_work: Vec<DeadlineWork>, // per hard deadline: what it requires, see
                                   // §Hard deadlines are guarantees
    pub remaining_hours: f64,      // see 03
    pub remaining_hours_p90: f64,  // the same at the estimate's p90, see 03 and §Hard
                                   // deadlines are guarantees
    pub served_hours_decayed: f64, // from work intervals, see "History"
    pub hard_set: Option<HardSeq>, // set on the virtual sequence of a hard-deadline
                                   // promise, see §Hard deadlines are guarantees
}
pub struct HeadInfo { pub issue_id: String, pub identifier: String, pub title: String, pub remaining_hours: f64 }
pub struct DeadlineWork {
    pub date: NaiveDate,     // one of the sequence's hard deadlines
    pub hours: f64,          // work it requires at the mean estimates
    pub hours_p90: f64,      // the same at the p90 estimates
    pub members: usize,      // how many unfinished members that work covers
}
pub struct HardSeq {         // the tag of a promise's virtual sequence
    pub carrier: String,     // identifier of the carrier, for the explanation
    pub date: NaiveDate,
    pub inherited: Vec<(String, String)>, // (issue id, carrier identifier) of the
                                          // heads that only block the carrier
    pub foreign_blockers: Vec<String>,    // identifiers not served ("not mine")
}
pub struct WorkSchedule { pub tz: chrono_tz::Tz, pub days: Vec<Weekday>, pub start: NaiveTime, pub end: NaiveTime, pub meeting_fraction: f64 }
```

`schedule::apply_hard_deadlines(graph, tree, estimates, estimates_p90, worked, served)`
is the input step of §Hard deadlines are guarantees: it rewrites the tree so
each promise is a virtual sequence (`HardSeq`) in the carrier's bucket.

The scheduler never reads the clock: the deadline clock (focus hours left and
working days) comes in behind the `FocusHours` trait, whose production
implementation `ScheduleFocusHours` adapts `now` + `WorkSchedule` to it, and
whose test double is `FixedFocusHours`.

A **snoozed** ticket is not an input: its leaves are not heads, its hours are
not remaining work and a hard promise leaves it out (03 §Snoozed tickets). A
sequence whose only work is snoozed does not appear in the tree, and the empty
state says so (08) instead of claiming it is idle.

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

`working_days_until(now, deadline_date, &WorkSchedule) -> u32` = the working
days `d` with `today < d ≤ deadline_date`, `today` being the local date of
`now` in `tz`: a deadline met later today is `0` working days away, one on the
next working day `1`. It is the calendar distance of the urgency floor below,
not an amount of focus time. Test it with weekends, with a past deadline (0)
and across the timezone boundary.

## Node weights

Priority factor `P(priority)`: urgent(1)=4.0, high(2)=2.0, medium(3)=1.0,
low(4)=0.6, none(0)=0.8.

Urgency `U` of a deadline with `A = available_focus_hours`,
`R = remaining_hours_p90` for a **hard** deadline and `remaining_hours` for a
soft one (a promise is measured against the worst case, spec 06),
`r = R / max(A, 0.1)`:

| case | U |
| --- | --- |
| no deadline | 1 |
| soft, not past | `min(1 + k_soft · r², 10)` |
| soft, past | 10 |
| hard, `r < 0.95` | `min(1 + k_hard · r / (1 − r), 100)` |
| hard, `r ≥ 0.95` or past | 100 |

Sequence urgency = max over its deadlines. Defaults `k_soft = 2`, `k_hard = 3`.

**Calendar floor.** A hard deadline within the last `hard_floor_days` working
days (`working_days_until ≤ hard_floor_days`, default 2) keeps at least
`hard_floor_urgency` (default 10), whatever the curve says: near the deadline
the remaining work is small, which is exactly when `r` alone would let the
urgency fade away. The deadline sentence of the explanation says so
(`…, in the last 2 working days`).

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

## Hard deadlines are guarantees

A hard deadline is a promise, not a weight: the round robin *weighs* deadlines,
and a ticket whose urgency is diluted by a large sibling tree still lands
wherever the queue puts it. Autosched therefore serves the hard deadlines its
own plan would miss from a virtual top-level **Hard deadlines super bucket**,
strictly before every normal bucket.

**What a hard deadline requires.** A hard deadline is carried by a member with
the label and a due date, and its promise covers only that carrier's subtree
(03 §Hard deadlines: scope and blockers), plus every issue blocking a promise
member directly or transitively — a blocker's own subtree included. The app
computes the promise once with `sequence::hard_deadline_sets`
(`SeqInfo::deadline_work`), twice: at the mean estimates (`DeadlineWork::hours`,
what the super bucket serves, because the plan's slices are the mean ones) and
at the `p90` (spec 06, `DeadlineWork::hours_p90`, what the promise is *measured*
against). `DeadlineWork::members` counts the leaves the work covers, for the
sentence of the explanation.

**The promise is its own sequence.** The work of a promise has a different
urgency and a different scope than the sequence that carries it, so the app
splits it out before scheduling: `schedule::apply_hard_deadlines` removes the
promise's claimed issues from their regular sequences and replaces each promise
with a virtual sequence — its heads in service order (blockers first), its
`deadlines` the one hard date and its `deadline_work` the promise's hours —
inserted in the carrier's bucket just before the carrier's regular sequence.
A sequence the split empties is dropped. So a carrier behind unfinished
siblings is served on its own, before them, and a sibling never inherits the
hard date, its p90 weighting or its calendar floor. A blocker whose own
sequence keeps other work stays there too; only the promise's issues move.

**Promotion.** Let `A = available_focus_hours(date)` and
`limit = safety · A` (`safety` defaults to `0.7`: the promise keeps a 30 %
margin). A promise is promoted into the super bucket when the work it requires

- does not fit the limit at all (`hours_p90 > limit`), or
- fits, but the *normal* plan — the round robin run on its own — completes that
  work after it (`completion > limit`). The completion is the simulated offset
  at the end of the plan packet during which the promise's emitted hours reach
  `hours_p90`; a plan that stopped on the horizon before the promise was done
  is extended by the missing hours. A promise the plan does not hold at all
  (the round robin never reached its virtual sequence) has no completion to
  compare: it is promoted on its work alone. A promise whose carrier sits in a
  killed bucket is not a candidate (its virtual sequence is dropped with the
  bucket like any other); its **blockers** in a killed bucket or in Triage are
  served all the same, because the promise wins — they are heads of the
  carrier's virtual sequence, which lives in the carrier's bucket.

**Serving.** The super bucket is served first: every promoted promise emits
packets, in head order — blockers before what they block — until the work its
deadline requires is served (`hours`, the mean), before any normal bucket runs.
Each packet of a promoted promise says why it is there —
`In Hard deadlines: needs 6.4h (3 sub-issues, p90) of 12.8 focus hours left —
the normal plan completes it at +14.9h` (or `— more than the 7.0h its deadline
may take` when the work does not fit). A packet of an *inherited* head adds the
reason `Hard deadline (blocks REMY-454, due Fri 30 Oct)` and is tagged
`Blocks hard` on its row: it is hard because of the promise, not because it
carries the label. A blocker that is not mine is not served: its identifier
goes into the explanation as `Blocked by KFF-12 (not mine)`. Inside the super
bucket the earliest deadline goes first, ties by least slack
(`limit − hours_p90`).

A promoted promise is *not* drained: it serves the deadline's work and the
rest of it stays in its own sequence's bucket, where the normal rounds
continue. Its packets are charged to the surplus counters of the bucket chain
of the bucket the virtual sequence was inserted in — the carrier's chain — as
if that bucket had emitted them. So the horizon stays fair: the bucket that
owns the promise has already spent its share and its siblings catch up, and a
reordered queue is still the schedule. The split keeps the history exact: the
promise carries the decayed served hours of the tickets it claims, and the
regular sequence keeps the rest (spec 04 §History).

The super bucket appears in Scheduling (the tickets it serves lead the list and
carry the `Hard deadlines` tag); the Work buckets tree is unchanged, and the
history is untouched — a promoted ticket's work intervals stay part of its
regular bucket's `served_hours_decayed`, and every ancestor's (see "History").

**Soft deadlines are not promises.** A sequence whose packets would finish
after a soft deadline is *not* moved: it carries
`Soft deadline at risk: would finish after it — needs 20.0h, 2.0 focus hours
left` and stays where the queue put it.

**On track.** A promise the normal plan meets inside the limit stays in its
bucket with its own weights — the super bucket only holds the promises at risk.
The promise is a virtual sequence inserted before the carrier's own sequence, so
when it is on track it is still visited before the carrier's siblings.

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
                                    // "Overlooked: 0.4h in 14d vs 3.1h fair share", "Priority: Urgent",
                                    // "In Hard deadlines: needs 6.4h (3 sub-issues, p90) of 12.8 focus
                                    //  hours left — the normal plan completes it at +14.9h",
                                    // "Soft deadline at risk: would finish after it — needs 20.0h,
                                    //  2.0 focus hours left"
}
```

`DeadlineMath::remaining_hours` is the number the deadline was weighed with:
the sequence's `p90` remaining for a hard deadline, the mean one for a soft
deadline. A packet served from the super bucket carries the super bucket's
sentence first in `reasons` and its own weight, urgency and bucket path like
any other packet — those say where the sequence lives, the sentence says why it
is first.

`size_factor`, `bucket_weights` and `deadline_math` exist for the explanation
panel of 08 ("weight breakdown (P^α, U^β, S, bucket weights along the path,
initial surplus), deadline math (available focus hours vs remaining)"):
`weight` is `10 · P^α · U^β · S` of that packet — `size_factor` is the `S` it
was built with, so the panel shows the multiplicands rather than inverting the
weight formula — and the bucket weights and remaining hours are the values *at
the moment the packet was emitted*, which the simulation has already changed by
the time the list is on screen.

`schedule(root: &SchedNode, params: &StrategyParams, focus: &dyn FocusHours) -> Vec<Suggestion>`
— `now` and the working week reach it through the `FocusHours` provider
(`types::FocusHours`, whose production implementation is
`ScheduleFocusHours`).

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
`max_suggestions`, `horizon_hours`, `default_estimate_hours`, and the guarantee
of §Hard deadlines are guarantees: `safety` (0.7), `hard_floor_days` (2) and
`hard_floor_urgency` (10). The three are the same under every preset — a
promise is not a matter of strategy — so tuning any of them makes the
parameters "Custom" like the exponents do.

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
- Hard deadlines (§Hard deadlines are guarantees), table-driven over
  (work required, focus hours left, completion in the normal plan) ⇒ promoted
  or not; the promotion order inside the super bucket (earliest deadline first,
  ties by least slack); a past deadline, a deadline whose work is done and a
  promise outside the plan are never promoted; the completion of a work the
  plan only partly carries.
- `apply_hard_deadlines` (§Hard deadlines are guarantees): a carrier leaf after
  unfinished siblings ⇒ only the carrier is work, it is served first and the
  siblings keep their place and their soft urgency; a carrier parent ⇒ its
  subtree; a sibling never gets the hard date; a direct, a transitive and an
  ancestor blocker are served before the carrier; a blocker in Triage and a
  blocker in a killed bucket are served; a blocker that is not mine is named,
  not served; a `blocks` cycle terminates; a Triage carrier (unplaced) gets no
  promise; two promises never claim the same issue (a nested hard carrier, a
  blocker shared by two dates).
- The super bucket is charged to the regular bucket chain: over a long horizon
  the buckets keep their weight ratio (30:10 ⇒ ≈3:1) with the promoted hours
  counted in the owning bucket's share.
- Soft deadlines are never promoted: a missed one carries the "at risk"
  sentence.
- A snoozed ticket is not a suggestion (its sequence advances or leaves the
  tree), and a tree whose only work is snoozed has the `AllSnoozed` empty
  state, not `AllIdle` (03 §Snoozed tickets).
- The fixture of the real case (REMY-454 in `Internal(30) › Cybersec
  Crisis(10)`, hard deadline Friday, 0.86h mean / 2.9h p90, next to the
  100-weighted Niji Merger bucket, now Wednesday 10:30, 09:00–18:00 Mon–Fri
  with half of it in meetings): the ticket is served from the super bucket
  first, completes inside `safety · A`, and its urgency is floored.
