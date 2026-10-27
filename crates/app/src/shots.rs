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
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use autosched_core::sequence;
use autosched_core::worklog::WorkInterval;
use autosched_db::repo;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, HeadlessAppContext, Window};

use crate::app_view::{AppView, MainTab};
use crate::data::Dataset;
use crate::demo;
use crate::services::Services;
use crate::views::schedule::{LOADING_ID, TUNE_ID, WORKING_NOW_ID};
use crate::views::triage::{ASSIGN_BUCKET_ID, EMPTY_ID, row_id};
use crate::window;

/// One screenshot: the tab it shows, what it needs staged, and what it does to
/// that tab before the capture.
#[derive(Clone, Copy, Debug)]
pub struct Scenario {
    name: &'static str,
    /// The tab the shot is about. The run shows it before waiting for `ready`,
    /// so `drive` only acts on what is already on screen.
    tab: MainTab,
    /// Writes the dataset the shot needs, and returns how to undo it: the
    /// scenarios of a run share one demo database, so a shot that stages data
    /// puts it back for the ones that follow.
    setup: Option<fn(&Services) -> Undo>,
    /// Whether the tab already shows what `drive` acts on. Leaving this `None`
    /// means it is ready as soon as it is shown.
    ready: Option<fn(&mut Window, &mut App) -> bool>,
    /// What the scenario does to the tab, once it is ready.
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

/// A scenario whose shot is its tab exactly as it opens needs no interaction.
fn nothing(_: &mut Window, _: &mut App, _: &Entity<AppView>) {}

/// Every scenario, in output order.
///
/// T01 renders one scenario per tab while the tab views are empty shells; the
/// tab tasks add the interaction scenarios of their own tab beside them.
pub fn scenarios() -> &'static [Scenario] {
    static SCENARIOS: &[Scenario] = &[
        Scenario {
            name: "triage",
            tab: MainTab::Triage,
            setup: None,
            ready: Some(triage_loaded),
            drive: nothing,
        },
        Scenario {
            name: "triage-assign-open",
            tab: MainTab::Triage,
            setup: None,
            ready: Some(triage_loaded),
            drive: |window, cx, _| {
                window.click(ASSIGN_BUCKET_ID, cx);
            },
        },
        // A sequence with sub-issues and a hard deadline, selected in the
        // details pane (spec 08: the flattened sequence, the `Hard` badge).
        Scenario {
            name: "triage-nested",
            tab: MainTab::Triage,
            setup: Some(unplace_food_home),
            ready: Some(triage_loaded),
            drive: |window, cx, _| {
                window.click(row_id(NESTED_TRIAGE), cx);
            },
        },
        Scenario {
            name: "buckets",
            tab: MainTab::Buckets,
            setup: None,
            ready: None,
            drive: nothing,
        },
        Scenario {
            name: "schedule",
            tab: MainTab::Schedule,
            setup: None,
            ready: Some(schedule_loaded),
            drive: nothing,
        },
        Scenario {
            name: "schedule-explain",
            tab: MainTab::Schedule,
            setup: None,
            ready: Some(schedule_loaded),
            drive: |window, cx, _| {
                window.click(("suggestion", EXPLAINED_RANK), cx);
            },
        },
        Scenario {
            name: "schedule-tune",
            tab: MainTab::Schedule,
            setup: None,
            ready: Some(schedule_loaded),
            drive: |window, cx, _| {
                window.click(TUNE_ID, cx);
            },
        },
        Scenario {
            name: "schedule-working-now",
            tab: MainTab::Schedule,
            setup: Some(work_just_ended),
            ready: Some(|window, _| window.try_find(WORKING_NOW_ID).is_some()),
            drive: nothing,
        },
        // Everything placed: the tab's empty state (spec 09).
        Scenario {
            name: "empty-triage",
            tab: MainTab::Triage,
            setup: Some(place_every_sequence),
            ready: Some(|window, _| window.try_find(EMPTY_ID).is_some()),
            drive: nothing,
        },
    ];
    SCENARIOS
}

/// The first row of the demo triage set (`docs/spec/09` §Demo dataset), which
/// the `triage` scenarios select to show a filled details pane.
const FIRST_TRIAGE: &str = "FAH-60";

/// The sequence `triage-nested` puts back in triage: three levels deep, with a
/// hard deadline (`docs/spec/09` §Demo dataset).
const NESTED_TRIAGE: &str = "FAH-50";

/// Whether the Triage tab shows its rows. Every scenario's window opens after
/// its setup ran, so the first load already carries the rows it drives.
fn triage_loaded(window: &mut Window, _: &mut App) -> bool {
    window.try_find(row_id(FIRST_TRIAGE)).is_some()
}

/// The rank of the suggestion `schedule-explain` opens.
///
/// On the demo dataset this is the sequence with the hard deadline, so the
/// explanation shows the deadline math next to the weight breakdown.
const EXPLAINED_RANK: usize = 7;

/// Whether the Scheduling tab shows its suggestion list.
fn schedule_loaded(window: &mut Window, _: &mut App) -> bool {
    window.try_find(LOADING_ID).is_none() && window.try_find(("suggestion", 1usize)).is_some()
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

// ----- staged datasets ----------------------------------------------------

/// The placements of the demo database, as `(issue, bucket, position)`.
type Placements = Vec<(String, Option<i32>, f64)>;

/// Put `FAH-50` back in triage, so a scenario can show a nested sequence with
/// a hard deadline (the demo dataset places it in `Clients / Food@Home`).
fn unplace_food_home(services: &Services) -> Undo {
    let previous = placements_snapshot(services).expect("the shot cannot read the placements");
    let db = services.database().clone();
    let root = demo::issue_id(NESTED_TRIAGE);
    blocking(services, async move {
        repo::placements::remove(&db, &root).await?;
        Ok::<_, anyhow::Error>(())
    })
    .expect("FAH-50 is back in triage");

    restore_placements(previous)
}

/// Put every triage sequence in the root of the tree, so triage is empty.
fn place_every_sequence(services: &Services) -> Undo {
    let previous = placements_snapshot(services).expect("the shot cannot read the placements");
    let db = services.database().clone();
    let config = services.config().clone();
    let now = services.now();
    blocking(services, async move {
        let dataset = Dataset::load(&db, &config).await?;
        for sequence in sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded) {
            repo::placements::append(&db, &sequence.root_id, None, now).await?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .expect("every sequence is placed");

    restore_placements(previous)
}

/// Add a work interval that ended three minutes before the demo "now", so the
/// "Working now" banner of spec 08 has real history to describe.
fn work_just_ended(services: &Services) -> Undo {
    let previous = stored_intervals(services).expect("the shot cannot read the work history");
    let now = services.now();
    let mut staged = previous.clone();
    staged.push(WorkInterval {
        ticket: "GAZ-103".to_owned(),
        start: now - Duration::from_secs(45 * 60),
        end: now - Duration::from_secs(3 * 60),
        session_id: "ses-shots".to_owned(),
        machine: "laptop".to_owned(),
    });
    store_intervals(services, staged).expect("the shot cannot stage the work history");

    Box::new(move |services: &Services| {
        store_intervals(services, previous).expect("the shot cannot restore the work history");
    })
}

/// The undo of a [`placements_snapshot`], restoring it exactly.
fn restore_placements(previous: Placements) -> Undo {
    Box::new(move |services: &Services| {
        let db = services.database().clone();
        let now = services.now();
        blocking(services, async move {
            for placement in repo::placements::list(&db).await? {
                repo::placements::remove(&db, &placement.issue_id).await?;
            }
            for (issue_id, bucket_id, position) in previous {
                repo::placements::place(&db, &issue_id, bucket_id, position, now).await?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .expect("the shot cannot restore the placements");
    })
}

/// The placements the demo database holds.
fn placements_snapshot(services: &Services) -> Result<Placements> {
    let db = services.database().clone();
    blocking(services, async move {
        Ok::<_, anyhow::Error>(
            repo::placements::list(&db)
                .await?
                .into_iter()
                .map(|placement| (placement.issue_id, placement.bucket_id, placement.position))
                .collect(),
        )
    })
}

/// The work intervals the demo database holds.
fn stored_intervals(services: &Services) -> Result<Vec<WorkInterval>> {
    let db = services.database().clone();
    blocking(services, async move {
        let intervals = repo::worklog::intervals(&db).await?;
        Ok::<_, anyhow::Error>(intervals)
    })
}

/// Replace the work intervals of the demo database.
fn store_intervals(services: &Services, intervals: Vec<WorkInterval>) -> Result<()> {
    let db = services.database().clone();
    let now = services.now();
    blocking(services, async move {
        repo::worklog::replace_intervals(&db, &intervals, now).await?;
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

// ----- rendering ----------------------------------------------------------

/// How long a scenario waits for the view it drives.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a scenario waits for a surface it opened to finish animating.
const SETTLE_MOTION: Duration = Duration::from_millis(300);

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
///
/// Each scenario gets its own window over its own database state: a scenario
/// that needs something the demo dataset does not have prepares it first and
/// puts it back afterwards, so no scenario ever captures what another one left
/// behind — and the shell's views, which keep their selection, scroll position
/// and controls alive, start clean every time.
pub fn run(services: Services, options: &Options) -> Result<()> {
    let selected = select_scenarios(&options.scenarios)?;

    std::fs::create_dir_all(&options.out)
        .with_context(|| format!("cannot create {}", options.out.display()))?;

    let mut cx = headless_context();

    for scenario in &selected {
        let undo = scenario.setup.map(|setup| setup(&services));

        let (handle, app_view) = cx
            .update(|cx| {
                gpui_kit::open_window(window::options(), cx, |window, cx| {
                    window.set_window_title(window::TITLE);
                    cx.new(|cx| AppView::new(services.clone(), window, cx))
                })
            })
            .with_context(|| format!("cannot open the window of {}", scenario.name()))?;

        cx.update_window(handle, |_, window, cx| {
            show_tab(scenario.tab, window, cx, &app_view);
        })
        .with_context(|| format!("cannot show the tab of {}", scenario.name()))?;

        // The views load from the database on their own task and this context
        // runs a task only when it is pumped, so a scenario waits for its tab
        // to show what it drives before driving it.
        if let Some(ready) = scenario.ready {
            pump_until(&mut cx, handle, ready, scenario.name())?;
        }

        cx.update_window(handle, |_, window, cx| {
            (scenario.drive)(window, cx, &app_view);
        })
        .with_context(|| format!("cannot drive scenario {}", scenario.name()))?;

        // Past the enter motion of the surface a scenario opened.
        std::thread::sleep(SETTLE_MOTION);
        cx.run_until_parked();

        for theme in &options.themes {
            cx.update(|cx| Theme::change(*theme, None, cx));
            // The window repaints with the theme of the capture, so the image
            // shows the theme it is named after.
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.render_frame(cx);
            })
            .context("cannot repaint the scenario's window")?;

            capture(&mut cx, handle, scenario.name(), *theme, &options.out)?;
        }

        if let Some(undo) = undo {
            undo(&services);
        }
    }

    Ok(())
}

/// Capture `scenario` in `theme` and write it to `out`.
fn capture(
    cx: &mut HeadlessAppContext,
    handle: AnyWindowHandle,
    scenario: &str,
    theme: ThemeMode,
    out: &Path,
) -> Result<()> {
    let image = cx
        .capture_screenshot(handle)
        .context("the headless renderer produced no image")?;
    let (width, height) = image.dimensions();
    let path = out.join(format!("{scenario}-{}.png", theme_name(theme)));
    image
        .save(&path)
        .with_context(|| format!("cannot write {}", path.display()))?;

    println!("{} ({width}×{height})", display_path(&path));
    Ok(())
}

/// Pump the executor and render frames until `ready` accepts the window.
///
/// A scenario that never reaches its state is an error: a screenshot of the
/// wrong state is worse than a failed run.
fn pump_until(
    cx: &mut HeadlessAppContext,
    window: AnyWindowHandle,
    mut ready: impl FnMut(&mut Window, &mut App) -> bool,
    scenario: &str,
) -> Result<()> {
    let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;
    loop {
        cx.run_until_parked();
        let shown = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                ready(window, cx)
            })
            .with_context(|| format!("cannot drive scenario {scenario}"))?;
        if shown {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            bail!("scenario {scenario} did not reach its state within {SETTLE_TIMEOUT:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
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
