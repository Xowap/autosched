# Autosched — task board

Status legend: `todo` · `wip` · `review` · `done`. The orchestrator updates
statuses; workers only read this file. Each task cites the specs it must
satisfy; acceptance criteria (AC) are checked by the reviewer.

## Phase 0 — foundation (orchestrator)

| ID | Task | Status |
| --- | --- | --- |
| T00 | Workspace skeleton, agent config, skills, specs, `scripts/check.sh` | done |

## Phase 1 — independent foundations (parallel)

### T01 — App shell + headless screenshot harness — `crates/app` — status: done
Specs: 00 (runtime model), 08 §Shell, 09 §Screenshots. Skills: gpui-kit, gpui-kit-design-guides, autosched-rust-patterns, autosched-ui-verification.
- `autosched` binary: clap CLI skeleton (no subcommand ⇒ UI; `--db`, `--demo` flags parsed, may be no-ops for now), tokio runtime on its own thread, `Services` global (db optional for now), `Clock` from `AUTOSCHED_NOW`.
- `AppView` root: TitleBar, TabBar `main-tabs` with Triage / Work buckets / Scheduling (bare tab panels — no fake UI), `secondary-1/2/3` shortcuts, wrapped in `Root`.
- `autosched-shots` bin (feature `test-support`) rendering `AppView` scenarios `triage`, `buckets`, `schedule` in light+dark to `target/shots/*.png` via headless GPU rendering (see `.reference/gpui-kit/crates/kit/tests/rendering.rs`).
- One UI integration test `crates/app/tests/ui_shell.rs`: clicking each tab shows its view (by ElementId).
- `[profile.dev.package]` opt-levels per GPUI Kit installation docs in root Cargo.toml.
- AC: `cargo run -p autosched-app` opens a window; shots produced and non-blank; UI test green; clippy clean.

### T02 — Core: issue graph, sequences, heads, triage, work hours, clock — `crates/core` — status: done
Specs: 03 (all), 04 §Work hours. AC: all tests listed in 03 + work-hours tests in 04 exist and pass; `IssueGraph`, `WorkSequence`, `head`, `heads_in_order`, `triage`, `remaining_hours`, `sequence_deadlines`, `available_focus_hours`, `Clock`/`FixedClock`/`SystemClock` public and documented.

### T03 — Core: hierarchical surplus round robin scheduler — `crates/core/src/schedule/` — status: done
Specs: 04 (all). Uses its own input types (`SchedNode`, `SeqInfo`, …); work-hours function from T02 may not exist yet — define `trait FocusHours { fn available(&self, deadline: NaiveDate) -> f64 }` input so tests can inject values; T02's function will implement it later. AC: every test in 04 §Required tests incl. proptest; presets; `Suggestion.reasons` human readable.

### T04 — Core: work-interval derivation — `crates/core/src/worklog.rs` — status: done
Specs: 05 §1 (event shape, as Rust types with serde), §6. AC: all §6 tests; report-line formatter; serde round-trip of the JSONL contract.

### T05 — DB: migrations, entities, repositories, config — `crates/migration`, `crates/db` — status: done
Specs: 01, 00 §Configuration, skill autosched-rust-patterns. AC: initial migration creates every table of 01 with indexes/constraints; `connect(path)` applies pragmas + migrations; `testing::memory_db()`; repos: issues upsert/load graph, buckets CRUD + move (with cycle prevention) + reorder, placements, discards (+undo), work events insert-ignore + intervals replace, settings get/set JSON, ingest cursors, estimates/aspects/embeddings/model artifacts basic CRUD; `Config` loader with defaults; tests for each repo.

### T06 — OpenCode work-report plugin + history backfill — `plugins/work-report` — status: done
Specs: 05 §1–§4. TypeScript + bun. AC: JSON schema; `detector.ts` with ≥ 25 table tests; V2 plugin capturing prompts/assistant messages/tools/skills into JSONL; `backfill.ts` working **read-only** on a copy of `~/.local/share/opencode/opencode.db` (run it with `--out /tmp/opencode/wr-test` and paste its summary); `bun test` green; README with install instructions.

### C1 — Contract `autosched-core` (T02+T03+T04 merged without a contract phase) — status: done
Reviewer-only task on the whole `crates/core`. Must include: one `Deadline` type (`sequence::Deadline`, schedule reuses it), one `WorkSchedule` (`workhours`), `struct ScheduleFocusHours { now, schedule }` implementing `schedule::FocusHours` via `workhours::available_focus_hours`; consistent naming across modules; DI check (`SystemClock` is the only wall-clock reader); delete defensive code and speculative API.

### T06b — Data-driven marker rules — `plugins/work-report` — status: done
Spec 05 §2 (revised) + `docs/research/work-start-patterns.md` §7. AC: rules R1–R7, S1–S3; session titles captured live (`session.renamed`) and in backfill; `work-start-cases.jsonl` acceptance test with the precision/recall thresholds printed; backfill re-run summary vs previous (marker counts by source).

## Phase 2 — integrations (after their deps)

### T07 — Replication (WAL shipping + restore) — `crates/replicate` — status: done — deps T05
Specs: 07. AC: all tests of 07 §Tests with InMemory store; library `restore(...)` entry point (CLI wiring in T10); shipper task API `Replicator::start(db_path, store, cfg) -> handle` with status watch channel.

### T08 — Linear sync — `crates/linear` — status: done — deps T05
Specs: 02. AC: wiremock tests (pagination, incremental cursor, closure fetch of ancestors/children/blockers, rate-limit backoff, fetch by identifiers); library `sync(...)` entry point returning counts (CLI wiring in T10); `[linear] base_url` config.

### T09 — Work-report ingestion + report CLI — `crates/worklog` — status: done — deps T04, T05
Specs: 05 §5, §6 output. AC: local ingestion with cursors and dedupe (tests with temp dirs); ssh path implemented via `ssh` subprocess behind a `RemoteShell` trait with a fake for tests; `ssh_args`; `max_tickets_per_message` rule in core (05 §6.1); library entry points for ingest / report / backfill (CLI wiring in T10).

### T10 — Demo seed + app data wiring — status: T10a done (its CLI subcommands are removed by T19)
T10b was cancelled (it was CLI wiring). Its library items moved: `exclude_directories` + highest-confidence upsert → **T10c**.

### T10c — Worklog rules: excluded directories + confidence upsert — status: done
Spec 05 §5 (upsert keeps highest confidence) and §6 rule 0 (excluded directories, from Settings). Library + tests only.

### T11 — Estimation pipeline — `crates/estimate` — status: done (follow-up in T15: widen the extraction key to every prompt input, spec 06 §1, + bump PROMPT_VERSION)

## Phase 3 — the application (specs 08, 12, 13, 14)

### T12 — Triage page — status: done — deps T10
### T13 — Work buckets page — status: done — deps T10
### T14 — Scheduling page — status: done — deps T10, T03
(Specs 08 + their tests/screenshots, as briefed. They are built as tab views; T20 moves them into the sidebar shell.)

### T23 — Bucket queue order — status: done — deps T13, T14
Spec 04 §Hierarchical SRR (visit order = `position`, the user's queue) + §Placement order + 08 §Work buckets (queue order, drag up/down with insertion line, Alt+↑/↓) + 08 §Triage (assign inserts by priority). Core: SRR visits children in position order (replace T14's weight-desc order), pure `insertion_position`; update the required tests of 04. App: triage assign and drop-on-bucket-row use `insertion_position`; tree shows buckets and sequences interleaved in position order. UI tests: reorder by drag and by Alt+↑/↓ changes the Scheduling order; an Urgent ticket assigned from triage lands above Medium ones.

### T25 — Complete DataChanged publishers + one position space — status: done — deps T23
Every bucket mutation (weight, rename, create, delete, move) publishes `DataChanged::Buckets` so Scheduling never shows a stale list (UI test: change a weight on Work buckets → Scheduling list changes). Number buckets and placements of a bucket in one position space in `repo::tree` for every write (`buckets::create`/`move_bucket`/`delete` re-parent, `placements::append`/`place`), plus a migration renumbering existing rows; then delete the tie walk in `data::insertion_position`.

### T24 — Top pick per strategy — status: done — deps T23
Spec 08 §Scheduling "Top pick per strategy" (`top-picks`): rank-1 per preset, agreeing strategies grouped, current one highlighted, click selects the row (switching strategy only if needed). UI test + screenshots.

### T26 — Layout balance + resizable panes (all pages) — status: done — deps T24, T19
Spec 08 §Layout & balance. User feedback: "the panels/columns don't feel very balanced visually (the different options are super tight); it would be nice to have them resizable". Audit every page + Settings against the design guides (screenshots at 1280×800 / 1600×1000, light/dark), define one spacing scale in one place (shell module), apply it; resizable panes with persisted sizes everywhere; collapsible top-picks pane; "Working now" banner copy shortened so the title survives. UI tests: drag a handle → size persisted and restored; minimums respected.

### T27 — UI polish backlog — status: done — deps T21
Restore dialog rows name only the generation id, which holds nothing to choose on (in E2E-3 the fresh database's generation and the lost one's carry the same stamp — `20261027T090000-c5913502` vs `-3ff7cafd` — and differ only by a random suffix): show the facts the listing already has (snapshot size, newest object time) as `Restore <gen> · <time> · <size>`, so the generation that holds the data is recognisable; **kit accessibility gaps found by the E2E-2 harness (spec 10 §Harness, measured on the demo database — report them upstream, do not patch the vendored kit): a popover/menu trigger registers no accessibility action at all (`Assign to bucket…`, `Mark done`, `Mark canceled`: `nActions == 0` where a button carries `click`), a command palette's options are `list item`s with an empty accessible name, and a text field exposes neither a value nor any way to write it (name stays the placeholder; `accesskit_atspi_common` registers no `EditableText` and `do_action` only ever sends `Action::Click`)**; Status panel + Activity on the `shell::space` scale; Activity run status as word + dot (not colour only); Work log ticket-detail session rows ellipsized, "No signal was ignored for this ticket"; `scripts/e2e.sh` fails when a filter matches no test; estimate crate: delete the now-unused dry-run path (`RunOptions::dry_run`, `ModelState`, superseded by `plan_calls`); `--demo` gets a machine shell that never runs bun/backfill; status rows keyboard-focusable; Tune option columns flexible; Settings Save/Test disabled while running; "Open data folder" hidden for in-memory DBs; ui_backup test scrolls instead of a tall window; at the 960 px minimum window every page's pane group fits (today the primary pane overflows right on Triage/Work log); scheduling usable at 960 px (raise MIN_SIZE or collapsible explanation pane); **a kit gap measured while checking the panes (report it upstream, do not patch the vendored kit): the divider's drag band is 9 px — `gpui_base::resizable`'s `HANDLE_SIZE` (1 px) plus `HANDLE_PADDING` (4 px per side), both `pub(crate)`, so no application can widen it (spec 08 §Layout & balance records the measurement); a settable band is the ask**.

### T28 — Triage & buckets feedback (user, 2026-10-28) — status: done — deps T12, T13
User feedback on the real app:
1. Triage: after assigning a ticket to a bucket, the bucket picker's filter text resets (empty), ready for the next ticket.
2. Undo for "add to bucket" (placement), not only for discard — same undo affordance (toast/button + shortcut) as discard, restoring the ticket to Triage.
3. Quick actions "Mark done" / "Mark canceled" on an issue (Triage details, bucket inspector): a Linear `issueUpdate(stateId)` mutation (first Linear write — spec 02 gets a §Mutations). The target is a state of the issue's team with type `completed` / `canceled`; when the team has several (e.g. Done, In Production, Merged…), the action is a menu of them (fetch & cache team states with the sync); the cache updates from the mutation's returned issue, the ticket leaves Triage/its sequence head, and it is undoable (restores the previous state). Errors shown, not swallowed.
4. Buckets tree: creating an item lags strongly — profile and fix (likely a full reload/re-render per DataChanged or an O(n²) rebuild); renaming: the old name sometimes comes back into the text field while typing — a reload must never overwrite an input being edited (keep the editing InputState, ignore/merge DataChanged for the row under edit).
5. Resizable panes "work moderately well": make dragging smooth and reliable (hit area, min sizes, no jumps, persisted sizes restored exactly) on every page.
6. Ticket lists are cut at the end: the last rows of Triage / bucket / scheduling lists must be reachable (scroll containers with `min_h_0`, no clipping by the status panel/footer).
7. "Locate in buckets": from an issue (Triage details, Scheduling, Work log), an action that switches to Work buckets, expands every ancestor bucket of the ticket's placement (or the whole tree), scrolls to and selects the ticket row.
8. Show the Linear project's name of an issue when it has one (`issue.project_name`, already synced): on its rows (Triage, buckets, Scheduling — e.g. a muted tag next to the team key) and in the details/inspector. Demo data gets a few issues with projects.
UI tests for each item, shots light/dark, live check via scripts/isolated-app.sh.

### T29 — Work log layout on real data (user, 2026-10-28) — status: done — deps T21
On the user's real history (3239 intervals) the Work log day view and its ticket detail overlap and overflow ("it's overlapping and shit"):
- the detail pane's content is not clipped to its pane: long lines (session row `machine · ses_… · /path · time`, the raw "worked on from [2026-10-27 14:10, …]" report line, marker lines) run over the day view and past the window; interval/duration columns of the day rows collide with the pane edge;
- the day's "Ignored signals (39)" list dominates the page with multi-line excerpts — collapse it (closed by default, count in the header), one line per signal, ellipsized, details on demand;
- rows need a real layout: ticket title ellipsized, interval list + duration in fixed right columns that never overlap the title, wrapping intervals into a "+N more" rather than overflowing;
- detail pane: grouped sections (summary, intervals, sessions, markers, ignored) with consistent spacing per `shell::space`, values ellipsized with full text on hover/tooltip, the report line formatted as human ranges ("14:10–14:14"), not the raw `[2026-10-27 14:10, …]` text;
- check at 1280×800 and 1440×900 with realistic long content (seed a shots scenario with long titles, long paths, 40 ignored signals, 10 sessions).
Live check against a COPY of the user's DB is allowed: `sqlite3 -readonly ~/.local/share/autosched/autosched.db ".backup /tmp/opencode/<dir>/copy.db"` then `scripts/isolated-app.sh start -- --db /tmp/opencode/<dir>/copy.db`.

### T30 — Work detection: creating/managing a ticket is not working on it (user, 2026-10-28) — status: done — deps T06, T16
User: "your history reading is not good… you're making no difference between when I just create an issue and when I work on it." Sessions where tickets are created, triaged, re-parented, commented or have their status changed (Linear write tools: create/save/update issue, comments, `parentId`, `stateId`; code-mode `tools.linear.*` doing the same; user text like "create a ticket…", "make it a child of…", "mark … done") must not start work intervals on the tickets they name or create. Data-driven like T06: analyse the user's real history (READ-ONLY copy of `~/.local/share/opencode/opencode.db`), extend `docs/research/work-start-patterns.md` with the creation/management shapes found (counts + examples), add suppression rules (S4…) to spec 05 §2, label new cases in `docs/research/work-start-cases.jsonl`, keep precision ≥ 95 % / recall ≥ 65 %. Distinguish read (`get_issue` at session start = likely work) from write (create/update = management). Re-import must apply new rules to already ingested history: backfilled events of a machine are replaced on re-import (no stale markers left from older detector versions), and intervals recomputed.

### T31 — Follow-ups — status: todo
Show the estimate range (p10–p90) next to the estimate in Triage details / bucket inspector / scheduling explanation (spec 06 §6; stored, not rendered); Triage gets the same "load older than a write never publishes" guard as Work buckets (spec 08 §Async rules); an estimate's prediction must refresh when a non-prompt feature changes (priority, due date — today keyed on content_hash of the prompt only); the 2-min ingestion reads all 109 k events each run (~1.8 s holding the only connection) — read incrementally; upstream asks to gpui-kit: wider resize hit band (`HANDLE_SIZE`/`HANDLE_PADDING` are `pub(crate)`), Click action on popover triggers, accessible names on palette options, text field value over AT-SPI.

### T32 — Estimation must not freeze the app; retrain only on real changes (user, 2026-10-28) — status: done — deps T07, T15
User: "estimates re-computing is smashing my CPU" + the Scheduling page shows "Failed to acquire connection from pool: Connection pool timed out", after adding ONE label to ONE ticket. Facts (real DB): estimates run 136 took 100 s at ~170 % CPU ("estimated 339 issues (2 calls, 2016 cached), model gbm") — a full cross-validation + GBM refit and every prediction recomputed; `max_connections(1)` in `crates/db/src/connect.rs`; `model_version` hashes every label's hours to 6 decimals (`crates/estimate/src/model.rs`), so any re-derived interval retrains; 109 k work events / 3.3 k intervals after the history import. Required: (1) the UI never waits on a background job — find what holds the DB / starves the runtime during a run (CPU-bound training on async workers? one pooled connection held across a long section?) and fix it (spawn_blocking for training/CV/prediction with owned data; a pool that lets readers proceed — SQLite WAL allows concurrent readers; keep the WAL shipper's invariants, spec 07); (2) a ticket edit (label, title) costs one re-extraction + one prediction, not a retrain: the model version must change only when the training set changes meaningfully (e.g. labels rounded to a coarse grid / relative tolerance, documented in spec 06 §0) and predictions of unchanged issues stay cached; (3) measure on a COPY of the user's DB before/after (wall time + CPU of an estimates run after a one-label change; UI responsiveness during a run), report numbers.

### T33 — Know whether OpenCode actually loaded the plugin (user, 2026-10-28) — status: done — deps T16
Real case: the plugin was installed on carter at 08:51 but carter runs a long-lived `opencode serve --service` started Oct 20, which never re-discovers plugins, so nothing was captured for 1h30 of work while the UI said "installed". The plugin writes a small heartbeat when OpenCode loads it (e.g. `<reports root>/<machine>/plugin.json` `{version, loaded_at, pid}`, refreshed periodically or on each event); the machine's plugin row distinguishes "installed, not loaded by OpenCode yet — restart OpenCode on <machine> (a long-running `opencode serve` only discovers plugins at start)" from "loaded <ago> (v0.1.0)"; Install plugin's success text says OpenCode must be restarted; spec 05 §3. Tests (plugin + app UI), no real machine touched.

### T34 — Hard deadlines are guarantees, not weights (user, 2026-10-28) — status: done — deps T14, T23
Real case REMY-454 (High, "Hard Deadline", due Fri 30, estimate 0.86 h p10 0.25 p90 2.9, in Internal(30) › Cybersec Crisis(10) next to Niji Merger(100)): urgency ×1.22 only, ~1.3 % share after nesting, ranked far down. User chose A + B + D:
**Revised by the user (supersedes A below):** a virtual top-level **Hard deadlines** super bucket that always wins over the normal buckets (served strictly first), holding only the hard-deadline tickets whose deadline is **unlikely to be met** by the normal schedule: feasibility = the remaining work needed to satisfy the deadline (p90, summed over every unfinished member of the sequence that must be done for it — all sub-issues of a parent carrying the deadline; for a sub-issue, the members before it in sequence order plus itself) vs `safety · A` and vs where the normal SRR plan would complete it. Inside the super bucket: earliest deadline first, ties by least slack. Tickets that are on track stay in their normal bucket. Explanation names it ("in Hard deadlines: needs 6.4 h (3 sub-issues, p90) of 12.8 focus hours left"). The super bucket appears in Scheduling (not in the Work buckets tree).
A. Deadline feasibility pass after SRR: walk the emitted plan accumulating simulated focus hours; a hard-deadline sequence whose completion falls after `safety · A` (A = available focus hours to its deadline, safety default 0.7, in StrategyParams) is moved up to the latest position where it completes within that bound (its packets, in order; ties by earliest deadline). Soft deadlines that would miss get an "at risk" reason, not moved. Explanation states it ("moved up: would finish after its hard deadline — needs 2.9 h, 12.8 focus hours left").
B. Hard deadlines use the p90 estimate for R in U and in the feasibility pass (soft: mean as today).
D. Calendar floor: within the last `hard_floor_days` (default 2) working days before a hard deadline, U ≥ `hard_floor_urgency` (default 10).
Pure core, spec 04 updated, table-driven tests incl. the REMY-454 tree reproduced as a fixture (asserts it lands in the first slots needed to finish by Fri with margin), existing SRR tests kept green; Tune exposes the new params; top picks per strategy follow.

### T35 — Quick actions on any selected issue (user, 2026-10-28) — status: done — deps T28
One shared quick-action set on the selected issue in Triage, Work buckets, Scheduling (and Work log where it makes sense): buttons in the details/inspector/explanation + context menu + keyboard shortcuts (listed in the UI, spec 08):
1. **Hard deadline** toggle: adds/removes the `Hard Deadline` label (the configured `hard_deadline_label`) in Linear (`issueUpdate` labelIds or `issueAddLabel`/`issueRemoveLabel`; label id looked up by name for the issue's team/workspace and cached; create nothing silently — if the label does not exist, say so). If the issue has no due date, ask for one (date picker) and set `dueDate` in the same action. Undoable.
2. **Start / Stop working** (declarative): writes a `manual` marker (confidence 1.0) / an `end` event into this machine's own work-report JSONL (same schema, spec 05 §1) so the ordinary pipeline derives the interval; the app shows which issue is being worked on now (status panel + row tag) and Stop ends it; starting another issue switches. Manual markers never suppressed by S1–S4. Does not touch Linear.
3. **Mark done / Mark canceled** (exists from T28) available everywhere above + shortcuts.
4. **Copy**: Ctrl+C copies the identifier of the selected issue; Ctrl+Shift+C copies a starting prompt (e.g. `Work on REMY-454 — <title>\n<linear url>`) that the plugin's detector recognizes as a work start (assert with the real detector: user_intent ≥ 0.85); a toast confirms.
Tests (core/worklog/plugin/app UI), wiremock for Linear writes, shots light/dark.

### T36 — Old closed tickets leave the Work buckets tree (user, 2026-11-05) — status: done — deps T13
User: "Tickets that have been done for 1+ week should not appear anymore in work buckets." Rule (fixed, not a setting): an issue that is closed (state type `completed` **or** `canceled`) and whose `completed_at` / `canceled_at` is more than **7 days** before `Clock::now()` is hidden from the Work buckets tree — a whole placed sequence whose root is such an issue, and a single member row (sub-issue) of a live sequence alike (its subtree goes with it). The placement row is **kept** in the DB (the sequence must never come back into Triage) and nothing else changes: scheduling, history, served hours and the inspector of visible rows are untouched. Closed tickets inside the 7 days stay visible exactly as today. Time is a parameter (pure helper in `autosched-core`, e.g. `IssueNode` gains `closed_at: Option<DateTime<Utc>>` filled from the DB row, plus a predicate taking `now`); check the sync really stores `completed_at` / `canceled_at` (Linear always sends them for closed issues); a closed row without one (synced before the column existed) stays visible until the next sync fills it — document it in the spec. Spec 08 §Work buckets (and 03 if the predicate lives there) updated. Tests: core table-driven (completed / canceled / open × 6 days / 8 days / no timestamp), a UI integration test on the buckets tree (old done sequence and old done sub-issue absent, recent done one present), demo data gets one old done sequence, shots light/dark.

### T37 — Hard deadlines: carrier subtree only, blockers inherit (user, 2026-11-05) — status: done — deps T34
User: "Only a ticket that has directly the Hard deadline label or its children has a hard deadline, it's not impacting siblings (even if they are in the same sequence). On the other hand, something that is blocking directly or indirectly a hard-deadlined ticket should be considered as hard deadline." This revises spec 03 §Deadline / `sequence_deadlines` and spec 04 §Hard deadlines are guarantees (T34):
1. **Scope = the carrier's subtree.** The hard set of a deadline is the member carrying the hard-deadline label plus its descendants (non-canceled). The members *before* it in sequence order are **no longer** required work (drop the "members before it in sequence order plus itself" rule) and siblings never get hard urgency, p90 weighting, the calendar floor or promotion. User decision: **the hard ticket jumps ahead** — when its deadline is at risk, the super bucket serves the hard set's actionable leaves directly (in sequence order among themselves), before the earlier unfinished siblings, which stay at their normal place in the normal round robin with only their own (soft) deadlines. In the normal round robin a sequence's hard deadline urgency only applies while serving leaves of its hard set (or define the cleanest equivalent and justify it in the spec: e.g. the hard set is scheduled as its own virtual sequence inside the same bucket); a sibling never inherits the hard date as its own deadline.
2. **Blockers inherit.** Any issue that blocks a hard-set member — directly, or transitively (a blocker of a blocker…), including blockers of an ancestor of the carrier (they block the whole subtree, spec 03 head rule) — is itself hard with the **same date** (earliest when it blocks several), and its own subtree is in the hard set too. User decision: this covers blockers that are **mine** and actionable by me (assigned to me, or unassigned and created by me) **wherever they are: in any bucket or still in Triage** (a Triage blocker can be served from the *Hard deadlines* super bucket). Blockers in a killed bucket: still served (a promise wins), say so in the spec. Blockers not actionable by me (someone else's, not cached) are not scheduled but are named in the explanation ("blocked by KFF-12 (Alice)"). Blocker work counts in the deadline's required `hours`/`hours_p90`, and the super bucket serves blockers before what they block. Cycles in blocks relations must not loop.
3. Explanations / reason tags say why a ticket is hard when it inherits it ("Hard deadline (blocks REMY-454, due Fri 30)"); ticket rows show the `Hard` badge only for the label carrier and its subtree, inherited ones a distinct `Blocks hard` tag (spec 08).
Pure core (`autosched-core`: `sequence.rs`, `schedule/`), app wiring only where Triage blockers must reach the scheduler input. Specs 03, 04, 08 updated (and `docs/user-guide.md`). Tests: table-driven core cases (carrier leaf after unfinished siblings ⇒ only the carrier counts and is served first; carrier parent ⇒ its subtree; sibling urgency unchanged; direct blocker, transitive blocker, blocker of an ancestor, blocker in Triage, blocker not mine, blocks cycle), REMY-454 fixture still green, existing SRR tests kept green or updated with justification; shots of Scheduling light/dark.

### T38 — Snooze a ticket until the next morning (user, 2026-11-19) — status: done — deps T35
User: "add a feature to snooze a ticket? Aka you click the button, it gets a visible 'snoozed' label until the next morning and doesn't candidate for scheduling until then."
A **snooze** is user state (`snooze` table: `issue_id` PK, `until`, `snoozed_at`), never a Linear write. While `until > now` the ticket is not a head, not remaining work (`run` and `p90`) and not part of a hard-deadline promise (a snoozed carrier has no promise, a snoozed blocker leaves what it gates unservable); a snoozed ticket and its subtree are deferred. Snoozing sets `until` to the next working morning — the next local `start` of the Settings work hours strictly after the click (`workhours::next_workday_start`, pure, Mon–Fri/weekend/DST tested) — and **Unsnooze** deletes the row. Quick action on Triage, Work buckets, Scheduling and Work log: button, context menu and `z`, undoable both ways; a `snoozed until <Day HH:MM>` tag on the ticket's rows/details (the row tag instead of `idle`), and a truthful Scheduling empty state (`AllSnoozed` / mixed counts). Specs 00, 01, 03, 04, 08 and the user guide updated. Tests: core (next morning, skipped head, deferred subtree, promises), DB repo, app scheduling + empty state, one UI test (snooze → tag + row, unsnooze → gone), `triage-snoozed` shots light/dark.

### T39 — Plugin uploads live events to S3 (user, 2026-11-24) — status: done
User: "instead of writing to a log file it dumps a new file every minute to the S3 bucket that is used for backups (store the credentials SECURELY)".
`plugins/work-report` only. Spec 05 §1, §3, §3a (normative). Replace the live `JsonlWriter` path by: in-memory chunk → sealed into the outbox every `flushSeconds` (60) → `PUT` via an injected `ObjectPut` port (prod: `Bun.S3Client`, path style, no new npm dependency) under an attempt-time key; outbox survives restarts, deleted per chunk after success; cleanup seals and tries one last upload. Credentials file loader (`credentials` option, default `$XDG_CONFIG_HOME/autosched/work-report-upload.json`; refuses group/other-readable file or dir, re-read every flush, never logs a value). Heartbeat `upload` block (`last_ok`, `last_error`, `pending`), state changes written at once. Options `credentials`, `flushSeconds`. Backfill unchanged (local `backfill/`). Bump `package.json` to `0.2.0`; README updated (install, credentials, security rationale). Tests (`bun test`): batching per minute with a fake clock/timer, no empty uploads, failure keeps chunks and retries in order, restart uploads the leftover outbox, key format/monotonicity, permission refusal (0644 file, 0755 dir), malformed credentials, heartbeat upload status, and one test against a real S3 (`Bun.S3Client` → a local SeaweedFS/MinIO in Docker if available, skipped with a printed reason otherwise). `bun test` + `bun run typecheck` green.

### T40 — App: S3 ingestion, upload key, credentials install, Incus-reachable remotes (user, 2026-11-24) — status: done — deps T39 (contract only: spec 05 §3a)
Spec 05 §3 install, §3a, §5 (normative), 12 §2, 01 `ingest_cursor`, 10 E2E-1. (1) `autosched-worklog`: S3 live ingestion through `object_store` (`s3:<machine>` cursors, machine discovery by delimiter listing, 10-min overlap, re-read events not counted), wired into the Work reports job using the backup's client + keyring creds; local/ssh file ingestion kept for `backfill/` and legacy `live/`. (2) `LocalShell` runs `sh -s` with the command on stdin (like `SshShell`). (3) Installer writes the upload credentials file through the shell (umask 077, tmp, chmod 600, mv) from Backup settings + new keyring items `work_reports/upload_access_key` / `upload_secret_key`; refuses with a clear message when either is missing; that command's failures carry a redacted label only (test: the secret never appears in a `RemoteFailure`, a log entry or Activity). (4) Settings › Work reports: upload key fields (secret fields like Backup's); `ssh_args` parsed/shown as POSIX shell words (a `ProxyCommand=incus exec …` value round-trips). (5) Plugin row shows the heartbeat's `upload` status. (6) `crates/e2e` E2E-1 moved to S3 uploads (Seaweed) and `scripts/e2e.sh` green. Tests for each; clippy/fmt clean; screenshots of Settings › Work reports light/dark inspected.

### T41 — The plugin uploads with the backup key (user, 2026-11-24) — status: done — deps T40
User: "for the access key … do it automatically, I don't need separate settings for this". Spec 05 §3 install + §3a credentials, 12 §2 (normative). Delete the upload key: the `work_reports/upload_*` keyring names, the two Settings › Work reports fields, their tests/shots; the installer writes the backup key (`backup/access_key`, `backup/secret_key`) into the machine's credentials file and refuses naming Settings › Backup when it is missing. E2E fixture/scenario configure only Settings › Backup. User guide, plugin README and `docs/opencode.md`-style wording: one key, recommend limited-access Spaces key on this bucket + versioning. Net diff must shrink the code.

### T42 — Hourly folders for live objects (user, 2026-11-25) — status: done — deps T41
User: "the folder structure is super flat… you can't have thousands of files in a folder even on S3". Spec 05 §1, §3a object names, §5 S3 cursor (normative): `live/<YYYY>/<MM>/<DD>/<HH>/<stamp>-<pid>-<n>.jsonl`. Plugin key builder + tests; app ingestion: offset key built with the same folders, stamp parsed from the file name (last path segment), recursive listing; tests with keys across an hour and a day boundary in the 10-min overlap. No compatibility code for flat keys (nothing was ever uploaded in production). README / user guide wording.

### T43 — Copy Markdown report from the Work log (user, 2026-11-30) — status: done
User: "add a feature to allow exporting into markdown the list of tickets, labels, full team name and time per day directly into the clipboard? From the work log view, a button to say 'Copy Markdown report'." Plus the project name of each ticket.
Spec 14 §Copy Markdown report (normative). `worklog-copy-markdown` page-header button, drawn only when the range lists a day with work; copies the range totals then per-day tables (ticket, title, full team name from the cached workflow states, project, labels, attributed time), oldest day first, `—` for facts the cache does not hold; a toast confirms. Model renders the report (escaping, chronological order, parallel wall clock); UI test copies to the clipboard and checks the button is gone on an empty range; screenshots.

### T44 — Install the plugin from public GitHub, not a copied package (user, 2026-11-30) — status: done — deps T16, T41
User: "Plugin install is just hanging forever… could we have the plugin available on a public GitHub repo (on Xowap)… then it just modifies the opencode config file to go fetch it from the Git/GitHub-generated .zip file."
Spec 05 §3, §4 (normative), 10 E2E-1, 12 §2, plugin README, user guide. The repo is public at `Xowap/autosched`; the plugin lives at `plugins/work-report`. **Install plugin** now writes one `{package: "github:Xowap/autosched#main::path:plugins/work-report", options}` entry into the machine's `~/.config/opencode/opencode.json(c)` — editing the text so every other byte survives, backing the file up once, refusing JSONC-with-comments with the entry to paste — and removes the old copied directory after backing it up. The application runs no `bun install` and waits for no network; OpenCode fetches and updates the package itself. The plugin's `@opencode/plugin` import became type-only (no runtime dependency, version 0.3.0). The backfill sources are written to `<data>/autosched/backfill/<version>/` (no `node_modules`). Status: config entry = configured (legacy directory = "installed the old way"), heartbeat = loaded. Tests: `opencode_config` text-preserving upsert/read (comments, other plugins, re-install), worklog installer/status, app job + Settings UI, e2e fixture points its config at the workspace plugin; `bun test`/typecheck, `scripts/check.sh`, screenshots.

### T19 — Settings in SQLite + keyring + Settings window — status: done — deps T10
Spec 12 §2, 00 §Configuration, 13 (account tables). Replace the TOML `Config` by the typed `Settings` model stored in `setting` (`config.<section>`), `Secrets` trait (keyring via the Secret Service crate already in the dependency graph — check `oo7`/`keyring` — + in-memory impl), migrations for `linear_account`, `everhour_account`, `issue.account_id` (+ uniqueness `(account_id, identifier)`), multi-account viewer set in `GraphConfig`. Remove the CLI subcommands of T10a (keep `--db`, `--demo`). Settings window with all sections and Test buttons (Test buttons call the real clients). UI tests + screenshots per section.

### T15 — JobRunner, status panel, notifications, Activity page — status: done — deps T19, T07, T08, T09, T11
Spec 12 §1 (status panel, title bar actions), §3, §4, §5: `job_run` and `log_entry` tables, tracing layer into SQLite, JobRunner with periodic + manual jobs (Linear sync per account, ingestion local+remotes, estimation, replication), status watch channels, DataChanged, Notifications with Details, diagnose() hints, Activity page with job runs, error chains, log viewer, health cards. Restore from Settings › Backup (reopen on the restored DB) and on first start.

### T20 — Application shell v2 (sidebar) — status: done — deps T12, T13, T14
Spec 12 §1 now, with only what works today (no fake UI): replace the tab bar by the GPUI Kit `Sidebar` navigation (`("nav", page)`: Triage with its real count badge, Work buckets, Scheduling), `secondary-1…3` shortcuts, last page persisted in `setting["ui.last_page"]`, title bar in the spec's style, page headers (title + page-level actions) per the design guides, first-start welcome only if it can state real facts. Cross-page navigation ("Show in buckets") keeps working. Later tasks add their own pieces to this shell: T15 adds the status panel, Activity nav item + badge, Sync now and the Settings button (with T19); T21 adds Work log; T18 adds Export to Everhour.

### T21 — Work log page — status: done — deps T15, T10c
Spec 14, including the shared day-timeline component (reused by T18).

### T22 — Multi-account sync & attribution — status: done — deps T19
Spec 13: per-account Linear sync jobs, identifier resolution with ambiguity, account tags in issue rows.

### T18 — Everhour export — status: done — deps T15, T21, T22
Spec 11 + 13 (per Everhour account). New crate `crates/everhour` (Adapter) + `autosched-core::export` allocation (04:00 day boundary) + `ExportPlan` + the export preview window (§3b, reusing T21's timeline); `[everhour]` config (`base_url`, `api_key_env`). AC: §1 core tests, wiremock client tests, preview window UI test (range, scroll, apply) on the demo DB with a mocked Everhour; manual check of the Linear task-id scheme on the real account documented (orchestrator provides the key).

## E2E track (spec 10) — happy paths through the real UI

### E0 — E2E harness (fixtures, UiDriver via AT-SPI spike, scripts/e2e.sh) — status: done — deps T19, T15
Spec 10 (harness + "E0's smoke scenario"). AC: `tests/smoke.rs` opens every page and quits cleanly on the real binary over `FakeLinear`; `tests/fixtures.rs` drives every fake with the real client; `scripts/check.sh` excludes `autosched-e2e` and `scripts/e2e.sh` runs it; the user's display, session/accessibility buses, `/run/user/<uid>` and keyring are never touched, and no Xvfb, D-Bus daemon or container is left behind.
### E1 — E2E-1 conversations → Work log → Everhour — status: done — deps E0, T18, T21
### E2 — E2E-2 plan the work — status: done — deps E0, T20, T22
### E3 — E2E-3 disaster recovery — status: done — deps E0, T15

Every later task that adds a user-visible feature keeps `scripts/e2e.sh` green.

## Phase 4 — real data

### T16 — Plugin installer + history import in the UI, run on real data — status: done — deps T15, T19
Specs: 05 §3 install, §4, 06 §7: Settings › Work reports › Install plugin (local + remote), Import history (local + remote), Settings › Estimation › Train on history; documented run on the user's real data (orchestrator coordinates credentials).

### T17 — README & user docs — status: done
