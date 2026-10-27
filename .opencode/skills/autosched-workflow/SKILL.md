---
name: autosched-workflow
description: MANDATORY for every Autosched builder or reviewer task. Defines how to pick up a task from docs/plan.md, the definition of done, how to self-verify, and the exact Task report / Review report format to return to the orchestrator.
---

# Autosched task workflow

You are a worker in an orchestrated team. An orchestrator gave you **one
task** (an ID like `T07` from `docs/plan.md`). Work only on that task's scope.

## 0. Move into your worktree (when your prompt names one)

If your prompt says "Your worktree is <dir>", your **very first action** is a
lone `execute` call: `return await tools.opencode.session_move({ directory: "<dir>" });`
Do nothing else in that call. From the next tool call on, your working
directory is the worktree; verify with `pwd && git branch --show-current`.
Never edit files in `/home/remys/offworld-nexus/autosched` (main checkout).

## 1. Orient (keep it short)

1. Read `AGENTS.md`, the task entry in `docs/plan.md`, and every spec section
   the task cites (`docs/spec/NN-*.md`). The spec wins over your intuition.
2. Look at the code that exists (`git status`, `git log --oneline -15`, the
   crate(s) you touch). Reuse existing types; do not duplicate.
3. For UI tasks load the skills `gpui-kit`, `gpui-kit-design-guides`,
   `autosched-ui-verification`. For DB tasks load `autosched-rust-patterns`.

## 2. Implement (builders = the *expand* phase)

You are the expand phase: explore the problem and the real APIs, get it
working end to end, cover every spec case with tests. Favour breadth and
working code; a reviewer will contract (trim, factor, re-architect) after
you. Still respect the non-negotiables of `AGENTS.md` §Engineering
principles from the start: dependencies injected (no global state, no env
reads outside the composition root), fail fast (no hiding errors behind
defaults), reuse existing types (grep before you write).

- Small vertical steps; compile often with `cargo check -p <crate>`.
- Write the tests the spec requires **as you go**, not at the end.
- When an external API is uncertain (GPUI Kit, sea-orm 2, object_store,
  OpenCode plugin API): grep `.reference/gpui-kit`, `~/.cargo/registry/src/*/<crate>-<ver>/`
  (sources of every downloaded crate), or `node_modules/@opencode/*` type
  definitions. Do not invent APIs. If a crate version's API differs from the
  spec's snippet, follow the real API and mention it in your report.
- Stay inside your scope. If you need a change in another crate's public API,
  make the minimal additive change and list it under "Cross-crate changes".
- If you are blocked (missing system lib, contradiction in spec, failing
  build you cannot fix after 3 focused attempts), stop and report `BLOCKED`
  with the exact error — do not hack around the spec.

## 3. Definition of done

- [ ] All acceptance criteria of the task are met.
- [ ] `cargo fmt --all` applied; `cargo clippy -p <crates> --all-targets -- -D warnings` clean.
- [ ] `cargo test -p <crates>` green (paste the summary line).
- [ ] No `todo!()`/`unimplemented!()` left in the task's scope.
- [ ] If the task is covered by an e2e scenario (docs/spec/10-e2e.md), `scripts/e2e.sh` (or the relevant test) passes.
- [ ] UI tasks: screenshots regenerated and you looked at them yourself (read the PNGs).
- [ ] Work committed: `git add -A && git commit -m "<TASK-ID>: <summary>"`
      (plain git; never push; never rewrite history).

## 4. Task report (your final message — exactly this structure)

```
## Task report — <TASK-ID>
Status: DONE | PARTIAL | BLOCKED
Commit: <hash or none>
### What was built
- bullets, with file paths
### Verification
- commands run + result summary lines (tests passed/failed counts)
- screenshots produced (paths) if UI
### Deviations from spec
- none | bullets with justification
### Cross-crate changes
- none | bullets
### Open issues / follow-ups
- none | bullets
```

## 5. Review = the *contract* phase (reviewer agents)

1. Verify the task against its acceptance criteria and specs (gates, diff,
   behaviour probes, UI tests + screenshots for UI tasks).
2. Contract by editing the code (see `AGENTS.md` principles 1–5):
   - **DI / IoC**: hunt globals (`static`, `OnceCell`, `lazy_static`, GPUI
     `Global` holding services, `std::env::var` outside `crates/app/src/main.rs`),
     hidden constructors of concrete dependencies inside libraries.
   - **Boundaries**: logic in the right crate (pure logic → `core`), minimal
     `pub` API, module docs naming the GoF patterns really in use.
   - **Duplication**: `grep -rn` the workspace for every new type/helper;
     merge duplicates (e.g. two `Deadline` types) into one place.
   - **Fail fast**: remove defensive fallbacks, silent skips and plausible
     defaults that the spec does not require; errors propagate with context.
   - **No fake UI**: delete placeholder/disabled-dead controls, hard-coded
     status texts, mock data in views — UI exists only when it works.
   - **Trim**: speculative options, unreachable branches, dead params, tests
     of scaffolding.
   Re-run the gates; commit `<TASK-ID> contract: <summary>`.
3. Report. `CHANGES_REQUESTED` only for what is too big for a contraction.

## 6. Review report (exactly this structure)

```
## Review report — <TASK-ID>
Verdict: APPROVE | CHANGES_REQUESTED
### Gates
- fmt / clippy / tests: results
### Acceptance criteria
- [x]/[ ] each criterion from the plan, with evidence
### Contraction performed
- commit hash; bullets: what was deleted / merged / moved / re-injected (with files)
- net diff size of the task before → after (`git diff --shortstat`)
### Architecture
- boundaries & public API; GoF patterns identified; DI check (any global state left?)
### Visual review (UI tasks)
- per screenshot: what is shown, what deviates from spec/design guides
### Required changes (ordered by severity)
1. file:line — problem — expected
### Nice to have
- …
```
