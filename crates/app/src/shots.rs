//! Headless GPU screenshots of the real shell (spec 09, "Screenshots for
//! visual review").
//!
//! The binary `src/bin/autosched_shots.rs` only parses arguments; everything
//! that decides *what* is rendered lives here, so the tab tasks extend the
//! scenario list next to the shell they render.
//!
//! A screenshot uses the same `AppView` and the same window options as the live
//! binary, captured through GPUI's offscreen WGPU renderer. The headless test
//! platform fixes its window scale factor at 2.0 and exposes no way to change
//! it (spec 09 asks for scale 1 and 2; a scale-1 window would paint a 1280×800
//! scene into the corner of a 2560×1600 image), so each PNG covers the
//! 1280×800 window at 2560×1600 device pixels.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::{TestEventExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, HeadlessAppContext, MouseButton, Window, point,
};

use crate::app_view::{AppView, MainTab};
use crate::data::RowId;
use crate::services::Services;
use crate::views::buckets::{bucket_row_id, sequence_row_id};
use crate::window;

/// One screenshot: a name, and the function that drives the shell into the
/// state to capture.
#[derive(Clone, Copy, Debug)]
pub struct Scenario {
    name: &'static str,
    drive: fn(&mut Window, &mut App, &Entity<AppView>),
}

impl Scenario {
    /// The scenario's name, as used by `--scenario` and in file names.
    pub fn name(&self) -> &'static str {
        self.name
    }
}

/// Every scenario, in output order.
///
/// T01 renders one scenario per tab while the tab views are empty shells; the
/// tab tasks add the interaction scenarios (`triage-assign-open`,
/// `buckets-drag-over`, …) beside them.
pub fn scenarios() -> &'static [Scenario] {
    static SCENARIOS: &[Scenario] = &[
        Scenario {
            name: "triage",
            drive: |window, cx, app_view| show_tab(MainTab::Triage, window, cx, app_view),
        },
        Scenario {
            name: "buckets",
            drive: show_buckets,
        },
        Scenario {
            name: "buckets-drag-over",
            drive: show_buckets_drag_over,
        },
        Scenario {
            name: "buckets-inspector-bucket",
            drive: |window, cx, app_view| {
                show_buckets(window, cx, app_view);
                select_bucket(window, cx, app_view, "Clients");
            },
        },
        Scenario {
            name: "buckets-inspector-sequence",
            drive: |window, cx, app_view| {
                show_buckets(window, cx, app_view);
                select_sequence(window, cx, app_view, "KFF-300");
            },
        },
        Scenario {
            name: "schedule",
            drive: |window, cx, app_view| show_tab(MainTab::Schedule, window, cx, app_view),
        },
    ];
    SCENARIOS
}

/// Show `tab` and settle the layout.
///
/// The second frame draws a layout the first frame only produced, so the
/// capture never contains a half-measured bar.
fn show_tab(tab: MainTab, window: &mut Window, cx: &mut App, app_view: &Entity<AppView>) {
    app_view.update(cx, |view, cx| view.select_tab(tab, cx));
    window.render_frame(cx);
    window.render_frame(cx);
}

/// The Work buckets tab. [`run`] waits for the rows before it drives a
/// scenario, so the row ids are there to point a drag at.
fn show_buckets(window: &mut Window, cx: &mut App, app_view: &Entity<AppView>) {
    app_view.update(cx, |view, cx| view.select_tab(MainTab::Buckets, cx));
    // The window is reused by every scenario and theme, so a scenario starts
    // from a resting state: the tree with nothing selected.
    let buckets = app_view.read(cx).buckets_view().clone();
    buckets.update(cx, |view, cx| view.select(None, window, cx));
    window.render_frame(cx);
    window.render_frame(cx);
}

/// Select a bucket row, by name.
fn select_bucket(window: &mut Window, cx: &mut App, app_view: &Entity<AppView>, name: &str) {
    let buckets = app_view.read(cx).buckets_view().clone();
    let id = buckets.read(cx).model().and_then(|model| {
        model
            .buckets()
            .iter()
            .find(|bucket| bucket.name == name)
            .map(|bucket| bucket.id)
    });
    let Some(id) = id else {
        panic!("the demo tree has no bucket called {name}");
    };
    buckets.update(cx, |view, cx| {
        view.select(Some(RowId::Bucket(id)), window, cx)
    });
    window.render_frame(cx);
}

/// Select a sequence row, by the identifier of its root.
fn select_sequence(
    window: &mut Window,
    cx: &mut App,
    app_view: &Entity<AppView>,
    identifier: &str,
) {
    let buckets = app_view.read(cx).buckets_view().clone();
    let root_id = buckets.read(cx).model().and_then(|model| {
        model
            .sequences()
            .find(|sequence| sequence.identifier == identifier)
            .map(|sequence| sequence.root_id.clone())
    });
    let Some(root_id) = root_id else {
        panic!("the demo tree has no sequence rooted at {identifier}");
    };
    buckets.update(cx, |view, cx| {
        view.select(Some(RowId::Sequence(root_id)), window, cx)
    });
    window.render_frame(cx);
}

/// Hold a drag of the first Kerfufoo sequence over the `Clients` bucket, so the
/// capture shows the drop highlight (spec 08 §Work buckets).
fn show_buckets_drag_over(window: &mut Window, cx: &mut App, app_view: &Entity<AppView>) {
    show_buckets(window, cx, app_view);

    let from = window.find(sequence_row_id("KFF-300")).bounds().center();
    let to = window
        .find(bucket_row_id(clients_id(cx, app_view)))
        .bounds()
        .center();

    // The pointer walks to the target in steps, as a real drag does: the drop
    // target is recomputed on every move, and the drag only starts once it has
    // moved far enough.
    window.pointer_down(from, MouseButton::Left, cx);
    for step in 1..=8 {
        let fraction = step as f32 / 8.;
        window.pointer_move(
            point(
                from.x + (to.x - from.x) * fraction,
                from.y + (to.y - from.y) * fraction,
            ),
            Some(MouseButton::Left),
            cx,
        );
    }
    window.render_frame(cx);
}

/// The demo bucket called `Clients`.
fn clients_id(cx: &mut App, app_view: &Entity<AppView>) -> i32 {
    app_view
        .read(cx)
        .buckets_view()
        .read(cx)
        .model()
        .and_then(|model| {
            model
                .buckets()
                .iter()
                .find(|bucket| bucket.name == "Clients")
                .map(|bucket| bucket.id)
        })
        .expect("the demo tree has a Clients bucket")
}

/// Wait until the tab views loaded their rows.
///
/// The views load through the tokio runtime, which the headless foreground
/// executor does not pump: the executor is pumped here, outside the borrow the
/// drivers run under, and the load has to finish before a scenario can point a
/// drag at a row.
fn wait_for_views(cx: &mut HeadlessAppContext, app_view: &Entity<AppView>, scenario: &str) {
    cx.allow_parking();
    for _ in 0..200 {
        cx.run_until_parked();
        if cx.update(|cx| app_view.read(cx).buckets_view().read(cx).is_loaded()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("scenario {scenario}: the Work buckets view did not load the demo dataset");
}

/// Let go of a drag a scenario left in flight, and forget where it pointed:
/// the next capture starts from a resting state.
fn end_drag(cx: &mut HeadlessAppContext, handle: AnyWindowHandle, app_view: &Entity<AppView>) {
    let _ = cx.update_window(handle, |_, window, cx| {
        cx.stop_active_drag(window);
        let buckets = app_view.read(cx).buckets_view().clone();
        buckets.update(cx, |view, cx| view.clear_drop_target(cx));
    });
}

/// What to render.
pub struct Options {
    /// Directory the PNGs are written to.
    pub out: PathBuf,
    /// Scenario names to render; empty means every scenario.
    pub scenarios: Vec<String>,
    /// Themes to render, in output order.
    pub themes: Vec<ThemeMode>,
}

/// Render every selected scenario in every selected theme, printing one line
/// per file.
///
/// The services come from the caller (the `autosched-shots` binary, which is
/// its own composition root and seeds the demo dataset), exactly as the live
/// binary receives them.
pub fn run(services: Services, options: &Options) -> Result<()> {
    let selected = select_scenarios(&options.scenarios)?;

    std::fs::create_dir_all(&options.out)
        .with_context(|| format!("cannot create {}", options.out.display()))?;

    let mut cx = headless_context();

    let (handle, app_view) = cx
        .update(|cx| {
            gpui_kit::open_window(window::options(), cx, |window, cx| {
                window.set_window_title(window::TITLE);
                cx.new(|cx| AppView::new(services.clone(), window, cx))
            })
        })
        .context("cannot open the headless window")?;

    for theme in &options.themes {
        cx.update(|cx| Theme::change(*theme, None, cx));

        for scenario in &selected {
            wait_for_views(&mut cx, &app_view, scenario.name());
            cx.update_window(handle, |_, window, cx| {
                (scenario.drive)(window, cx, &app_view);
                window.render_frame(cx);
            })
            .with_context(|| format!("cannot drive scenario {}", scenario.name()))?;

            let image = cx
                .capture_screenshot(handle)
                .context("the headless renderer produced no image")?;
            end_drag(&mut cx, handle, &app_view);
            let (width, height) = image.dimensions();
            let path = options
                .out
                .join(format!("{}-{}.png", scenario.name(), theme_name(*theme)));
            image
                .save(&path)
                .with_context(|| format!("cannot write {}", path.display()))?;

            println!("{} ({width}×{height})", display_path(&path));
        }
    }

    Ok(())
}

/// Resolve requested scenario names, failing on a typo instead of silently
/// rendering something else.
fn select_scenarios(requested: &[String]) -> Result<Vec<&'static Scenario>> {
    let all = scenarios();
    if requested.is_empty() {
        return Ok(all.iter().collect());
    }

    let mut selected = Vec::with_capacity(requested.len());
    for name in requested {
        match all.iter().find(|scenario| scenario.name == name) {
            Some(scenario) => selected.push(scenario),
            None => bail!(
                "unknown scenario {name:?}; available: {}",
                all.iter()
                    .map(Scenario::name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
    Ok(selected)
}

/// A headless context with real text shaping and the offscreen WGPU renderer.
fn headless_context() -> HeadlessAppContext {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(gpui_kit::assets::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(gpui_kit::init);
    cx
}

fn theme_name(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::Light => "light",
        ThemeMode::Dark => "dark",
    }
}

/// Print a path relative to the current directory when it is below it.
fn display_path(path: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(cwd).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| path.to_path_buf())
        .display()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scenario_has_a_name() {
        for scenario in scenarios() {
            assert!(!scenario.name().is_empty());
        }
    }

    #[test]
    fn requested_scenarios_are_resolved_by_name() {
        let selected = select_scenarios(&["schedule".to_owned(), "triage".to_owned()])
            .expect("known scenarios");
        let names: Vec<_> = selected.iter().map(|scenario| scenario.name()).collect();
        assert_eq!(names, ["schedule", "triage"]);
    }

    #[test]
    fn an_unknown_scenario_is_an_error_that_lists_the_known_ones() {
        let error = select_scenarios(&["nope".to_owned()]).expect_err("unknown scenario");
        let message = error.to_string();
        assert!(message.contains("nope"), "message was {message:?}");
        assert!(message.contains("triage"), "message was {message:?}");
    }

    #[test]
    fn the_default_selection_is_every_scenario() {
        assert_eq!(
            select_scenarios(&[]).expect("all scenarios").len(),
            scenarios().len()
        );
    }
}
