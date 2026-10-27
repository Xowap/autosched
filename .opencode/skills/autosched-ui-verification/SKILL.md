---
name: autosched-ui-verification
description: How to verify Autosched's GPUI Kit UI — headless UI integration tests by ElementId, rendering screenshots of every scenario to PNG with autosched-shots and inspecting them visually, and driving the live app window with the computer-use MCP. Use for any UI build or UI review task.
---

# Verifying the Autosched UI

Three complementary tools, from fastest to most realistic. Use at least the
first two for any UI change.

## 1. Headless UI integration tests (behavior)

- Location: `crates/app/tests/ui_*.rs`, run with
  `cargo test -p autosched-app --features test-support --test <name>`.
- Read `.opencode/skills/gpui-kit/references/gpui/test.md` and
  `docs/spec/09-testing.md`. The API (`gpui_kit::test::TestWindowExt`):
  `window.render_frame(cx)`, `window.find(id)`, `try_find`, `click(id, cx)`,
  `press("down", cx)`, `input("text", cx)`, `drag_to(from, to, cx)`,
  `within(scope)`; snapshot readers `visible()`, `label()`, `selected()`,
  `bounds()`.
- Element IDs are the ones listed in `docs/spec/08-ui.md` (e.g.
  `("triage-row", "KFF-129")`). Custom divs must opt in with
  `.id(...).test_support()` (before `.track_focus`).
- Test against the production `AppView` built over a seeded in-memory DB
  (helper `autosched_app::testing::open_demo_app(cx)`), and assert the DB
  result too (e.g. a `placement` row exists after assigning).
- Async: leave `update_window`, `cx.run_until_parked()`, or use
  `cx.wait_for(...)` (see the doc) before asserting results of spawned work.

## 2. Screenshots (look)

```bash
cargo run -p autosched-app --features test-support --bin autosched-shots -- --out target/shots
# optional: --only triage,schedule   --theme dark   --scale 2
```

Produces `target/shots/<scenario>-<theme>.png`. **Read every relevant PNG
with the `read` tool** — you can see images. Check, per scenario:

1. Content matches the spec (right columns, badges, empty states, copy).
2. Design guides: hierarchy, alignment to a spacing scale, no clipped or
   overlapping text, sufficient contrast in both themes, consistent density,
   focus/selection states visible, no default-looking placeholder UI.
3. No fake UI (AGENTS.md principle 5): every visible control must work when
   used; no placeholder/disabled "not yet" controls, no hard-coded status
   text, no mock data. Click/press each visible control in UI tests or the
   live app to prove it does something real.
4. Data sanity: numbers plausible (no `NaN`, `inf`, negative hours, raw
   debug output, unformatted dates).

Describe concretely what you see (positions, texts) in your report. If the
renderer fails (no GPU adapter), retry with `WGPU_BACKEND=vulkan`, and on
failure fall back to section 3 and report it.

## 3. Live app (real window, real input)

```bash
cargo build -p autosched-app && (target/debug/autosched --demo &> /tmp/opencode/autosched-live.log &)
```

Then use the `computer-use-linux` MCP through `execute`: call
`get_app_state` first, `list_windows` to find the "Autosched" window,
`screenshot` with the window as target (bounded size), `click` / `type_text`
/ `press_key` / `drag` with coordinates from the screenshot. Close the app
when done (`pkill -f 'autosched --demo'`). Use this for drag & drop feel,
hover states, and anything headless rendering cannot show.
