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
//! it, so each PNG covers the 1280×800 window at 2560×1600 device pixels.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{App, AppContext as _, Entity, HeadlessAppContext, Window};

use crate::app_view::{AppView, MainTab};
use crate::clock;
use crate::services::Services;
use crate::window;

/// Logical size of the captured window (spec 09: 1280×800).
pub const WINDOW_SIZE: (f32, f32) = (window::DEFAULT_WIDTH, window::DEFAULT_HEIGHT);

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
            drive: |window, cx, app_view| show_tab(MainTab::Buckets, window, cx, app_view),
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

/// What to render.
pub struct Options {
    /// Directory the PNGs are written to.
    pub out: PathBuf,
    /// Scenario names to render; empty means every scenario.
    pub scenarios: Vec<String>,
    /// Themes to render; empty means light and dark.
    pub themes: Vec<ThemeMode>,
}

/// Render every selected scenario in every selected theme, printing one line
/// per file.
pub fn run(options: &Options) -> Result<()> {
    let selected = select_scenarios(&options.scenarios)?;
    let themes = if options.themes.is_empty() {
        vec![ThemeMode::Light, ThemeMode::Dark]
    } else {
        options.themes.clone()
    };

    std::fs::create_dir_all(&options.out)
        .with_context(|| format!("cannot create {}", options.out.display()))?;

    let services = Services::without_database(clock::clock_from_env()?)?;
    let mut cx = headless_context();
    cx.update(|cx| cx.set_global(services));

    let (handle, app_view) = cx
        .update(|cx| {
            gpui_kit::open_window(
                window::options_with_size(WINDOW_SIZE.0, WINDOW_SIZE.1),
                cx,
                |window, cx| {
                    window.set_window_title(window::TITLE);
                    cx.new(|cx| AppView::new(window, cx))
                },
            )
        })
        .context("cannot open the headless window")?;

    for theme in themes {
        cx.update(|cx| Theme::change(theme, None, cx));

        for scenario in &selected {
            cx.update_window(handle, |_, window, cx| {
                (scenario.drive)(window, cx, &app_view);
            })
            .with_context(|| format!("cannot drive scenario {}", scenario.name()))?;

            let image = cx
                .capture_screenshot(handle)
                .context("the headless renderer produced no image")?;
            let (width, height) = image.dimensions();
            let path = options
                .out
                .join(format!("{}-{}.png", scenario.name(), theme_name(theme)));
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
