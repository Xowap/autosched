# Testing & verification harness

Agents (and humans) must be able to verify everything **without** Linear,
OpenRouter or S3 credentials.

## Levels

| Level | Where | Command |
| --- | --- | --- |
| Pure unit + property tests | `autosched-core` | `cargo test -p autosched-core` |
| DB / repositories / migrations | `autosched-db` (in-memory SQLite) | `cargo test -p autosched-db` |
| HTTP clients | `linear`, `estimate` with `wiremock` | `cargo test -p autosched-linear -p autosched-estimate` |
| Replication | `replicate` with `object_store` InMemory | `cargo test -p autosched-replicate` |
| Plugin | `plugins/work-report` | `cd plugins/work-report && bun test` |
| UI integration (headless) | `crates/app/tests/ui_*.rs`, `gpui-kit` `test-support` | `cargo test -p autosched-app --features test-support` |
| Screenshots (headless GPU render) | `autosched-shots` binary | `cargo run -p autosched-app --features test-support --bin autosched-shots -- --out target/shots` |
| Live app | real window | `cargo run -p autosched-app -- --demo` + computer-use MCP screenshot |
| End to end | real binaries + real window, spec 10 | `scripts/e2e.sh` |

`scripts/check.sh` runs: `cargo fmt --check`, `cargo clippy --workspace
--all-targets -- -D warnings`, `cargo test --workspace`, plugin `bun test`.

## Demo dataset (`autosched_app::demo::seed`)

`demo::seed(db, seed)` (library function; the app's developer flag `--demo`
opens a fresh database seeded with it) creates a deterministic,
realistic dataset (no network):

- me = `user-me`; ~45 issues across teams `KFF`, `GAZ`, `FAH`, `LOG`, `REMY`
  with realistic titles; 5 nested sequences (depth up to 3), 2 blocker
  relations (one active, one resolved), states incl. "In Review", 1 hard
  deadline in 3 days, 2 soft deadlines, 1 overdue soft deadline. One placed
  sequence (`LOG-40`) was closed 30 days ago and one sub-issue of a live
  sequence (`REMY-22`) 60 days ago: both leave the Work buckets tree, `REMY-22`
  taking its child `REMY-7` (done 3 days ago, hidden only with its parent),
  while `REMY-21`, done 2 days ago, stays (spec 08 §Work buckets).
- Buckets: `Clients` (w 20) › `Primagaz` (w 10), `Food@Home` (w 10);
  `Internal` (w 10) › `Kerfufoo` (w 15); `Someday` (w 0). ~8 issues left in
  triage, 2 discarded.
- Work events over the last 21 days on 2 machines producing intervals,
  estimates for most open issues.
- `--demo` flag of the app = seed a fresh temp DB and open it, with a fixed
  "now" (`AUTOSCHED_NOW=2026-10-27T10:00:00+01:00` env var honoured
  everywhere `now` is read, through a `Clock` in `Services`).
- A demo **runs no command on the machine it is shown on**: its work-report
  actions (install the plugin, import a history, reach a remote) answer with a
  refusal instead of running `bun`, `ssh` or a backfill against the user's own
  OpenCode history, and the Settings controls that would ask a machine (the
  plugin state, the install, the import, the remote machines) are **not drawn**.
  It offers no **Restore…** and names no database file either: its database is a
  throwaway file the process has no reason to reopen.

## Screenshots for visual review

`autosched-shots` renders the real `AppView` (the same root view the binary
uses) over the demo dataset with `HeadlessAppContext` +
`Window::render_to_image` (see `.reference/gpui-kit/crates/kit/tests/rendering.rs`
for a working example), at 1280×800, scale 1 and 2, light and dark, into:

```
target/shots/<scenario>-<theme>.png
```

Scenarios: `shell` (the window chrome of spec 12 §1: title bar, sidebar,
page header with a destination hovered), `triage`, `triage-assign-open`,
`triage-nested`, `triage-snoozed`, `triage-working`, `buckets`,
`buckets-drag-over`, `buckets-inspector-bucket`,
`buckets-inspector-sequence`, `buckets-inspector-closed`, `schedule`, `schedule-picks`, `schedule-explain`,
`schedule-tune`, `schedule-working-now`, `empty-triage`.
Each scenario is a function `fn(&mut Window, &mut App, &Entity<AppView>)`
that drives the view (select page, select row, open popover) before capture.
The pages added since carry their own: `activity*` (spec 12 §3), `worklog*`
— including `worklog-long`, `worklog-long-ignored` and `worklog-long-detail`,
a day of ten sessions, a deep directory and forty ignored signals (spec 14) —
and `everhour-preview*` (spec 11 §3b, with `everhour-preview-long` for a day of
tickets nothing posts).
The reviewer agent reads these PNGs (it has vision) and compares them to the
spec and design guides.

## UI integration tests

Use `#[gpui_kit::test]`, open the production `AppView` over an in-memory
seeded DB, `window.render_frame(cx)`, then `click`/`press`/`drag_to` by the
element IDs of 08 and assert both snapshots and DB state. Required flows:
assign from triage, discard + undo, create bucket + set weight, drag sequence
into bucket, drag bucket into own child is refused, strategy switch changes
the suggestion order.
