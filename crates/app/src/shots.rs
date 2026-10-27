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

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use autosched_core::worklog::WorkInterval;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, HeadlessAppContext, Window};

use crate::app_view::{AppView, MainTab};
use crate::services::{DataChanged, Services};
use crate::views::schedule::{TUNE_ID, TUNE_PANEL_ID};
use crate::window;

/// One screenshot: a name, an optional database setup, and the function that
/// drives the shell into the state to capture.
#[derive(Clone, Copy, Debug)]
pub struct Scenario {
    name: &'static str,
    /// Writes the dataset the shot needs, and returns how to undo it: the
    /// scenarios of a run share one demo database, so a shot that stages data
    /// puts it back for the ones that follow.
    setup: Option<fn(&Services) -> Undo>,
    drive: fn(&mut Window, &mut App, &Entity<AppView>),
}

/// Undoes the [`Scenario::setup`] it came from.
type Undo = Box<dyn FnOnce(&Services)>;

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
            setup: None,
            drive: |window, cx, app_view| show_tab(MainTab::Triage, window, cx, app_view),
        },
        Scenario {
            name: "buckets",
            setup: None,
            drive: |window, cx, app_view| show_tab(MainTab::Buckets, window, cx, app_view),
        },
        Scenario {
            name: "schedule-explain",
            setup: None,
            drive: show_schedule_explanation,
        },
        Scenario {
            name: "schedule",
            setup: None,
            drive: show_schedule,
        },
        Scenario {
            name: "schedule-tune",
            setup: None,
            drive: show_schedule_tune,
        },
        Scenario {
            name: "schedule-working-now",
            setup: Some(work_just_ended),
            drive: show_schedule,
        },
    ];
    SCENARIOS
}

/// The rank of the suggestion `schedule-explain` opens.
///
/// On the demo dataset this is the sequence with the hard deadline, so the
/// explanation shows the deadline math next to the weight breakdown.
const EXPLAINED_RANK: usize = 7;

/// Show the Scheduling tab as a user leaves it — nothing selected, the Tune
/// panel closed — whatever the scenarios before it did with either.
///
/// The tab is one retained view shared by every scenario of a run, so its
/// controls keep the state the previous shot left them in.
fn show_schedule(window: &mut Window, cx: &mut App, app_view: &Entity<AppView>) {
    show_tab(MainTab::Schedule, window, cx, app_view);
    if window.find(TUNE_PANEL_ID).visible() {
        window.click(TUNE_ID, cx);
    }
    window.press("escape", cx);
    window.render_frame(cx);
    window.render_frame(cx);
}

/// Show the Scheduling tab with the explanation of one suggestion open.
fn show_schedule_explanation(window: &mut Window, cx: &mut App, app_view: &Entity<AppView>) {
    show_schedule(window, cx, app_view);
    window.click(("suggestion", EXPLAINED_RANK), cx);
    window.render_frame(cx);
    window.render_frame(cx);
}

/// Show the Scheduling tab with every tunable parameter revealed.
fn show_schedule_tune(window: &mut Window, cx: &mut App, app_view: &Entity<AppView>) {
    show_schedule(window, cx, app_view);
    window.click(TUNE_ID, cx);
    window.render_frame(cx);
    window.render_frame(cx);
}

/// Add a work interval that ended three minutes before the demo "now", so the
/// "Working now" banner of spec 08 has real history to describe.
fn work_just_ended(services: &Services) -> Undo {
    let previous = stored_intervals(services).expect("the shot cannot read the work history");
    let now = services.now();
    let mut staged = previous.clone();
    staged.push(autosched_core::worklog::WorkInterval {
        ticket: "GAZ-103".to_owned(),
        start: now - Duration::from_secs(45 * 60),
        end: now - Duration::from_secs(3 * 60),
        session_id: "ses-shots".to_owned(),
        machine: "laptop".to_owned(),
    });
    store_intervals(services, staged).expect("the shot cannot stage the work history");
    services.notify(DataChanged::Work);

    Box::new(move |services: &Services| {
        store_intervals(services, previous).expect("the shot cannot restore the work history");
        services.notify(DataChanged::Work);
    })
}

/// The work intervals the demo database holds.
fn stored_intervals(services: &Services) -> Result<Vec<WorkInterval>> {
    let db = services.database().clone();
    blocking(services, async move {
        let intervals = autosched_db::repo::worklog::intervals(&db).await?;
        Ok::<_, anyhow::Error>(intervals)
    })
}

/// Replace the work intervals of the demo database.
fn store_intervals(services: &Services, intervals: Vec<WorkInterval>) -> Result<()> {
    let db = services.database().clone();
    let now = services.now();
    blocking(services, async move {
        autosched_db::repo::worklog::replace_intervals(&db, &intervals, now).await?;
        Ok::<_, anyhow::Error>(())
    })
}

/// Run the database work of a scenario setup and wait for its result.
fn blocking<T: Send + 'static>(
    services: &Services,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    futures::executor::block_on(services.spawn(work)).context("a scenario setup task stopped")?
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

    // The views load their data asynchronously, and they load it on the app's
    // own tokio runtime — a real thread the deterministic test clock cannot
    // wait for. Settle before capturing so no PNG shows a half-loaded scene.
    settle(&mut cx, handle)?;

    for theme in &options.themes {
        cx.update(|cx| Theme::change(*theme, None, cx));

        for scenario in &selected {
            let undo = scenario.setup.map(|setup| setup(&services));
            if undo.is_some() {
                // The staged data reaches the views through their own
                // asynchronous loads; let it arrive before driving the shot.
                settle(&mut cx, handle)?;
            }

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
                .join(format!("{}-{}.png", scenario.name(), theme_name(*theme)));
            image
                .save(&path)
                .with_context(|| format!("cannot write {}", path.display()))?;

            println!("{} ({width}×{height})", display_path(&path));

            if let Some(undo) = undo {
                undo(&services);
                settle(&mut cx, handle)?;
            }
        }
    }

    Ok(())
}

/// Let the views' asynchronous loads arrive before anything is captured.
///
/// The database work runs on the app's own tokio runtime — a real thread the
/// deterministic test clock cannot wait for — so this pumps the scheduler and
/// renders a frame until the budget runs out.
fn settle(cx: &mut HeadlessAppContext, handle: AnyWindowHandle) -> Result<()> {
    let deadline = Instant::now() + SETTLE_BUDGET;
    while Instant::now() < deadline {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .context("the headless window closed while settling")?;
        std::thread::sleep(SETTLE_STEP);
    }
    Ok(())
}

/// How long `settle` gives the loads of the views.
const SETTLE_BUDGET: Duration = Duration::from_millis(1_500);

/// How long one settle step waits, in real time.
const SETTLE_STEP: Duration = Duration::from_millis(20);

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
