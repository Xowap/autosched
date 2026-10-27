# Autosched — agent instructions

Autosched is a single-user Rust desktop app (GPUI Kit) that suggests what to
work on next from Linear tickets. **The specs in `docs/spec/` are the source
of truth** — read `docs/spec/00-overview.md` first, then the spec(s) of the
area you touch. The task board is `docs/plan.md`.

## Product shape

A desktop application only — **no CLI** for the user (spec 12). Everything
(config, sync status, errors, diagnostics) is visible and operable in the UI;
all state including configuration is in SQLite, secrets in the OS keyring.

## Ground rules

- Rust edition 2024, toolchain stable (1.98). Workspace deps are declared once
  in the root `Cargo.toml` `[workspace.dependencies]`; crates use
  `dep.workspace = true`. Do not add a dependency that is not needed; prefer
  ones already in the workspace.
- `autosched-core` is **pure**: no IO, no async, no DB, no network, no
  `Utc::now()` (time is a parameter). Put algorithms there and test them hard.
- Only `autosched-app` depends on `gpui-kit`. Before UI work, load the skills
  `gpui-kit` (Coding Guides) and `gpui-kit-design-guides`. GPUI Kit source and
  examples are vendored read-only in `.reference/gpui-kit/` — grep it for
  real API usage instead of guessing (`crates/component/src/**`,
  `crates/kit/tests/**`, `examples/**`). Full docs: `.reference/gpui-kit-llms-full.txt`.
- Errors: `thiserror` in libraries, `anyhow` in the app. Logging with
  `tracing`. No `unwrap()`/`expect()` outside tests except for true invariants
  (with a message).
- DB: sea-orm 2.x entities in `crates/db/src/entity/`, migrations in
  `crates/migration/src/` — never edit a committed migration, add a new one.
- Secrets only in the OS keyring through the `Secrets` trait (never in code,
  SQLite, fixtures or logs).
- **Never drive the user's real desktop** (no computer-use MCP, no real
  pointer/keyboard, no screen capture): the user works on this machine. Live
  UI checks run on the private display of `scripts/isolated-app.sh`.
- **Run every cargo build/test, shot run and app launch through
  `scripts/limited.sh`** (caps threads at 4096 and RAM at 12 GB). A GPUI test
  that leaked threads once exhausted the machine's process table and crashed
  OpenCode and the user's apps. Never leave test binaries or app instances
  running after you finish; kill what you started (by PID, never `pkill -f`
  with broad patterns). **The user runs `target/debug/autosched` himself**:
  never kill an `autosched` process unless its PID is the one your own
  `$STATE_DIR/app.pid` recorded (or a child you spawned) — first check that
  `tr '\0' '\n' < /proc/<pid>/environ | grep DISPLAY` is your private
  display. Prefer `scripts/isolated-app.sh stop`.
- Never touch `.reference/` (read-only vendored docs) and never modify the
  user's real OpenCode DB or config except through the documented installer.
- Keep `cargo clippy --workspace --all-targets -- -D warnings` and
  `cargo fmt --check` clean.

## Engineering principles (enforced in review)

1. **IoC / DI, no global state.** Dependencies (DB connection, clock, HTTP
   clients, config, object store, remote shell, filesystem roots) are passed
   in explicitly — constructor parameters or function arguments, typed by a
   trait when there is more than one implementation (real + fake). No
   `static`/`lazy_static`/`OnceCell` singletons, no GPUI `Global` for app
   services, no `std::env::var` outside the composition root
   (`crates/app/src/main.rs`). The composition root is the only
   place that builds concrete implementations and wires them together.
2. **Clear boundaries.** Each crate/module has one responsibility and a small
   public API; internals stay private (`pub(crate)`). Name the GoF pattern
   when one is genuinely in use (Strategy for scheduling presets / regressors,
   Adapter for Linear/OpenRouter/S3 clients, Repository for DB access,
   Observer for `DataChanged`, Command for UI mutations with undo…) — do not
   introduce patterns for their own sake.
3. **No duplication.** Before writing a type or helper, search the workspace
   (`grep -rn`) for an existing one; reuse or factor it into the right crate
   instead of re-implementing it.
4. **Fail fast, fail loudly.** No defensive fallbacks that hide bugs: no
   `unwrap_or_default()` on data that must exist, no silent `continue` on
   malformed input that should be an error, no "default to something
   plausible" when a value is missing. Propagate errors with context
   (`?`, `thiserror`, `anyhow::Context`). Tolerance is allowed only where the
   spec explicitly asks for it (e.g. skipping invalid JSONL lines with a
   counted warning) — and then it is tested.
5. **No fake UI.** Nothing appears in the UI unless it works: no
   placeholder buttons, no disabled "coming soon" controls, no hard-coded
   status texts ("never synced", "off") standing in for real state, no mock
   data in production views. If a feature is not wired yet, its UI element
   does not exist yet. Empty states are allowed only when they truthfully
   describe real data (e.g. triage is actually empty).
6. **Expand, then contract.** Every task goes through two phases done by two
   different agents.
   - *Expand = build phase* (`autosched-builder`): explore the problem and the
     APIs, make it work end to end, cover the spec's cases with tests. Breadth
     and working code first; do not polish.
   - *Contract = review phase* (`autosched-reviewer`): verify against the
     spec, then **edit the code** to shrink it — delete speculative options,
     unreachable edge cases, defensive fallbacks, dead parameters and
     duplicated helpers; move code to the right boundary; factor it with the
     existing codebase; enforce principles 1–5. Tests must stay green; the
     final diff is the smallest one that meets the spec.

## Commands

```bash
cargo build -p autosched-app                       # build the app
cargo test -p <crate>                              # test one crate (fast loop)
scripts/check.sh                                   # full gate: fmt, clippy, all tests except crates/e2e, plugin tests
scripts/isolated-app.sh start                      # live app (demo data) on a private invisible display
scripts/e2e.sh                                     # end-to-end gate (spec 10): private display + Docker; check.sh skips this package
cargo run -p autosched-app --features test-support --bin autosched-shots -- --out target/shots
cd plugins/work-report && bun test                 # plugin tests
```

First builds of GPUI are slow (several minutes). Use `cargo check` while
iterating and target single crates (`-p`). Use generous shell timeouts
(≥ 15 min) for the first `cargo build`/`cargo test` of `autosched-app`.

## Agent roles (see `.opencode/agents/`)

- `autosched-builder` implements one task from `docs/plan.md`, with tests.
- `autosched-reviewer` verifies a task: runs the gates, drives UI tests,
  renders screenshots and inspects them visually, reports a verdict.
- Tasks report back with the structured **Task report** format defined in the
  `autosched-workflow` skill.
