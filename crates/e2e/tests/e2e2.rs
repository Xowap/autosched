//! E2E-2: planning the work (`docs/spec/10-e2e.md` §E2E-2).
//!
//! One scenario crosses the three planning pages of spec 08 with the real
//! pieces: the **real** `autosched` window driven through its accessibility
//! tree on a private display, the real Triage, Work buckets and Scheduling
//! pages, the real repositories and SQLite file, and the two faked SaaS
//! endpoints — `FakeLinear` for the Linear API (GraphQL, the `issueUpdate`
//! mutation of spec 02 §Mutations included) and `FakeLlm` for the inference of
//! spec 06.
//!
//! ```text
//! Triage: assign, discard, undo both; Mark done from the team's menu, undo
//!   → Work buckets: a new bucket, weight 0, drag a sequence, reorder a queue
//!   → FakeLinear mutated → Sync now → triage and buckets follow, the
//!     estimation job ran and the new ticket has an estimate (FakeLlm)
//!   → Scheduling: Deadline first, the first suggestion's explanation,
//!     "Locate in buckets", the project tags of a row
//!   → the app is closed; the database holds every change
//! ```
//!
//! What the pages are checked against is what a user sees: the names and states
//! of the accessibility nodes (spec 10 §Harness), the coordinates a pointer
//! needs to drag a row, and the text a field holds. The database is read for
//! the facts a screen reader cannot carry — a placement's position, a clash of
//! a discard, a bucket's weight.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use autosched_app::demo;
use autosched_app::jobs::JobId;
use autosched_core::issue::GraphConfig;
use autosched_core::schedule::{StrategyParams, StrategyPreset};
use autosched_db::repo;
use autosched_e2e::app::App;
use autosched_e2e::fake::linear::{FakeLinear, NewIssue};
use autosched_e2e::fake::llm::FakeLlm;
use autosched_e2e::prereq;
use autosched_e2e::scenario::Scenario;
use autosched_e2e::ui::{Node, UiDriver};
use sea_orm::DatabaseConnection;

/// How long one UI step may take.
const STEP: Duration = Duration::from_secs(30);

/// How long a background job of the app may take (a sync, then the estimation
/// of the issues it changed).
const JOB: Duration = Duration::from_secs(300);

/// How long a write the UI already applied may take to reach the database.
const WRITE: Duration = Duration::from_secs(30);

/// How long the **Undo** offers of spec 08 live: eight seconds, after which a
/// change simply stands.
const UNDO_WINDOW: Duration = Duration::from_secs(10);

/// The ticket the scenario adds to the Linear workspace (step 3): it is the
/// one whose estimate the estimation job has to produce.
const ADDED: &str = "LOG-33";

/// The name of the bucket the scenario creates, and the field text that renames
/// it (spec 08 §Work buckets: **New bucket** creates "New bucket").
const NEW_BUCKET: &str = "New bucket";
const RENAMED: &str = "Roadmap";

/// How long the picker's palette takes to re-filter on the keystrokes just
/// typed: it reports the change on the effect cycle after them, and Enter
/// before that confirms the row that was highlighted before.
const FILTER_SETTLE: Duration = Duration::from_millis(400);

/// How long the Scheduling page takes to recompute its list after a parameter
/// change (spec 08: a 200 ms debounce, then a load).
const RECOMPUTE_SETTLE: Duration = Duration::from_millis(700);

#[test]
fn planning_the_work_through_the_pages() -> Result<()> {
    prereq::require(&prereq::display_and_accessibility())?;
    prereq::built_binary()?;

    // ---------------------------------------------------------------- world
    let linear = FakeLinear::start()?;
    let llm = FakeLlm::start()?;
    let scenario = Scenario::new("e2e2")?;
    scenario.seed_demo()?;
    let account = scenario.use_fake_linear(&linear)?;
    scenario.use_fake_llm(&llm)?;

    let sync_job = JobId::LinearSync {
        account_id: account,
    }
    .key();
    let before = scenario.latest_run(scenario.db_path(), &sync_job)?;

    let mut app = scenario.launch(&[])?;
    let ui = scenario.ui();
    let window = app.window();
    let frame = ui.wait_for("frame", autosched_app::window::TITLE, STEP)?;
    assert!(frame.is_showing(), "the window is not shown: {frame:?}");

    // The startup sync ran against the fake before the scenario reads a page:
    // the demo workspace the fake serves is what the pages then show, and the
    // status panel says so.
    scenario.wait_for_run(scenario.db_path(), &sync_job, Some(before), JOB)?;
    ui.wait_for_name("push button", "the Linear status row", STEP, |name| {
        name.starts_with("Linear · Demo workspace:") && !name.contains("not configured")
    })?;
    scenario.screenshot(&app, 1, "shell", window)?;

    // ------------------------------------------------------------- 1. triage
    ui.click("tree item", "Triage")?;
    ui.wait_for("heading", "Triage", STEP)?;
    let rows = triage_rows(&ui)?;
    assert!(
        rows.len() >= 8,
        "the demo workspace waits in triage: {rows:?}"
    );
    scenario.screenshot(&app, 2, "triage", window)?;

    // A row announces the Linear project of its ticket (spec 08 §Triage): the
    // tag is a node of the row, so the list is usable without reading pixels.
    let projects = rows_with_projects(&scenario, &rows)?;
    assert!(
        projects.len() >= 2,
        "the demo's triage tickets carry projects: {rows:?}"
    );
    for (row, project) in &projects {
        ui.inside_one(("list item", row), "label", &format!("Project {project}"))
            .with_context(|| format!("the row of {row} does not announce its project"))?;
    }

    // The first sequence is assigned to a bucket through the picker, which is
    // searched with the keyboard (spec 08 §Triage).
    let first = identifier(&rows[0]).to_owned();
    let primagaz = bucket(&scenario, "Primagaz")?;
    ui.click("list item", &rows[0])?;
    press(&app, &ui, "push button", "Assign to bucket…")?;
    ui.wait_for("entry", "Find a bucket…", STEP)?;
    app.type_text(window, "primagaz")?;
    // The palette re-filters on the effect cycle after the keystrokes: Enter
    // before that confirms the unfiltered first row.
    std::thread::sleep(FILTER_SETTLE);
    app.press_keys(window, &["Return"])?;

    let placed = wait_for_placement(&scenario, &first)?;
    assert_eq!(
        placed,
        Some(primagaz),
        "{first} did not land in Clients / Primagaz"
    );
    wait_for_triage(&ui, &first, false, STEP)?;

    // The placement offers the same undo as a discard (spec 08 §Triage, item 2
    // of the user feedback): the ticket is back in triage.
    ui.click("push button", "Undo")?;
    wait_for_no_placement(&scenario, &first)?;
    wait_for_triage(&ui, &first, true, STEP)?;

    // The next ticket needs no search at all: the picker keeps the filter it
    // was used with (spec 08 §Triage, item 1 of the user feedback), so Enter
    // takes the same bucket. Without the filter the highlighted row would be
    // **Root**, and the ticket would land in the implicit root bucket.
    // The ticket that is placed next is the first one after it whose ticket
    // carries a Linear project: the Scheduling page has to have one to show
    // (step 4).
    let rows = triage_rows(&ui)?;
    let mut next = None;
    for row in rows.iter().skip(1) {
        let candidate = identifier(row).to_owned();
        if project_of(&scenario, &candidate)?.is_some() {
            next = Some((row.clone(), candidate));
            break;
        }
    }
    let (row, second) = next.context("no triage ticket after the first has a project")?;
    ui.click("list item", &row)?;
    press(&app, &ui, "push button", "Assign to bucket…")?;
    ui.wait_for("entry", "Find a bucket…", STEP)?;
    std::thread::sleep(FILTER_SETTLE);
    app.press_keys(window, &["Return"])?;
    assert_eq!(
        wait_for_placement(&scenario, &second)?,
        Some(primagaz),
        "{second} did not go into the bucket the kept filter names"
    );
    wait_for_triage(&ui, &second, false, STEP)?;

    // Eight seconds, as a user waits: two offers of **Undo** would be two
    // buttons of one name, and this one is about to be replaced by the next.
    wait_for_no_undo(&ui, UNDO_WINDOW)?;

    // Discarding a sequence takes it away and offers it back (spec 08
    // §Triage): the same affordance, the other command.
    let rows = triage_rows(&ui)?;
    let third = identifier(&rows[1]).to_owned();
    ui.click("list item", &rows[1])?;
    ui.click("push button", "Discard")?;
    wait_for_discard(&scenario, &third, true)?;
    wait_for_triage(&ui, &third, false, STEP)?;
    ui.click("push button", "Undo")?;
    wait_for_discard(&scenario, &third, false)?;
    wait_for_triage(&ui, &third, true, STEP)?;

    // **Mark done** is a Linear write (spec 02 §Mutations). The demo team has
    // three `completed` states, so the command is the menu of spec 08 and the
    // scenario picks one of them: "done" is not one state in every team.
    let before_state = state_of(&scenario, &first)?;
    let row = ui.wait_for_name("list item", "the ticket to mark done", STEP, |name| {
        name.starts_with(&format!("{first} "))
    })?;
    ui.click("list item", &row.name)?;
    ui.wait_for("push button", "Mark done", STEP)?;
    press(&app, &ui, "push button", "Mark done")?;
    ui.wait_for("menu item", "Done", STEP)?;
    ui.click("menu item", "In Production")?;

    wait_for_state(&scenario, &first, "In Production")?;
    assert_eq!(
        linear.state_of(&first)?.0,
        "in-production",
        "FakeLinear never received the issueUpdate"
    );
    wait_for_triage(&ui, &first, false, STEP)?;

    // The write is offered back like the other commands, and it restores the
    // state Linear held before it.
    ui.click("push button", "Undo")?;
    wait_for_state(&scenario, &first, &before_state)?;
    assert_eq!(
        linear.state_of(&first)?.1,
        before_state,
        "FakeLinear still holds the state the undo was meant to take back"
    );
    wait_for_triage(&ui, &first, true, STEP)?;

    // ------------------------------------------------------------ 2. buckets
    ui.click("tree item", "Work buckets")?;
    ui.wait_for("heading", "Work buckets", STEP)?;
    let clients = bucket(&scenario, "Clients")?;
    ui.wait_for("tree item", "Clients", STEP)?;
    // The tree row of a ticket that has one announces its project too.
    let kerfufoo = ui.wait_for_name("tree item", "the KFF-300 row", STEP, |name| {
        name.starts_with("KFF-300 ")
    })?;
    ui.inside_one(("tree item", &kerfufoo.name), "label", "Project Kerfufoo")?;
    scenario.screenshot(&app, 3, "buckets", window)?;

    // **New bucket** creates and selects one, with its name in edit mode
    // (spec 08 §Work buckets): the keyboard renames it.
    ui.click("push button", "New bucket")?;
    ui.wait_for("tree item", NEW_BUCKET, STEP)?;
    press(&app, &ui, "entry", "Bucket name")?;
    app.press_keys(window, &["ctrl+a"])?;
    app.type_text(window, RENAMED)?;
    app.press_keys(window, &["Return"])?;
    let roadmap = wait_for_bucket(&scenario, RENAMED)?;
    ui.wait_for("tree item", RENAMED, STEP)?;

    // Weight 0 kills it (spec 08 §Work buckets). The field is a text node: the
    // scenario clicks it with the pointer and types, as a user does.
    press(&app, &ui, "entry", "Weight")?;
    app.press_keys(window, &["ctrl+a"])?;
    app.type_text(window, "0")?;
    wait_for_weight(&scenario, roadmap, 0)?;
    let row = ui.wait_for("tree item", RENAMED, STEP)?;
    ui.inside_one(("tree item", &row.name), "label", "killed")
        .context("the killed bucket does not say so on its row")?;
    ui.inside_one(("tree item", &row.name), "label", "weight 0")
        .context("the row does not carry the weight the bucket has")?;
    scenario.screenshot(&app, 4, "bucket-killed", window)?;

    // A sequence is dragged into another bucket (spec 08 §Work buckets): the
    // pointer presses on the row and releases inside the target.
    let source = ui.wait_for_name("tree item", "the REMY-5 row", STEP, |name| {
        name.starts_with("REMY-5 ")
    })?;
    let target = ui.find("tree item", "Clients")?;
    drag_onto(&app, &source, &target, 0.5)?;
    assert_eq!(
        wait_for_placement(&scenario, "REMY-5")?,
        Some(clients),
        "the dropped sequence did not land in Clients"
    );
    assert_eq!(
        wait_for_placement(&scenario, "REMY-20")?,
        None,
        "REMY-20 is placed before the scenario placed it"
    );

    // A second one, so the queue order *inside* the bucket is what the next
    // drag changes (spec 08: "Queue order").
    let source = ui.wait_for_name("tree item", "the REMY-20 row", STEP, |name| {
        name.starts_with("REMY-20 ")
    })?;
    let target = ui.find("tree item", "Clients")?;
    drag_onto(&app, &source, &target, 0.5)?;
    assert_eq!(
        wait_for_placement(&scenario, "REMY-20")?,
        Some(clients),
        "the second sequence did not land in Clients"
    );
    assert_eq!(
        placements_in(&scenario, clients)?,
        vec![demo::issue_id("REMY-5"), demo::issue_id("REMY-20")],
        "a drop inside a bucket appended the sequence"
    );
    // The move is visible: the tree draws the sequence inside the bucket it
    // was dropped in, before the bucket that follows Clients.
    wait_for_tree_order(&ui, "Clients", "REMY-5", "Internal", STEP)?;
    wait_for_tree_order(&ui, "REMY-5", "REMY-20", "Internal", STEP)?;

    // Reordering inside the bucket: dropping on the upper quarter of the row
    // above inserts before it (spec 08 §Work buckets).
    let source = ui.wait_for_name("tree item", "the REMY-20 row", STEP, |name| {
        name.starts_with("REMY-20 ")
    })?;
    let above = ui.wait_for_name("tree item", "the REMY-5 row", STEP, |name| {
        name.starts_with("REMY-5 ")
    })?;
    drag_onto(&app, &source, &above, 0.1)?;
    assert_eq!(
        placements_in(&scenario, clients)?,
        vec![demo::issue_id("REMY-20"), demo::issue_id("REMY-5")],
        "the reordered queue is not the one that was dropped"
    );
    // The queue order is what the tree draws, in the order Scheduling visits
    // it (spec 04 §Inputs, spec 08 §Work buckets).
    wait_for_tree_order(&ui, "REMY-20", "REMY-5", "Internal", STEP)?;
    scenario.screenshot(&app, 5, "bucket-moved", window)?;

    // -------------------------------- 3. a changed workspace reaches the pages
    // The workspace changes the way somebody working in Linear would: a ticket
    // closes, a triage ticket closes, a new one appears.
    ui.click("tree item", "Triage")?;
    ui.wait_for("heading", "Triage", STEP)?;
    let rows = triage_rows(&ui)?;
    let closed = identifier(rows.last().context("triage is empty")?).to_owned();
    linear.close(&closed)?;
    linear.close("REMY-5")?;
    linear.add(NewIssue::new(ADDED, "Suivi : créneau de livraison").priority(1))?;

    // **Sync now** runs the Linear sync, and the issues it changed make the
    // estimation job due (spec 06 §6).
    let syncs = scenario.latest_run(scenario.db_path(), &sync_job)?;
    let estimates = scenario.latest_run(scenario.db_path(), &JobId::Estimates.key())?;
    ui.click("push button", "Sync now")?;
    scenario.wait_for_run(scenario.db_path(), &sync_job, Some(syncs), JOB)?;
    let run = scenario.wait_for_run(
        scenario.db_path(),
        &JobId::Estimates.key(),
        Some(estimates),
        JOB,
    )?;

    // Triage reflects it: the closed ticket is gone, the new one is there with
    // the estimate the estimation job predicted for it (spec 06 §1, §6).
    ui.wait_for("heading", "Triage", STEP)?;
    let added = ui.wait_for_name("list item", "the new ticket", STEP, |name| {
        name.starts_with(&format!("{ADDED} "))
    })?;
    assert!(
        !triages(&ui, &closed)?,
        "{closed} is closed in Linear and still waits in triage"
    );
    let estimate = wait_for_estimate(&scenario, ADDED)?;
    assert!(
        estimate > 0.0,
        "the new ticket has an estimate of {estimate} hours"
    );
    // And the page says so: the estimate of spec 08 is a node of its own on the
    // row, so a reader (and this scenario) can tell that the estimation job
    // reached the ticket the sync just brought in.
    wait_for_estimate_tag(&ui, &added.name, STEP)?;
    assert!(
        llm.messages().iter().any(|message| message.contains(ADDED)),
        "FakeLlm was never asked about {ADDED}: {:?}",
        llm.messages().len()
    );
    scenario.screenshot(&app, 6, "triage-after-sync", window)?;

    // The run is in Activity, with the summary the estimation wrote
    // (spec 12 §3).
    let summary = run.summary().context("the estimation run has no summary")?;
    ui.click("tree item", "Activity")?;
    ui.wait_for("heading", "Activity", STEP)?;
    // The row names its state in the words the page uses (`ok` is *Succeeded*
    // on screen, spec 12 §3: a word beside the dot, never a colour or a status
    // code), so the lookup goes through the page's own label.
    let succeeded = autosched_app::views::activity::status_label(repo::jobs::OK);
    ui.wait_for_name("push button", "the estimation run", STEP, |name| {
        name.starts_with(&format!("Estimates {succeeded} ")) && name.ends_with(&summary)
    })?;
    scenario.screenshot(&app, 7, "activity", window)?;

    // The buckets follow too: the ticket that closed is no longer schedulable,
    // and the tree still holds it (its sequence is placed, it is idle now).
    ui.click("tree item", "Scheduling")?;
    ui.wait_for("heading", "Scheduling", STEP)?;
    assert!(
        !ui.has_containing("list item", "REMY-5")?,
        "a closed ticket is still suggested: {:?}",
        ui.nodes()?
            .into_iter()
            .filter(|node| node.role == "list item")
            .collect::<Vec<_>>()
    );
    ui.click("tree item", "Work buckets")?;
    ui.wait_for("heading", "Work buckets", STEP)?;
    ui.wait_for_name("tree item", "the closed ticket's row", STEP, |name| {
        name.starts_with("REMY-5 ")
    })?;

    // --------------------------------------------------------- 4. scheduling
    ui.click("tree item", "Scheduling")?;
    ui.wait_for("heading", "Scheduling", STEP)?;

    // The strategy control is the preset picker of spec 08: the combo box
    // opens its list, and the keyboard picks "Deadline first" (the second
    // preset of spec 04).
    ui.click("combo box", "Strategy")?;
    app.press_keys(window, &["Down", "Return"])?;
    wait_for_strategy(&scenario, StrategyPreset::DeadlineFirst)?;
    // The setting is written before the list is recomputed (spec 08: the
    // recompute is debounced 200 ms, and the rows arrive with the load). The
    // rows this scenario reads and clicks are the ones of the strategy just
    // chosen.
    std::thread::sleep(RECOMPUTE_SETTLE);

    // The project of a placed ticket is a tag on its suggestion row too.
    let placed_row =
        ui.wait_for_name("list item", "the row of the placed ticket", STEP, |name| {
            name.starts_with(&format!("{second} "))
        })?;
    let project = project_of(&scenario, &second)?
        .with_context(|| format!("{second} has no project to show"))?;
    ui.inside_one(
        ("list item", &placed_row.name),
        "label",
        &format!("Project {project}"),
    )
    .with_context(|| format!("the suggestion row of {second} does not carry its project"))?;

    // Selecting the first suggestion explains it (spec 08 §Scheduling).
    let suggestion = ui.wait_for_first("list item", "a suggestion", STEP, |name| {
        name.contains(" at +")
    })?;
    let ticket = identifier(&suggestion.name).to_owned();
    ui.click("list item", &suggestion.name)?;
    ui.wait_for_name("landmark", "the explanation", STEP, |name| {
        name == format!("Explanation of {ticket}")
    })?;
    scenario.screenshot(&app, 8, "schedule", window)?;

    // **Locate in buckets** switches the page, opens the ancestors of the
    // ticket and selects its row (spec 08 §Scheduling).
    let root = sequence_root(&scenario, &ticket)?;
    ui.click("push button", "Locate in buckets")?;
    ui.wait_for("heading", "Work buckets", STEP)?;
    let located = wait_for_selected_row(&ui, &root, STEP)?;
    assert!(
        located.is_selected(),
        "the located row is not selected: {located:?}"
    );
    scenario.screenshot(&app, 9, "located", window)?;

    // ------------------------------------------------------- 5. close and check
    app.close_window(window, STEP)?;
    let status = app.wait_exit(STEP)?;
    assert!(status.success(), "the application exited with {status}");

    let errors = app.log_lines("ERROR")?;
    assert!(
        errors.is_empty(),
        "the application logged errors: {errors:?}"
    );

    // What the run should have left in the database (spec 10 §E2E-2 step 5).
    let database = scenario.database()?;

    // Placements: the two sequences the drags moved are in Clients, in the
    // order the reordering left them, and the ticket assigned from triage is
    // in Clients / Primagaz.
    assert_eq!(
        placements_in(&scenario, clients)?,
        vec![demo::issue_id("REMY-20"), demo::issue_id("REMY-5")],
        "clients' queue is not the one the scenario built"
    );
    let placement = scenario
        .block_on(repo::placements::list(&database))?
        .into_iter()
        .find(|placement| placement.issue_id == demo::issue_id(&second))
        .with_context(|| format!("{second} was never placed"))?;
    assert_eq!(
        placement.bucket_id,
        Some(primagaz),
        "{second} is in another bucket"
    );

    // Discards: the discarded sequence was taken back, so the demo's two are
    // the only ones left.
    let discards = scenario.block_on(repo::discards::list(&database))?;
    assert_eq!(discards.len(), 2, "the undo did not clear the discard");
    assert!(
        !discards
            .iter()
            .any(|discard| discard.issue_id == demo::issue_id(&third)),
        "the restored sequence is still discarded"
    );

    // Buckets: the created one holds its name, its weight and the last place
    // among the root's children.
    let buckets = scenario.block_on(repo::buckets::list(&database))?;
    let created = buckets
        .iter()
        .find(|bucket| bucket.id == roadmap)
        .context("the created bucket is gone")?;
    assert_eq!(created.name, RENAMED);
    assert_eq!(created.weight, 0, "the weight was not saved");
    assert_eq!(created.parent_id, None, "the bucket is not a root bucket");
    assert!(
        buckets
            .iter()
            .filter(|bucket| bucket.parent_id.is_none())
            .all(|bucket| bucket.id == created.id || bucket.position < created.position),
        "the created bucket is not the last of the root's children: {buckets:?}"
    );

    // Issue states: the closed ticket is completed, the added one waits in
    // triage, and the ticket that was marked done holds what the undo put back.
    let closed_row = issue(&scenario, &closed)?;
    assert_eq!(
        closed_row.state_type, "completed",
        "{closed} was closed in Linear"
    );
    assert!(
        issue(&scenario, ADDED)?.state_type == "unstarted",
        "the added ticket is not open"
    );
    assert_eq!(
        state_of(&scenario, &first)?,
        before_state,
        "the state the undo restored is not the one Linear held"
    );

    // Estimates: the estimation job predicted an estimate for the new ticket,
    // with the method the run reported (spec 06 §5).
    let stored = scenario
        .block_on(repo::estimates::get_estimate(
            &database,
            &demo::issue_id(ADDED),
        ))?
        .with_context(|| format!("{ADDED} has no estimate"))?;
    assert!(
        stored.hours > 0.0,
        "{ADDED} was estimated at {} h",
        stored.hours
    );
    assert!(
        !stored.method.is_empty(),
        "the estimate names no method: {stored:?}"
    );
    Ok(())
}

// ------------------------------------------------------------------ helpers

/// The rows of the Triage list, in the order the page draws them: the
/// accessible names of its list items.
fn triage_rows(ui: &UiDriver) -> Result<Vec<String>> {
    let rows: Vec<String> = ui
        .nodes()?
        .into_iter()
        .filter(|node| node.role == "list item")
        .map(|node| node.name)
        .collect();
    if rows.is_empty() {
        bail!("the Triage page lists no sequence");
    }
    Ok(rows)
}

/// The identifier a row's accessible name starts with (`KFF-310 L'export…`).
fn identifier(row: &str) -> &str {
    row.split_whitespace().next().unwrap_or(row)
}

/// Whether the Triage list holds the sequence `identifier`: the rows name their
/// ticket first (spec 08), so a prefix with the space never matches a longer
/// identifier (`KFF-31` is not `KFF-310`).
fn triages(ui: &UiDriver, identifier: &str) -> Result<bool> {
    let prefix = format!("{identifier} ");
    Ok(ui
        .nodes()?
        .iter()
        .any(|node| node.role == "list item" && node.name.starts_with(&prefix)))
}

/// Wait until the Triage list holds the sequence `identifier` (`true`) or no
/// longer does (`false`).
fn wait_for_triage(
    ui: &UiDriver,
    identifier: &str,
    present: bool,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if triages(ui, identifier)? == present {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "the Triage list {} hold {identifier} within {timeout:?}: {:?}",
                if present { "never" } else { "still does" },
                ui.nodes()?
                    .into_iter()
                    .filter(|node| node.role == "list item")
                    .map(|node| node.name)
                    .collect::<Vec<_>>()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The triage rows whose ticket has a Linear project, with that project: what
/// a row has to announce (spec 08 §Triage, spec 13).
fn rows_with_projects(scenario: &Scenario, rows: &[String]) -> Result<Vec<(String, String)>> {
    let database = scenario.database()?;
    let mut found = Vec::new();
    for row in rows {
        let issue = scenario
            .block_on(repo::issues::get_by_identifier(&database, identifier(row)))?
            .with_context(|| format!("{row} names no cached issue"))?;
        if let Some(project) = issue.project_name.filter(|name| !name.is_empty()) {
            found.push((row.clone(), project));
        }
    }
    Ok(found)
}

/// Wait until no **Undo** is offered any more: the one of a command that has
/// been used is gone with its toast, and the eight seconds of spec 08 have to
/// pass before the next command has the name to itself.
fn wait_for_no_undo(ui: &UiDriver, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let undo = ui
            .nodes()?
            .into_iter()
            .filter(|node| node.role == "push button" && node.name == "Undo")
            .count();
        if undo == 0 {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("{undo} undo offers are still on screen after {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Drag `source` onto `target`, releasing at `fraction` of the target's height
/// (0.5 = inside it, 0.1 = the upper quarter, which inserts before its row).
fn drag_onto(app: &App, source: &Node, target: &Node, fraction: f64) -> Result<()> {
    let from = source.centre()?;
    let to = target
        .bounds
        .with_context(|| {
            format!(
                "the {} named {:?} is not on screen",
                target.role, target.name
            )
        })?
        .at_height(fraction);
    app.drag(from, to)
        .with_context(|| format!("dragging {:?} onto {:?}", source.name, target.name))
}

/// Click a control the accessibility tree says *where* but offers no `click`
/// action for, and answer its node.
///
/// Two of the controls the scenario uses are like this: a popover trigger (the
/// "Assign to bucket…" picker and the "Mark done" menu of spec 08 are opened
/// from a mouse event, so the kit registers no `AccessibleAction::Click` for
/// them) and a text field, which never carries one. What GPUI itself does for
/// an AT-SPI click is a mouse down and up at the node's own centre
/// (`Window::handle_a11y_action`), which is exactly this — the tree still says
/// where the control is, and the pointer reaches it.
fn press(app: &App, ui: &UiDriver, role: &str, name: &str) -> Result<Node> {
    let node = ui.find(role, name)?;
    let (x, y) = node.centre()?;
    app.click_at(x, y)
        .with_context(|| format!("clicking the {role} named {name:?}"))?;
    Ok(node)
}

/// Wait until the tree draws `sequence` between `before` and `after`: what a
/// drop inside a bucket does, and what a queue order is (spec 08 §Work
/// buckets: the children of a bucket are drawn in `position` order).
///
/// The rows are a flat list of `tree item`s, so "inside" is read off the row
/// order: between the bucket's own row and the row that follows the bucket.
fn wait_for_tree_order(
    ui: &UiDriver,
    before: &str,
    sequence: &str,
    after: &str,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let rows: Vec<String> = ui
            .nodes()?
            .into_iter()
            .filter(|node| node.role == "tree item")
            .map(|node| node.name)
            .collect();
        let position = |needle: &str| {
            rows.iter()
                .position(|row| row == needle || row.starts_with(&format!("{needle} ")))
        };
        match (position(before), position(sequence), position(after)) {
            (Some(first), Some(middle), Some(last)) if first < middle && middle < last => {
                return Ok(());
            }
            (None, _, _) | (_, None, _) | (_, _, None) if Instant::now() >= deadline => {
                bail!("the tree lost one of {before}, {sequence}, {after}: {rows:?}")
            }
            _ if Instant::now() >= deadline => {
                bail!("the tree does not draw {sequence} inside {before}: {rows:?}")
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Wait until the row of `row` announces the estimate of its ticket: the
/// estimation job's answer, on the ticket the sync brought in (spec 06 §6).
fn wait_for_estimate_tag(ui: &UiDriver, row: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let found = ui.inside(("list item", row), "label", |name| {
            name.starts_with("estimate ")
        })?;
        match found.len() {
            1 => return Ok(()),
            count if Instant::now() >= deadline => {
                bail!("the row of {row} announces {count} estimates")
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Wait until a tree row named `<identifier> …` is selected, and answer it.
fn wait_for_selected_row(ui: &UiDriver, identifier: &str, timeout: Duration) -> Result<Node> {
    let deadline = Instant::now() + timeout;
    loop {
        let found = ui.nodes()?.into_iter().find(|node| {
            node.role == "tree item"
                && node.name.starts_with(&format!("{identifier} "))
                && node.is_selected()
        });
        if let Some(node) = found {
            return Ok(node);
        }
        if Instant::now() >= deadline {
            bail!(
                "no row of {identifier} is selected within {timeout:?}: {:?}",
                ui.nodes()?
                    .into_iter()
                    .filter(|node| node.role == "tree item")
                    .collect::<Vec<_>>()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Poll the database until `check` answers, or fail naming what was waited for.
fn wait_until<T>(
    scenario: &Scenario,
    what: &str,
    check: impl FnMut(&DatabaseConnection) -> Result<Option<T>>,
) -> Result<T> {
    scenario.wait_for(scenario.db_path(), what, WRITE, check)
}

/// Wait until the sequence `identifier` is placed, and answer the bucket it is
/// in (`None` = the implicit root).
fn wait_for_placement(scenario: &Scenario, identifier: &str) -> Result<Option<i32>> {
    let issue_id = demo::issue_id(identifier);
    wait_until(
        scenario,
        &format!("the placement of {identifier}"),
        |database| {
            Ok(scenario
                .block_on(repo::placements::list(database))?
                .into_iter()
                .find(|placement| placement.issue_id == issue_id)
                .map(|placement| placement.bucket_id))
        },
    )
}

/// Wait until the sequence `identifier` is in no bucket any more.
fn wait_for_no_placement(scenario: &Scenario, identifier: &str) -> Result<()> {
    let issue_id = demo::issue_id(identifier);
    wait_until(
        scenario,
        &format!("the placement of {identifier} to go away"),
        |database| {
            Ok(scenario
                .block_on(repo::placements::list(database))?
                .into_iter()
                .all(|placement| placement.issue_id != issue_id)
                .then_some(()))
        },
    )
}

/// The placements inside `bucket`, in queue order (spec 04 §Placement order).
fn placements_in(scenario: &Scenario, bucket: i32) -> Result<Vec<String>> {
    let database = scenario.database()?;
    Ok(scenario
        .block_on(repo::placements::in_bucket(&database, Some(bucket)))?
        .into_iter()
        .map(|placement| placement.issue_id)
        .collect())
}

/// Wait until `identifier` has a discard row (`true`) or none (`false`).
fn wait_for_discard(scenario: &Scenario, identifier: &str, want: bool) -> Result<()> {
    let issue_id = demo::issue_id(identifier);
    wait_until(
        scenario,
        &format!("the discard of {identifier} to be {want}"),
        |database| {
            let discarded = scenario
                .block_on(repo::discards::list(database))?
                .into_iter()
                .any(|discard| discard.issue_id == issue_id);
            Ok((discarded == want).then_some(()))
        },
    )
}

/// The id of the bucket named `name`.
fn bucket(scenario: &Scenario, name: &str) -> Result<i32> {
    let database = scenario.database()?;
    Ok(scenario
        .block_on(repo::buckets::list(&database))?
        .into_iter()
        .find(|bucket| bucket.name == name)
        .with_context(|| format!("no bucket is named {name:?}"))?
        .id)
}

/// Wait until a bucket named `name` exists, and answer its id: the write of a
/// command lands after the row is on screen.
fn wait_for_bucket(scenario: &Scenario, name: &str) -> Result<i32> {
    wait_until(scenario, &format!("the bucket {name:?}"), |database| {
        Ok(scenario
            .block_on(repo::buckets::list(database))?
            .into_iter()
            .find(|bucket| bucket.name == name)
            .map(|bucket| bucket.id))
    })
}

/// Wait until the bucket `id` has weight `weight`.
fn wait_for_weight(scenario: &Scenario, id: i32, weight: i32) -> Result<()> {
    wait_until(
        scenario,
        &format!("the weight {weight} of bucket {id}"),
        |database| {
            Ok(scenario
                .block_on(repo::buckets::list(database))?
                .into_iter()
                .find(|bucket| bucket.id == id)
                .filter(|bucket| bucket.weight == weight)
                .map(|_| ()))
        },
    )
}

/// The `state_name` of the cached issue `identifier`.
fn state_of(scenario: &Scenario, identifier: &str) -> Result<String> {
    Ok(issue(scenario, identifier)?.state_name)
}

/// Wait until the cached issue `identifier` is in the state Linear shows as
/// `name`: the pages reload on the mutation's answer (spec 02 §Mutations).
fn wait_for_state(scenario: &Scenario, identifier: &str, name: &str) -> Result<()> {
    let issue_id = demo::issue_id(identifier);
    wait_until(
        scenario,
        &format!("{identifier} to be in {name:?}"),
        |database| {
            Ok(scenario
                .block_on(repo::issues::get(database, &issue_id))?
                .filter(|issue| issue.state_name == name)
                .map(|_| ()))
        },
    )
}

/// The cached issue `identifier`.
fn issue(scenario: &Scenario, identifier: &str) -> Result<autosched_db::row::IssueRow> {
    let database = scenario.database()?;
    scenario
        .block_on(repo::issues::get_by_identifier(&database, identifier))?
        .with_context(|| format!("no cached issue is {identifier}"))
}

/// The Linear project of the cached issue `identifier`, when it has one.
fn project_of(scenario: &Scenario, identifier: &str) -> Result<Option<String>> {
    Ok(issue(scenario, identifier)?
        .project_name
        .filter(|name| !name.is_empty()))
}

/// The root of the work sequence `identifier` is in (spec 03 §Root of an
/// issue): the ticket whose row the bucket tree shows for it.
fn sequence_root(scenario: &Scenario, identifier: &str) -> Result<String> {
    let database = scenario.database()?;
    let issue = issue(scenario, identifier)?;
    let graph = scenario.block_on(repo::issues::load_issue_graph(
        &database,
        &GraphConfig::default(),
    ))?;
    let root = autosched_core::sequence::root_of(&graph, &issue.id)
        .with_context(|| format!("{identifier} is in no work sequence"))?;
    graph
        .node(&root)
        .map(|node| node.identifier.clone())
        .with_context(|| format!("the root of {identifier} is not in the graph"))
}

/// Wait until the new ticket has an estimate, and answer the hours it predicts
/// (spec 06 §5).
fn wait_for_estimate(scenario: &Scenario, identifier: &str) -> Result<f64> {
    let issue_id = demo::issue_id(identifier);
    wait_until(
        scenario,
        &format!("the estimate of {identifier}"),
        |database| {
            Ok(scenario
                .block_on(repo::estimates::get_estimate(database, &issue_id))?
                .map(|estimate| estimate.hours))
        },
    )
}

/// Wait until `setting["schedule.params"]` are the preset's (spec 08, spec 12
/// §2: the strategy a page opens on is what it wrote).
fn wait_for_strategy(scenario: &Scenario, preset: StrategyPreset) -> Result<()> {
    let wanted = preset.params();
    wait_until(scenario, &format!("the {preset:?} strategy"), |database| {
        Ok(scenario
            .block_on(repo::settings::get::<StrategyParams>(
                database,
                "schedule.params",
            ))?
            .filter(|params| *params == wanted)
            .map(|_| ()))
    })
}
