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

### T10 — Demo seed + app data wiring + CLI — `crates/app` — status: T10a done, T10b wip (split: T10a now = seed, composition root, DB, `triage`/`place`/`schedule`/`dev seed` CLI, SchedNode assembly, `--demo`; T10b after T07–T09 = `sync`, `worklog *`, `restore` CLI) — deps T01, T05 (T10b: T07, T08, T09; T10b also implements `[worklog] exclude_directories`, spec 05 §6 rule 0, and the highest-confidence upsert of work events, spec 05 §5)
Specs: 09 §Demo dataset, 00 §Configuration, rust-patterns §CLI. Composition root: read `AUTOSCHED_CONFIG`/`AUTOSCHED_DB`/`AUTOSCHED_NOW`/secret env vars in main.rs, open the DB, build clients, inject. Wire CLI subcommands `sync`, `worklog ingest|report|backfill`, `restore`, `triage`, `place`, `schedule`, `dev seed`. Implements the `db → SchedNode` assembly (placements + buckets + sequences + estimates + intervals → `SchedNode`, in `autosched-db` or a small app module) used by both the `schedule` CLI and T14. AC: deterministic seed; `autosched dev seed --db /tmp/x.db` then `autosched worklog report --db /tmp/x.db` prints intervals; `--demo` opens the app on it; `open_demo_app` test helper.

### T11 — Estimation pipeline — `crates/estimate` — status: todo — deps T05, T09
Specs: 06. AC: wiremock tests for chat + embeddings; Fake extractor/embedder; PCA; prior/knn/gbm with CV selection; `autosched estimate run|eval|show` CLI (`--offline` uses fakes); tests on a synthetic dataset where size correlates with text.

## Phase 3 — UI tabs (after T10)

### T12 — Triage tab — status: todo — deps T10
Specs: 08 §Triage, 03 §Triage. AC: features of the spec; UI tests: assign from triage, discard + undo, keyboard nav; shots `triage`, `triage-assign-open`, `empty-triage`.

### T13 — Work buckets tab — status: todo — deps T10
Specs: 08 §Work buckets. AC: tree, DnD (into, before/after, root, cycle refused), inspector with name/weight editing, context menu; UI tests for DnD + weight; shots `buckets`, `buckets-drag-over`, `buckets-inspector-bucket`.

### T14 — Scheduling tab — status: todo — deps T10, T03
Specs: 08 §Scheduling, 04. First update `schedule/srr.rs` to the revised **visit order** of 04 (each round ordered by descending weight; test: a hard nearly-infeasible deadline is rank 1 under every preset). Uses the `db → SchedNode` assembly from T10. AC: strategy select + tune panel + explanation; UI test: switching strategy changes order; shots `schedule`, `schedule-explain`.

### T15 — Background jobs, status bar, notifications — status: todo — deps T07, T08, T09, T11
Specs: 00 runtime model, 08 §Shell. The status bar and `sync-now` button are introduced here, wired to real job state (they must not exist before). AC: periodic sync/ingest/estimate/replication jobs with `DataChanged` → view reloads; status bar texts; error notifications; restore-on-first-start prompt.

### T18 — Everhour export — status: todo — deps T09, T10b
Spec 11. New crate `crates/everhour` (Adapter) + `autosched-core::export` allocation + shared `ExportPlan` + `autosched everhour export` CLI + the export preview window (§3b, after T15 so the shell is stable); `[everhour]` config (`base_url`, `api_key_env`). AC: §1 core tests, wiremock client tests, dry-run plan output and `--apply` on a temp DB with a mocked Everhour; manual check of the Linear task-id scheme on the real account documented (orchestrator provides the key).

## E2E track (spec 10) — happy paths, multi-feature scenarios, real pieces

### E0 — E2E harness + E2E-1 — status: todo — deps T06, T09
`crates/e2e` fixtures (TempHome, FakeLlm, OpenCode, Sshd, Autosched; UiDriver spike: prove AT-SPI can see and click the GPUI Kit window, document the decision), `scripts/e2e.sh`, scenario E2E-1.
### E1 — E2E-4 disaster recovery — status: todo — deps E0, T07 (+ `daemon` CLI)
### E2 — E2E-2 Linear → schedule — status: todo — deps E0, T08, T11, T14 (+ `triage`/`place`/`schedule` CLI)
### E3 — E2E-3 UI on the real binary — status: todo — deps E0, T12, T13, T14

Every later task that adds a user-visible feature must keep `scripts/e2e.sh` green; reviewers run the scenarios touching their task.

## Phase 4 — real data

### T16 — Full backfill, plugin installer, end-to-end on real data — status: todo — deps all
Specs: 05 §3 install, 06 §7. AC: `autosched plugin install`, `autosched backfill`; documented run on the user's real history (requires credentials — orchestrator coordinates).

### T17 — README & user docs — status: todo
