//! E2E smoke: the harness itself (`docs/spec/10-e2e.md`, E0).
//!
//! This scenario proves the machinery end to end — the real binary on a private
//! display with its own D-Bus session and AT-SPI bus, on a temp database seeded
//! with the demo workspace, with its Linear account pointed at the in-process
//! `FakeLinear` — by navigating **every sidebar page**, opening Settings and
//! quitting cleanly. The scenarios E1–E3 build on it; a failure here is a
//! failure of the harness, not of a feature under test.
//!
//! Everything it asserts is real: the pages are the production views on real
//! data, the clicks go through the accessibility tree of the window, the Linear
//! sync at startup really happened against `FakeLinear`, and the process exits
//! on its own once both of its windows are closed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use autosched_app::jobs::JobId;
use autosched_app::shell::Page;
use autosched_db::repo;
use autosched_e2e::fake::linear::FakeLinear;
use autosched_e2e::prereq;
use autosched_e2e::scenario::Scenario;
use autosched_e2e::ui::UiDriver;

/// How long a step of the scenario may take.
const STEP: Duration = Duration::from_secs(30);

#[test]
fn the_window_shows_every_page_and_quits_cleanly() -> Result<()> {
    prereq::require(&prereq::display_and_accessibility())?;
    prereq::built_binary()?;

    let linear = FakeLinear::start()?;
    let scenario = Scenario::new("smoke")?;
    scenario.seed_demo()?;
    let account = scenario.use_fake_linear(&linear)?;

    let mut app = scenario.launch(&[])?;
    let ui = scenario.ui();

    // 1. The shell is exposed on the private AT-SPI bus, and its status panel
    //    knows the Linear account it was configured with: the app really read
    //    the account row and the test keyring.
    let frame = ui.wait_for("frame", autosched_app::window::TITLE, STEP)?;
    assert!(frame.is_showing(), "the window is not shown: {frame:?}");
    ui.wait_for_name("push button", "the Linear status row", STEP, |name| {
        name.starts_with("Linear · Demo workspace:") && !name.contains("not configured")
    })?;
    scenario.screenshot(&app, 1, "shell", app.window())?;

    // 2. Every destination of the sidebar opens its page: the row is clicked
    //    through its own accessibility action, the page header names the page,
    //    and the page shows the demo data it loaded.
    for (index, page) in Page::ALL.into_iter().enumerate() {
        ui.click("tree item", page.label())?;
        ui.wait_for("heading", page.label(), STEP)?;
        probe(&ui, page)?;
        scenario.screenshot(&app, (index + 2) as u32, page.key(), app.window())?;
    }

    // 3. Settings is a second window of the same application, showing the
    //    Linear section of the account the scenario configured.
    ui.click("push button", "Settings…")?;
    let settings = ui.wait_for("frame", autosched_app::settings::window::TITLE, STEP)?;
    assert!(settings.is_showing(), "Settings is not shown: {settings:?}");
    let section = ui.find("tree item", "Linear")?;
    assert!(
        section.is_selected(),
        "Settings did not open on the Linear section: {section:?}"
    );
    ui.wait_for("push button", "Add Linear account", STEP)?;
    let settings_window = app.window_titled(autosched_app::settings::window::TITLE, STEP)?;
    scenario.screenshot(&app, 7, "settings", settings_window)?;

    // 4. Closing both windows quits the application on its own, with a
    //    successful exit status — no kill, no leftover process.
    app.close_window(settings_window, STEP)?;
    app.close_window(app.window(), STEP)?;
    let status = app.wait_exit(STEP)?;
    assert!(status.success(), "the application exited with {status}");

    // 5. The startup Linear sync ran against the fake: the job is recorded as a
    //    success, the endpoint answered, and the cache holds what it served.
    let lines = app.log_lines("ERROR")?;
    assert!(lines.is_empty(), "the application logged errors: {lines:?}");
    assert!(linear.requests() > 0, "FakeLinear was never asked anything");
    let database = scenario.database()?;
    let run = scenario
        .block_on(repo::jobs::latest(
            &database,
            &JobId::LinearSync {
                account_id: account,
            }
            .key(),
        ))
        .context("reading the sync runs")?
        .expect("the startup sync recorded a run");
    assert_eq!(run.status, "ok", "the startup sync failed: {run:?}");
    assert!(
        !scenario.block_on(repo::issues::list(&database))?.is_empty(),
        "the sync cached no issue"
    );
    Ok(())
}

/// The page shows what only a page that loaded the demo database can show.
///
/// The probes are deliberately loose about formatting and strict about
/// content: the E2E scenarios of spec 10 test the features, this one tests that
/// the page is really there and really loaded.
fn probe(ui: &UiDriver, page: Page) -> Result<()> {
    let found = |role: &str, needle: &str| -> Result<bool> {
        ui.has_containing(role, needle)
            .with_context(|| format!("reading the {} nodes", page.key()))
    };
    let ok = match page {
        // The demo workspace's first triage sequence.
        Page::Triage => found("list item", "FAH-60 ")?,
        Page::Buckets => found("tree item", "Clients")? && found("tree item", "GAZ-100 ")?,
        Page::Schedule => ui.has("list", "Top pick per strategy")? && found("list item", "at +")?,
        // A day of the demo's three weeks of work history.
        Page::Worklog => found("list item", "Oct ·")?,
        // The Activity page lists the run the app just did. The row carries the
        // state in the page's own word (`ok` is *Succeeded* on screen,
        // spec 12 §3: a word beside the dot, never a colour or a status code).
        Page::Activity => found(
            "push button",
            &format!(
                "{} synced",
                autosched_app::views::activity::status_label(repo::jobs::OK)
            ),
        )?,
    };
    if !ok {
        bail!(
            "the {} page shows none of the demo data: {:?}",
            page.key(),
            ui.nodes()?
        );
    }
    Ok(())
}
