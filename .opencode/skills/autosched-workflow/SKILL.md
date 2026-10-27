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

## 2. Implement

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

## 5. Review report (reviewer agents — exactly this structure)

```
## Review report — <TASK-ID>
Verdict: APPROVE | CHANGES_REQUESTED
### Gates
- fmt / clippy / tests: results
### Acceptance criteria
- [x]/[ ] each criterion from the plan, with evidence
### Visual review (UI tasks)
- per screenshot: what is shown, what deviates from spec/design guides
### Required changes (ordered by severity)
1. file:line — problem — expected
### Nice to have
- …
```
