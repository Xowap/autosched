# Autosched — agent instructions

Autosched is a single-user Rust desktop app (GPUI Kit) that suggests what to
work on next from Linear tickets. **The specs in `docs/spec/` are the source
of truth** — read `docs/spec/00-overview.md` first, then the spec(s) of the
area you touch. The task board is `docs/plan.md`.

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
- Errors: `thiserror` in libraries, `anyhow` in the app/CLI. Logging with
  `tracing`. No `unwrap()`/`expect()` outside tests except for true invariants
  (with a message).
- DB: sea-orm 2.x entities in `crates/db/src/entity/`, migrations in
  `crates/migration/src/` — never edit a committed migration, add a new one.
- Secrets only via env vars / config (never in code, fixtures or logs).
- Never touch `.reference/` (read-only vendored docs) and never modify the
  user's real OpenCode DB or config except through the documented installer.
- Keep `cargo clippy --workspace --all-targets -- -D warnings` and
  `cargo fmt --check` clean.

## Commands

```bash
cargo build -p autosched-app                       # build the app
cargo test -p <crate>                              # test one crate (fast loop)
scripts/check.sh                                   # full gate: fmt, clippy, tests, plugin tests
cargo run -p autosched-app -- --demo               # live app on seeded demo data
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
