# Everhour export

Several Everhour accounts are supported: everything below applies **per
Everhour account** (spec 13) — task existence, day emptiness and posting are
checked against each account separately.

Report past work time (from work intervals, spec 05) into Everhour, for all
or part of the past, **only on days that are empty in Everhour**.

## 1. Allocation algorithm (`autosched-core::export`, pure)

Input: the merged per-ticket intervals (`merge_by_ticket`, spec 05 §6) over
the requested range, and the user's timezone.

1. **Split at the day boundary, 04:00 local time** (the day boundary of
   Settings › Everhour, `config.everhour`). Everhour records time per date; work between
   00:00 and 04:00 belongs to the previous date (late-night work stays on the
   day it started). Every interval is cut at 04:00 in `tz`; each piece
   belongs to the date whose 04:00–04:00 window contains it.
2. **Continuous work segments.** Per date, a segment is a maximal set of
   intervals (any tickets) whose union is connected — intervals that overlap
   or touch chain into one segment.
3. **Per-ticket time in a segment.** `t_i` = duration of the union of ticket
   `i`'s intervals inside the segment.
4. **Pro-rata to wall clock.** `W` = segment length (end − start).
   Allocation `a_i = W · t_i / Σ t_j`.

   Example: A 13:00–14:00, B 13:30–14:30 → one segment, `W` = 1h30,
   `t_A = t_B` = 1h, Σ = 2h → A = 45 min, B = 45 min.
5. **Per date and ticket**, sum the allocations over segments, then round to
   whole minutes with the largest-remainder method so that the rounded total
   of the date equals the rounded total wall-clock time of its segments.
   Entries rounding to 0 are dropped.

```rust
pub struct DayAllocation { pub date: NaiveDate, pub entries: Vec<(String /*ticket*/, u32 /*minutes*/)>, pub wall_minutes: u32 }
pub fn allocate(intervals: &TicketIntervals, from: NaiveDate, to: NaiveDate, tz: Tz) -> Vec<DayAllocation>;
```

Required tests: the example above; disjoint intervals → separate segments;
a chain A–B–C where A and C do not overlap but both touch B → one segment;
a segment from 23:00 to 01:30 stays on one date; a segment crossing 04:00 → two dates; DST-change night; rounding keeps the day total.

## 2. Everhour client (`autosched-everhour` crate, Adapter)

REST API `https://api.everhour.com` (each account's `base_url` overrides it,
like every other endpoint: spec 12 §2), header `X-Api-Key` (the account's API
key, from the OS keyring under `everhour/<id>`; spec 13), JSON. Rate limit
≈ 20 req / 10 s: on 429 wait `Retry-After` seconds.

- `GET /users/me` → user id.
- `GET /users/{id}/time?from=YYYY-MM-DD&to=YYYY-MM-DD&limit=…` → time records
  of the range; a date is **empty** iff it has no record.
- Task mapping: Everhour's Linear integration uses task ids
  `li:<linear issue id>`. Resolve with `GET /tasks/li:<issue uuid>`; if that is
  404, `GET /tasks/search?query=<identifier>&searchInClosed=true` and accept a
  single exact match on the identifier. Cache mappings **per account** in
  `setting["everhour.<account id>.task_map"]` (spec 13: two Everhour accounts
  share neither task ids nor permissions).
  **Verified on the real account (2026-10-27)**: Linear-imported projects are
  `li:<linear project uuid>`, tasks `li:<linear issue uuid>` with `number` =
  the Linear identifier (e.g. `KFF-15`) and `url` = the Linear issue URL;
  `GET /tasks/li:<issue uuid>` resolves directly. Other platforms coexist in
  the same account (`ev:` native, `no:` Notion) and are never touched.
- `POST /time` with `{ "task": "<task id>", "date": "YYYY-MM-DD",
  "time": <seconds>, "user": <id>, "comment": "autosched: <identifier>" }`.

## 3. Export procedure

Driven by the preview window (§3b): a date range, optionally restricted to tickets.

1. Recompute allocations for the range (optionally restricted to the given
   tickets: other tickets still shape the segments but are not exported).
2. Fetch the user's Everhour records for the range; keep only **empty** dates
   (and only dates whose 04:00–04:00 window has fully ended: the current day is never exported).
3. Resolve every ticket of the kept dates to an Everhour task. Tickets that
   do not exist in Everhour are **not reported**: their entries are dropped
   (their time is not redistributed to other tickets) and listed as
   `not in Everhour: FAH-84 (0h30m)` in the output. A date left with no
   entries is not exported.
4. The preview shows the plan, one entry per date
   (`2026-10-20  KFF-129 1h45m, GAZ-207 0h45m  (wall 2h30m)`), then the skipped
   dates with their reason (`not empty in Everhour`, `nothing in Everhour`) and
   the dropped tickets per date.
   **Apply** posts the entries date by date and shows what was posted.
   Re-running is safe: a posted date is no longer empty.

## 3b. Export preview window (UI)

An **Export to Everhour…** button (id `everhour-export`, in the title bar
area, present only when an Everhour key is configured) opens a separate
window (GPUI multi-window, ~1000×700, id root `everhour-preview`):

- **Range**: a date range picker (id `export-range`, presets: last week,
  this month, last month, custom). Changing it recomputes the plan (spec §1
  allocation + Everhour emptiness check + task resolution) in the background
  with a spinner, never blocking the UI.
- **Summary strip**: total **wall clock** hours of the range (say so: the plan
  posts pro-rata shares of the time that actually passed, spec §1 steps 4–5),
  hours per **ISO week** (one row per week: `W43  32h10m  ·  5 days`), average
  per worked day, number of days to export vs skipped.
- **Day-by-day list** (scrollable, id `("export-day", date)`): per day the
  date + weekday, wall-clock total, a status tag (`Will export`, `Already in
  Everhour`, `Nothing in Everhour`, `Today — not exported`), and the entries
  `KFF-129  Seminal: on-demand OpenCode…  1h45m` (identifier, ellipsized
  title, minutes in a fixed trailing column) with the dropped tickets folded
  into one dimmed line per reason — `not in Everhour: KFF-272 1h0m, KFF-271
  21m, +4 more` — whose whole list is on hover and in its accessible name, and
  whose tickable accounts stay beside it. Selecting a day shows its timeline
  (the continuous segments as horizontal bars over the 04:00–04:00 window,
  each ticket a colour) so the user sees what was done and when. The list is a
  clipped scroll area (`flex_1()`, `min_h_0()`, `overflow_hidden()`) that ends
  above the footer: a day of many lines never paints over it (spec 08 §Layout
  & balance).
- **Apply** (id `export-apply`, label "Export N days to Everhour"): posts the
  "Will export" days as one run of the job runner (the button shows the run
  in flight; a run is a few seconds of POSTs, so no per-day progress), then
  refreshes the plan (those
  days now show `Already in Everhour`). Disabled-looking or fake states are
  not allowed: the button exists only when there is at least one day to export.

The window uses one planning function (one `ExportPlan`
type in the everhour crate: per-day status, entries, dropped tickets, weekly
totals).

## 4. Tests

- Core: §1 tests.
- Client: wiremock tests for the calls above (incl. 429 + Retry-After).
- UI: headless UI test opening the preview on the demo DB with a mocked Everhour, changing the range, scrolling to a day, applying; screenshots `everhour-preview` and `everhour-preview-day`.
- E2E: E2E-1 ends by exporting its work report to a local `FakeEverhour`
  (allowed fake, like Linear): first run posts the empty days, second run
  posts nothing, a pre-filled day is skipped.
