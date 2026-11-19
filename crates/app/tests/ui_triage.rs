//! UI integration tests for the Triage tab (`docs/spec/09-testing.md` §UI
//! integration tests, `docs/spec/08-ui.md` §Triage).
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_triage
//! ```
//!
//! Every test drives the production `AppView` in a headless window over the
//! seeded demo database, and checks both what the tab shows and what it wrote.

// The composition root of these tests (`autosched_app::testing`) exists only
// with the feature, so the file compiles to nothing without it.
#![cfg(feature = "test-support")]

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use autosched_app::app_view::{APP_VIEW_ID, AppView};
use autosched_app::data::Dataset;
use autosched_app::demo;
use autosched_app::issue_state::{MARK_DONE_ID, undo_button_id as undo_state};
use autosched_app::jobs::{FakeBackup, FakeJobClients, JobClients};
use autosched_app::services::{DataChanged, Services};
use autosched_app::shell::Page;
use autosched_app::testing::{demo_services_with, open_app, open_demo_app};
use autosched_app::views::buckets::sequence_row_id;
use autosched_app::views::triage::LOCATE_IN_BUCKETS_ID;
use autosched_app::views::triage::{
    LIST_ID, TRIAGE_VIEW_ID, estimate_id, restore_id, row_id, undo_button_id, undo_place_button_id,
};
use autosched_core::sequence;
use autosched_db::repo;
use autosched_db::row::EstimateRow;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, ElementId, Entity, TestAppContext, Window};

/// How long a test waits for the runtime and the tab to catch up.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The element id of the list row of `identifier` (spec 08).
fn row(identifier: &str) -> ElementId {
    row_id(identifier)
}

/// The element id of the "Undo" button of a discarded sequence.
fn undo(identifier: &str) -> ElementId {
    undo_button_id(identifier)
}

/// The element id of the "Restore" button of a discarded sequence.
fn restore(identifier: &str) -> ElementId {
    restore_id(identifier)
}

/// The identifiers of the demo triage set, in the order of `docs/spec/03`.
fn triage_identifiers(services: &Services) -> Vec<String> {
    let settings = services.settings();
    let database = services.database().clone();
    let now = services.now();
    let receiver = services.spawn(async move {
        let dataset = Dataset::load(&database, &settings, now).await?;
        let sequences = sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded);
        Ok::<Vec<String>, anyhow::Error>(
            sequences
                .iter()
                .map(|seq| {
                    dataset
                        .graph
                        .node(&seq.root_id)
                        .expect("a triage root is cached")
                        .identifier
                        .clone()
                })
                .collect(),
        )
    });

    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the demo dataset loads")
}

/// The id of the bucket called `name`.
fn bucket_id(services: &Services, name: &str) -> i32 {
    let database = services.database().clone();
    let name = name.to_owned();
    let receiver = services.spawn(async move {
        Ok::<i32, anyhow::Error>(
            repo::buckets::list(&database)
                .await?
                .into_iter()
                .find(|bucket| bucket.name == name)
                .expect("the demo dataset has that bucket")
                .id,
        )
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the bucket list loads")
}

/// Render frames — and let the tokio runtime finish its writes — until the
/// window satisfies `check`.
fn drive_until(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    mut check: impl FnMut(&mut Window, &mut App) -> bool,
) {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        cx.run_until_parked();
        let ready = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                check(window, cx)
            })
            .expect("the test window is open");
        if ready {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the window did not reach the expected state within {TIMEOUT:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Render frames until the triage rows are on screen.
fn open_loaded(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>, Services) {
    let (handle, app_view) = open_demo_app(cx);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    let identifiers = triage_identifiers(&services);
    assert_eq!(identifiers.len(), 8, "the demo dataset leaves 8 in triage");

    drive_until(cx, handle, |window, _| {
        window.try_find(row(&identifiers[0])).is_some()
    });
    (handle, app_view, services)
}

/// Wait for the database to show what the tab already shows.
fn wait_for_db<T>(mut query: impl FnMut() -> T, check: impl Fn(&T) -> bool) -> T {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let value = query();
        if check(&value) {
            return value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the database did not reach the expected state within {TIMEOUT:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Let a toast animation settle.
///
/// GPUI's motion runs off the wall clock, so a test that clicks a freshly
/// pushed notification has to wait it out: mid-slide the button is painted
/// somewhere else than where the layout puts it.
fn settle(cx: &mut TestAppContext, window: AnyWindowHandle) {
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(20));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
        })
        .expect("the test window is open");
    }
}

/// The placed root ids of the database.
fn placements(services: &Services) -> Vec<String> {
    let database = services.database().clone();
    let receiver =
        services.spawn(async move { repo::placements::placed_issue_ids(&database).await });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the placement list loads")
}

/// The discarded root ids of the database.
fn discards(services: &Services) -> Vec<String> {
    let database = services.database().clone();
    let receiver =
        services.spawn(async move { repo::discards::discarded_issue_ids(&database).await });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the discard list loads")
}

#[gpui_kit::test]
fn the_list_shows_the_triage_set(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        for identifier in &identifiers {
            let row = window.find(row(identifier));
            assert!(row.visible(), "{identifier} is on screen");
        }
        assert!(
            window.try_find(row("KFF-320")).is_none(),
            "a discarded sequence is not in triage"
        );
        assert!(
            window.try_find(row("KFF-300")).is_none(),
            "a placed sequence is not in triage"
        );

        assert!(
            window.try_find(TRIAGE_VIEW_ID).is_some(),
            "the tab is on screen"
        );
        assert_eq!(
            window.find(row(&identifiers[0])).selected(),
            Some(true),
            "the first row is selected"
        );
    })
    .expect("window update");
}

/// A list longer than the pane scrolls to its end: every row keeps its own
/// height, so the last one is below the fold and reachable with ↓
/// (spec 08 §Layout & balance, item 6 of the user feedback).
#[gpui_kit::test]
async fn a_long_list_keeps_its_rows_and_scrolls_to_the_last_one(cx: &mut TestAppContext) {
    let (handle, app_view, services) = open_loaded(cx);
    grow_triage(&services, 30).await;

    let identifiers = wait_for_db(|| triage_identifiers(&services), |ids| ids.len() == 38);
    let last = identifiers[identifiers.len() - 1].clone();

    drive_until(cx, handle, |_, cx| {
        app_view.read(cx).triage_view().read(cx).count() == Some(identifiers.len())
    });
    // The list is longer than the pane: the last row is laid out below it,
    // instead of the rows being squeezed into the viewport.
    let (list_bottom, last_top) = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            (
                window.find(LIST_ID).bounds().bottom(),
                window.find(row(&last)).bounds().origin.y,
            )
        })
        .expect("window update");
    assert!(
        last_top >= list_bottom,
        "a list of {} rows does not fit in the pane ({} vs {list_bottom})",
        identifiers.len(),
        last_top
    );

    // ↓ walks the list and keeps the selected row in view: the last row of the
    // list is reachable.
    cx.update_window(handle, |_, window, cx| {
        for _ in 0..identifiers.len() {
            window.press("down", cx);
        }
        window.render_frame(cx);
        assert_eq!(
            window.find(row(&last)).selected(),
            Some(true),
            "the keyboard reaches the last row"
        );
        let last_row = window.find(row(&last)).bounds();
        assert!(last_row.origin.y < list_bottom, "and brings it into view");
        // The whole row, not just its top, and on screen: a list whose last row
        // is cut by the pane or by the window is exactly what the user reported
        // (spec 08 §Layout & balance).
        assert!(
            last_row.bottom() <= window.find(LIST_ID).bounds().bottom() + gpui_kit::px(1.),
            "the last row is fully inside the list ({last_row:?})"
        );
        assert!(
            last_row.bottom() <= window.bounds().bottom(),
            "and the list itself is inside the window ({last_row:?})"
        );
    })
    .expect("window update");
    let (_, scrolled) = cx.update(|cx| app_view.read(cx).triage_view().read(cx).list_scroll());
    assert!(scrolled != 0.0, "the list scrolled by {scrolled}");
}

/// Add `count` tickets to the triage set: mine, open and unplaced, so the list
/// is longer than the pane. Returns their issue ids, in the order they are
/// created.
async fn grow_triage(services: &Services, count: usize) -> Vec<String> {
    let database = services.database().clone();
    let now = services.now();
    let receiver = services.spawn(async move {
        let template = repo::issues::get(&database, &demo::issue_id("REMY-6"))
            .await?
            .expect("the demo ticket");
        let mut rows = Vec::with_capacity(count);
        for index in 0..count {
            let mut row = template.clone();
            row.id = format!("long-list-{index}");
            row.identifier = format!("LONG-{index}");
            row.title = format!("Long list ticket {index}");
            row.parent_id = None;
            row.priority = 0;
            row.due_date = None;
            row.labels_json = "[]".to_owned();
            row.synced_at = now;
            rows.push(row);
        }
        let ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
        repo::issues::upsert_many(&database, &rows).await?;
        Ok::<_, anyhow::Error>(ids)
    });
    let ids = futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the tickets are written");
    services.notify(DataChanged::Issues);
    ids
}

/// The estimation job is what produces the figures the rows show (spec 06 §6),
/// so the tab reloads on `DataChanged::Estimates`: a ticket the job has just
/// estimated cannot keep showing "no estimate" until something else changes
/// (spec 08 §Triage: the estimate of a ticket is shown when it is known).
#[gpui_kit::test]
async fn an_estimate_the_job_produced_reaches_the_row(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    // A ticket of its own sequence that the estimation job has not seen: it
    // waits in triage with no figure on its row.
    let issue_id = grow_triage(&services, 1)
        .await
        .into_iter()
        .next()
        .expect("one ticket is written");
    drive_until(cx, handle, |window, _| {
        window.try_find(row("LONG-0")).is_some() && window.try_find(estimate_id("LONG-0")).is_none()
    });

    // The job's answer, announced the way the runner announces it
    // (`DataChanged::Estimates`, spec 12 §5).
    let database = services.database().clone();
    let created_at = services.now();
    let receiver = services.spawn(async move {
        repo::estimates::upsert_estimate(
            &database,
            &EstimateRow {
                issue_id,
                hours: 6.0,
                p10: 3.0,
                p90: 9.0,
                model_version: "test".to_owned(),
                method: "prior".to_owned(),
                content_hash: String::new(),
                created_at,
            },
        )
        .await
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the estimate is written");
    services.notify(DataChanged::Estimates);

    drive_until(cx, handle, |window, _| {
        window.try_find(estimate_id("LONG-0")).is_some()
    });
}

/// A page the shell does not draw owns no keyboard — the Triage page included.
///
/// Its list takes the keyboard once its rows are there, and it is the page's
/// keyboard owner while the shell draws it; a load that lands after the user
/// moved on must not take the keyboard from the page they are on. It did: the
/// list was focused while not on screen, which leaves the window with *no*
/// focused element at all — the shell's body loses it too — so the next
/// keystroke went nowhere (the race that made the bucket inspector lose the
/// text being typed into it).
#[gpui_kit::test]
fn the_first_load_of_a_page_the_shell_does_not_draw_takes_no_keyboard(cx: &mut TestAppContext) {
    let (handle, app_view) = open_demo_app(cx);

    // The shell opens on Triage, whose first load is on its way; the user is
    // already on the page the settings remembered when that load lands.
    app_view.update(cx, |view, cx| view.select_page(Page::Buckets, cx));
    drive_until(cx, handle, |_, cx| {
        app_view.read(cx).triage_view().read(cx).count().is_some()
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find(APP_VIEW_ID).focused(),
            Some(true),
            "a page the shell does not draw took the keyboard from it"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn the_keyboard_walks_the_list(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        window.press("down", cx);
        assert_eq!(
            window.find(row(&identifiers[1])).selected(),
            Some(true),
            "↓ selects the next row"
        );
        assert_eq!(window.find(row(&identifiers[0])).selected(), Some(false));

        window.press("down", cx);
        window.press("up", cx);
        assert_eq!(
            window.find(row(&identifiers[1])).selected(),
            Some(true),
            "↑ comes back"
        );

        // Clamped at the top: the first row stays selected.
        for _ in 0..3 {
            window.press("up", cx);
        }
        assert_eq!(
            window.find(row(&identifiers[0])).selected(),
            Some(true),
            "↑ at the top keeps the first row"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn assigning_a_row_places_the_sequence(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);
    let first = identifiers[0].clone();
    let expected = triage_identifiers(&services).len();
    let primagaz = bucket_id(&services, "Primagaz");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("a", cx);
    })
    .expect("window update");

    drive_until(cx, handle, |window, _| window.try_find("command").is_some());

    cx.update_window(handle, |_, window, cx| {
        // The picker is a searchable list of bucket paths: type one…
        window.input("primagaz", cx);
    })
    .expect("window update");
    // …let the palette apply the query (it reports the change on the effect
    // cycle after the keystrokes)…
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // …and take the highlighted target.
        window.press("enter", cx);
    })
    .expect("window update");

    // The palette confirms on the next effect cycle, so the tab's answer to it
    // is asserted on the frame after that.
    drive_until(cx, handle, |window, _| {
        window.try_find(row(&first)).is_none()
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("command").is_none(), "the picker is gone");
    })
    .expect("window update");

    let root_id = identifiers_root(&services, &first);
    let placed = wait_for_db(|| placements(&services), |ids| ids.contains(&root_id));
    assert!(placed.contains(&root_id), "the placement was written");

    let bucket = wait_for_db(
        || {
            let database = services.database().clone();
            let root = root_id.clone();
            let receiver = services.spawn(async move { repo::placements::list(&database).await });
            futures::executor::block_on(receiver)
                .expect("the query task runs")
                .expect("the placement list loads")
                .into_iter()
                .find(|placement| placement.issue_id == root)
                .expect("the placement is there")
                .bucket_id
        },
        |bucket_id| bucket_id == &Some(primagaz),
    );
    assert_eq!(bucket, Some(primagaz), "it went into Clients / Primagaz");

    let identifiers_after = triage_identifiers(&services);
    assert_eq!(
        identifiers_after.len(),
        expected - 1,
        "the sequence is out of triage"
    );
}

/// A shell whose Linear account answers from `server`, so a test can watch the
/// one write of the app (`docs/spec/02-linear-sync.md` §Mutations).
fn open_with_linear(
    cx: &mut TestAppContext,
    server: &wiremock::MockServer,
) -> (AnyWindowHandle, Entity<AppView>, Services) {
    let clients: Arc<dyn JobClients> = Arc::new(FakeJobClients::new(
        format!("{}/graphql", server.uri()),
        Arc::new(FakeBackup::new(
            std::path::PathBuf::from("/nonexistent/autosched.db"),
            Arc::new(autosched_core::clock::FixedClock::new(demo::now())),
        )),
    ));
    let services = demo_services_with(clients);
    let (handle, app_view) = open_app(services.clone(), cx);
    let identifiers = triage_identifiers(&services);
    drive_until(cx, handle, |window, _| {
        window.try_find(row(&identifiers[0])).is_some()
    });
    (handle, app_view, services)
}

/// The Linear account's `issueUpdate(stateId)` call, as the mock server saw it.
fn state_updates(server: &wiremock::MockServer) -> Vec<(String, String)> {
    futures::executor::block_on(server.received_requests())
        .unwrap_or_default()
        .iter()
        .filter_map(|request| {
            let body: serde_json::Value = request.body_json().ok()?;
            let query = body["query"].as_str()?;
            if !query.contains("issueUpdate") {
                return None;
            }
            Some((
                body["variables"]["id"].as_str()?.to_owned(),
                body["variables"]["stateId"].as_str()?.to_owned(),
            ))
        })
        .collect()
}

/// **Mark done** writes to Linear, the cache follows Linear's own answer, the
/// ticket leaves Triage and the previous state can be put back
/// (spec 02 §Mutations, item 3 of the user feedback).
#[gpui_kit::test]
fn marking_a_ticket_done_writes_to_linear_and_can_be_undone(cx: &mut TestAppContext) {
    let runtime = autosched_app::runtime::start().expect("a tokio runtime");
    let server = runtime.block_on(wiremock::MockServer::start());
    let identifier = "KFF-310".to_owned();
    let issue_id = demo::issue_id(&identifier);
    let done = demo::state_id("KFF", "done");
    let previous = demo::state_id("KFF", "todo");
    // Linear answers the write with the issue in its new state.
    runtime.block_on(mount_issue_update(&server, &issue_id, &done, &done));
    // The account's viewer, in case the cache has to be filled.
    runtime.block_on(async {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_partial_json(serde_json::json!({ "variables": null })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "viewer": {
                    "id": demo::USER,
                    "name": "Rémy",
                    "organization": {
                        "id": demo::viewer().organization.id,
                        "urlKey": demo::WORKSPACE_URL_KEY
                    }
                }}
            })))
            .mount(&server)
            .await;
    });

    let (handle, _app_view, services) = open_with_linear(cx, &server);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row(&identifier), cx);
        window.render_frame(cx);
        // The team has several completed states, so the command is a menu
        // (spec 08: "a menu of them").
        window.click(MARK_DONE_ID, cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("popup-menu").focused(),
            Some(true),
            "the menu takes the keyboard"
        );
        assert!(
            window
                .within("popup-menu")
                .try_find_by_label("Done")
                .is_some(),
            "the menu names the team's completed states"
        );
        window.within("popup-menu").click(0usize, cx);
        window.render_frame(cx);
    })
    .expect("window update");

    let updates = wait_for_db(|| state_updates(&server), |updates| !updates.is_empty());
    assert_eq!(
        updates,
        vec![(issue_id.clone(), done.clone())],
        "one issueUpdate, to the state the menu named"
    );

    // The cache follows the answer, so the ticket left Triage (it is closed).
    wait_for_db(
        || stored_state(&services, &issue_id),
        |state| state.as_deref() == Some("Done"),
    );
    drive_until(cx, handle, |window, _| {
        window.try_find(row(&identifier)).is_none()
    });

    // The notification offers the previous state back.
    drive_until(cx, handle, |window, _| {
        window
            .try_find(undo_state(&issue_id))
            .is_some_and(|element| element.visible())
    });
    settle(cx, handle);
    cx.update_window(handle, |_, window, cx| {
        window.click(undo_state(&issue_id), cx);
        window.render_frame(cx);
    })
    .expect("window update");

    let updates = wait_for_db(|| state_updates(&server), |updates| updates.len() == 2);
    assert_eq!(
        updates[1],
        (issue_id.clone(), previous),
        "the undo puts the state the ticket was in back"
    );
}

/// The `issue` row of `issue_id`: its state name and id.
fn stored_state(services: &Services, issue_id: &str) -> Option<String> {
    let database = services.database().clone();
    let issue_id = issue_id.to_owned();
    let receiver = services.spawn(async move {
        Ok::<_, anyhow::Error>(
            repo::issues::get(&database, &issue_id)
                .await?
                .map(|issue| issue.state_name),
        )
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the issue loads")
}

/// Mount Linear's answer to the write: the issue in its new state.
async fn mount_issue_update(
    server: &wiremock::MockServer,
    issue_id: &str,
    state_id: &str,
    answer_state: &str,
) {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, ResponseTemplate};

    let issue = serde_json::json!({
        "id": issue_id,
        "identifier": "KFF-310",
        "title": "L'export CSV sort un fichier vide",
        "description": null,
        "url": "https://linear.app/autosched/issue/KFF-310",
        "priority": 3,
        "estimate": null,
        "dueDate": null,
        "sortOrder": 310.0,
        "subIssueSortOrder": null,
        "createdAt": "2026-06-01T08:00:00.000Z",
        "updatedAt": "2026-10-27T10:00:00.000Z",
        "startedAt": null,
        "completedAt": null,
        "canceledAt": null,
        "archivedAt": null,
        "team": { "id": "team-KFF", "key": "KFF" },
        "project": null,
        "state": { "id": answer_state, "name": "Done", "type": "completed" },
        "labels": { "nodes": [] },
        "parent": null,
        "creator": { "id": demo::USER },
        "assignee": { "id": demo::USER },
        "children": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
        "relations": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
        "inverseRelations": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] }
    });

    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(serde_json::json!({
            "variables": { "id": issue_id, "stateId": state_id }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": { "issueUpdate": { "success": true, "issue": issue } }
        })))
        .mount(server)
        .await;
}

/// **Locate in buckets** offers itself for a ticket of a placed sub-sequence
/// and switches to the tree with the row revealed (spec 08, item 7 of the user
/// feedback).
#[gpui_kit::test]
fn locating_a_ticket_of_a_placed_sub_sequence(cx: &mut TestAppContext) {
    let (handle, app_view, services) = open_loaded(cx);
    // A sub-issue of KFF-310 is placed while KFF-310 itself waits in Triage:
    // that is the one case the tree holds a ticket whose own sequence is not
    // placed (spec 03 §Triage set), and what "Locate in buckets" is for.
    let child = demo::issue_id("KFF-311");
    let parent = demo::issue_id("KFF-310");
    let kerfufoo = bucket_id(&services, "Kerfufoo");
    let database = services.database().clone();
    let child_for_write = child.clone();
    let receiver = services.spawn(async move {
        let mut issue = repo::issues::get(&database, &child_for_write)
            .await?
            .expect("the demo has that ticket");
        issue.parent_id = Some(parent);
        repo::issues::upsert(&database, &issue).await?;
        repo::placements::append(&database, &child_for_write, Some(kerfufoo), demo::now()).await?;
        Ok::<_, anyhow::Error>(())
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the sub-issue is placed");

    // The tab reloads on the change and the details pane offers the command.
    services.notify(DataChanged::Buckets);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row("KFF-310"), cx);
    })
    .expect("window update");
    // Both pages read the change on their own task: wait for the tree to know
    // the placement as well as the details pane, or the command would be asked
    // to reveal a row that is not in the tree yet.
    let placed = demo::issue_id("KFF-311");
    drive_until(cx, handle, |window, cx| {
        window.try_find(LOCATE_IN_BUCKETS_ID).is_some()
            && app_view
                .read(cx)
                .buckets_view()
                .read(cx)
                .model()
                .is_some_and(|model| model.sequence(&placed).is_some())
    });
    cx.update_window(handle, |_, window, cx| {
        window.click(LOCATE_IN_BUCKETS_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");

    let _ = app_view;
    // The shell switched to the tree, with the row of the placement selected:
    // the row is named by the identifier of the issue that was placed (spec 08
    // §Work buckets).
    drive_until(cx, handle, |window, _| {
        window
            .try_find(sequence_row_id("KFF-311"))
            .is_some_and(|row| row.selected() == Some(true))
    });
}

/// The "Assign to bucket…" picker keeps the filter it was used with: assigning
/// several tickets to one bucket is one search, not one per ticket
/// (spec 08 §Triage, item 1 of the user feedback).
#[gpui_kit::test]
fn the_picker_keeps_the_filter_for_the_next_ticket(cx: &mut TestAppContext) {
    let (handle, app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);
    let first = identifiers[0].clone();
    let second = identifiers[1].clone();
    let primagaz = bucket_id(&services, "Primagaz");

    // First ticket: open the picker, filter it, take the target.
    assign_with_filter(cx, handle, "primagaz");
    wait_for_db(|| placements(&services), |ids| ids.len() == 10);
    assert!(
        window_has_query(cx, handle, &app_view, "primagaz"),
        "the filter stays in the field"
    );

    // Second ticket: `a` opens the picker on the same filter, so Enter takes
    // the same bucket without typing anything.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("a", cx);
    })
    .expect("window update");
    drive_until(cx, handle, |window, _| window.try_find("command").is_some());
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .expect("window update");

    let placed = wait_for_db(|| placements(&services), |ids| ids.len() == 11);
    assert_eq!(placed.len(), 11, "both tickets are placed");
    let bucket_of = |identifier: &str| {
        let root = identifiers_root(&services, identifier);
        let database = services.database().clone();
        let receiver = services.spawn(async move {
            Ok::<_, anyhow::Error>(
                repo::placements::list(&database)
                    .await?
                    .into_iter()
                    .find(|placement| placement.issue_id == root)
                    .map(|placement| placement.bucket_id),
            )
        });
        futures::executor::block_on(receiver)
            .expect("the query task runs")
            .expect("the placement list loads")
    };
    assert_eq!(bucket_of(&first), Some(Some(primagaz)));
    assert_eq!(
        bucket_of(&second),
        Some(Some(primagaz)),
        "the second ticket went into the bucket the filter still names"
    );
}

/// Open the picker, type `filter` and take the highlighted target.
fn assign_with_filter(cx: &mut TestAppContext, handle: AnyWindowHandle, filter: &str) {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("a", cx);
    })
    .expect("window update");
    drive_until(cx, handle, |window, _| window.try_find("command").is_some());
    cx.update_window(handle, |_, window, cx| window.input(filter, cx))
        .expect("window update");
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .expect("window update");
}

/// The filter the picker's field holds.
fn window_has_query(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    app_view: &Entity<AppView>,
    filter: &str,
) -> bool {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        app_view
            .read(cx)
            .triage_view()
            .read(cx)
            .picker_query(cx)
            .as_ref()
            == filter
    })
    .expect("window update")
}

/// Assigning a ticket offers the same undo as discarding: it takes the
/// placement away and puts the ticket back in Triage (spec 08 §Triage, item 2
/// of the user feedback).
#[gpui_kit::test]
fn assigning_offers_an_undo_that_puts_the_row_back(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);
    let first = identifiers[0].clone();
    let root_id = identifiers_root(&services, &first);

    assign_with_filter(cx, handle, "primagaz");
    wait_for_db(|| placements(&services), |ids| ids.contains(&root_id));
    drive_until(cx, handle, |window, _| {
        window
            .try_find(undo_place_button_id(&root_id))
            .is_some_and(|element| element.visible())
    });
    settle(cx, handle);

    cx.update_window(handle, |_, window, cx| {
        window.click(undo_place_button_id(&root_id), cx);
        window.render_frame(cx);
        assert!(
            window.find(row(&first)).visible(),
            "{first} is back in Triage"
        );
    })
    .expect("window update");

    wait_for_db(|| placements(&services), |ids| !ids.contains(&root_id));
    assert_eq!(
        triage_identifiers(&services).len(),
        8,
        "the sequence is in triage again"
    );
    // The offer goes with the click that used it (the toast slides out over
    // the executor's clock, so the test advances it).
    cx.executor().advance_clock(Duration::from_secs(1));
    drive_until(cx, handle, |window, _| {
        window.try_find(undo_place_button_id(&root_id)).is_none()
    });
}

/// A ticket assigned from triage takes its priority slot in the bucket's
/// queue: an Urgent one lands above a Medium one (spec 04 §Placement order,
/// spec 08 §Triage).
#[gpui_kit::test]
fn assigning_an_urgent_row_places_it_above_a_medium_one(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);
    assert!(
        identifiers.contains(&"FAH-60".to_owned()),
        "the Urgent demo ticket is in triage: {identifiers:?}"
    );
    let someday = bucket_id(&services, "Someday");
    let medium = placement_position(&services, "FAH-61").expect("FAH-61 is placed");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row("FAH-60"), cx);
        window.render_frame(cx);
        window.press("a", cx);
    })
    .expect("window update");
    drive_until(cx, handle, |window, _| window.try_find("command").is_some());

    cx.update_window(handle, |_, window, cx| {
        window.input("someday", cx);
    })
    .expect("window update");
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .expect("window update");
    drive_until(cx, handle, |window, _| {
        window.try_find(row("FAH-60")).is_none()
    });

    let root_id = identifiers_root(&services, "FAH-60");
    let urgent = wait_for_db(|| placement_position(&services, "FAH-60"), Option::is_some)
        .expect("the placement was written");
    assert!(
        urgent < medium,
        "Urgent {urgent} must land above Medium {medium} in Someday"
    );
    let bucket = wait_for_db(
        || {
            let database = services.database().clone();
            let root = root_id.clone();
            let receiver = services.spawn(async move { repo::placements::list(&database).await });
            futures::executor::block_on(receiver)
                .expect("the query task runs")
                .expect("the placement list loads")
                .into_iter()
                .find(|placement| placement.issue_id == root)
                .expect("the placement is there")
                .bucket_id
        },
        |bucket_id| bucket_id == &Some(someday),
    );
    assert_eq!(bucket, Some(someday), "it went into Someday");
}

/// A ticket assigned from triage into a queue whose neighbours leave no `f64`
/// between them renumbers that bucket's children instead of writing a position
/// one of them holds (spec 01 §positions, `Error::NoSpaceBetween`).
#[gpui_kit::test]
fn assigning_where_no_position_is_free_renumbers_the_queue(cx: &mut TestAppContext) {
    let (handle, app_view, services) = open_loaded(cx);
    let someday = bucket_id(&services, "Someday");
    // FAH-61 (Medium) is alone in Someday; put LOG-31 (no priority) one `f64`
    // step above it: no position is left between them.
    let medium = placement_position(&services, "FAH-61").expect("FAH-61 is placed");
    let squeezed = f64::from_bits(medium.to_bits() + 1);
    let log_31 = identifiers_root(&services, "LOG-31");
    let database = services.database().clone();
    let receiver = services.spawn(async move {
        repo::placements::place(&database, &log_31, Some(someday), squeezed, demo::now()).await
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the placement is written");

    // The tab computes the slot of an assignment from the rows it loaded, so it
    // has to see the squeezed queue first.
    cx.update(|cx| app_view.read(cx).services().notify(DataChanged::Buckets));
    drive_until(cx, handle, |window, _| {
        window.try_find(row("LOG-31")).is_none()
    });

    // REMY-6 is Medium: it lands after FAH-61 and before the no-priority row,
    // the very gap that leaves no room.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row("REMY-6"), cx);
        window.render_frame(cx);
        window.press("a", cx);
    })
    .expect("window update");
    drive_until(cx, handle, |window, _| window.try_find("command").is_some());
    cx.update_window(handle, |_, window, cx| {
        window.input("someday", cx);
    })
    .expect("window update");
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .expect("window update");
    drive_until(cx, handle, |window, _| {
        window.try_find(row("REMY-6")).is_none()
    });

    wait_for_db(
        || placement_position(&services, "REMY-6"),
        |position| position.is_some(),
    )
    .expect("the placement was written");
    assert_eq!(
        (
            placement_position(&services, "FAH-61"),
            placement_position(&services, "REMY-6"),
            placement_position(&services, "LOG-31"),
        ),
        (Some(1.0), Some(2.0), Some(3.0)),
        "Someday's queue is renumbered in one index space, the new row in its slot"
    );
}

/// The position of a placement, if the sequence is placed at all.
fn placement_position(services: &Services, identifier: &str) -> Option<f64> {
    let database = services.database().clone();
    let issue_id = autosched_app::demo::issue_id(identifier);
    let receiver = services.spawn(async move {
        Ok::<Option<f64>, anyhow::Error>(
            repo::placements::list(&database)
                .await?
                .into_iter()
                .find(|placement| placement.issue_id == issue_id)
                .map(|placement| placement.position),
        )
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the placement list loads")
}

/// The root issue id of `identifier`.
fn identifiers_root(services: &Services, identifier: &str) -> String {
    let settings = services.settings();
    let database = services.database().clone();
    let now = services.now();
    let identifier = identifier.to_owned();
    let receiver = services.spawn(async move {
        let dataset = Dataset::load(&database, &settings, now).await?;
        Ok::<String, anyhow::Error>(
            dataset
                .graph
                .nodes()
                .find(|node| node.identifier == identifier)
                .expect("the identifier is cached")
                .id
                .clone(),
        )
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the demo dataset loads")
}

#[gpui_kit::test]
fn discarding_offers_an_undo_that_puts_the_row_back(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);
    let first = identifiers[0].clone();
    let root_id = identifiers_root(&services, &first);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("d", cx);
        window.render_frame(cx);

        assert!(
            window.try_find(row(&first)).is_none(),
            "{first} left the list as soon as it was discarded"
        );
        assert!(
            window.try_find(undo(&root_id)).is_some(),
            "the notification offers an undo"
        );
    })
    .expect("window update");

    wait_for_db(|| discards(&services), |ids| ids.contains(&root_id));

    // The toast animates in: click it once it is painted and settled.
    drive_until(cx, handle, |window, _| {
        window
            .try_find(undo(&root_id))
            .is_some_and(|element| element.visible())
    });
    settle(cx, handle);

    cx.update_window(handle, |_, window, cx| {
        window.click(undo(&root_id), cx);
        window.render_frame(cx);

        assert!(
            window.find(row(&first)).visible(),
            "{first} is back in the list"
        );
    })
    .expect("window update");

    wait_for_db(|| discards(&services), |ids| !ids.contains(&root_id));
    assert_eq!(
        triage_identifiers(&services).len(),
        8,
        "the sequence is in triage again"
    );
}

#[gpui_kit::test]
fn a_write_that_cannot_be_persisted_puts_the_row_back(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);
    let first = identifiers[0].clone();

    // A closed pool is the cheapest stand-in for a write that cannot go
    // through; the tab has no way to tell the difference.
    let database = services.database().clone();
    futures::executor::block_on(database.close_by_ref()).expect("the pool closes");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("d", cx);
        window.render_frame(cx);

        assert!(
            window.try_find(row(&first)).is_none(),
            "{first} left the list optimistically"
        );
    })
    .expect("window update");

    // The write failed, so the tab takes its optimistic change back: the list
    // shows where the sequence really is.
    drive_until(cx, handle, |window, _| {
        window.try_find(row(&first)).is_some()
    });
}

#[gpui_kit::test]
fn the_undo_offer_expires_after_eight_seconds(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);
    let first = identifiers[0].clone();
    let root_id = identifiers_root(&services, &first);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("d", cx);
        window.render_frame(cx);
        assert!(window.try_find(undo(&root_id)).is_some());
    })
    .expect("window update");

    wait_for_db(|| discards(&services), |ids| ids.contains(&root_id));

    // Nothing else closes it: the offer is a window of opportunity, and the
    // window closes on its own.
    cx.executor()
        .advance_clock(Duration::from_secs(8) + Duration::from_secs(1));
    drive_until(cx, handle, |window, _| {
        window.try_find(undo(&root_id)).is_none()
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(row(&first)).is_none(),
            "the sequence stays discarded"
        );
    })
    .expect("window update");
    assert!(discards(&services).contains(&root_id));
}

/// Open the production shell on the demo dataset with `FAH-50` put back in
/// triage, so the details pane can show a multi-member sequence.
///
/// The sequence is unplaced the way a sync would change it: a write plus the
/// `DataChanged` that makes the tab reload (spec 08 §Shell).
fn open_with_nested_triage(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    let (handle, app_view, services) = open_loaded(cx);

    let database = services.database().clone();
    let root = autosched_app::demo::issue_id("FAH-50");
    let receiver = services.spawn(async move { repo::placements::remove(&database, &root).await });
    futures::executor::block_on(receiver)
        .expect("the write task runs")
        .expect("FAH-50 is unplaced");
    services.notify(DataChanged::Buckets);

    drive_until(cx, handle, |window, _| {
        window.try_find(row("FAH-50")).is_some()
    });
    (handle, app_view)
}

#[gpui_kit::test]
fn the_details_pane_flattens_a_sequence(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_with_nested_triage(cx);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row("FAH-50"), cx);
        window.render_frame(cx);

        assert_eq!(
            window.find(row("FAH-50")).selected(),
            Some(true),
            "clicking a row selects it"
        );

        // FAH-50 › FAH-51 › FAH-52 is three levels deep, and FAH-53 sits under
        // FAH-50: the pane lists them all, each indented by its depth.
        let members = ["FAH-50", "FAH-51", "FAH-52", "FAH-53"];
        let lefts: Vec<Option<f32>> = members
            .iter()
            .map(|identifier| {
                window
                    .try_find((ElementId::from("triage-member"), (*identifier).to_owned()))
                    .map(|member| f32::from(member.bounds().left()))
            })
            .collect();
        assert!(
            lefts.iter().all(Option::is_some),
            "every member is listed: {lefts:?}"
        );
        assert!(
            lefts[0] < lefts[1] && lefts[1] < lefts[2],
            "the members are indented by depth: {lefts:?}"
        );
        assert!(
            lefts[0] < lefts[3],
            "FAH-53 is a child of the root too: {lefts:?}"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
fn the_show_discarded_toggle_lists_and_restores(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    // KFF-320 is discarded in the demo dataset: it has no triage row.
    let root_id = identifiers_root(&services, "KFF-320");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(restore("KFF-320")).is_none(),
            "hidden by default"
        );

        window.click("show-discarded", cx);
        window.render_frame(cx);
        assert!(
            window.try_find(restore("KFF-320")).is_some(),
            "listed when toggled"
        );
    })
    .expect("window update");

    cx.update_window(handle, |_, window, cx| {
        window.click(restore("KFF-320"), cx);
        window.render_frame(cx);
        assert!(
            window.try_find(restore("KFF-320")).is_none(),
            "it left the list"
        );
        assert!(
            window.find(row("KFF-320")).visible(),
            "the sequence is back in triage"
        );
    })
    .expect("window update");

    wait_for_db(|| discards(&services), |ids| !ids.contains(&root_id));
}

#[gpui_kit::test]
fn the_keyboard_keeps_the_selected_row_in_view(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);

    // A short window leaves room for three rows at most, so walking to the
    // last one has to scroll.
    cx.simulate_window_resize(
        handle,
        gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(360.)),
    );
    drive_until(cx, handle, |window, _| {
        window.find(row(&identifiers[0])).visible()
    });

    cx.update_window(handle, |_, window, cx| {
        for _ in 0..identifiers.len() {
            window.press("down", cx);
        }

        let last = &identifiers[identifiers.len() - 1];
        assert_eq!(
            window.find(row(last)).selected(),
            Some(true),
            "the last row is selected"
        );
        assert!(
            window.find(row(last)).visible(),
            "the selected row is scrolled into view"
        );
        assert!(
            !window.find(row(&identifiers[0])).visible(),
            "the first row scrolled out of the viewport"
        );
    })
    .expect("window update");
}

/// The name of the second Linear workspace the account-tag test connects
/// (spec 13).
const SECOND_ACCOUNT: &str = "Personal workspace";

/// Connect a second Linear account and move the ticket of `identifier` to it,
/// exactly as a sync of that workspace would (`docs/spec/12-application.md` §2:
/// added in Settings, applied live).
fn second_account_owns(services: &Services, identifier: &str) -> String {
    let database = services.database().clone();
    let identifier = identifier.to_owned();
    let receiver = services.spawn(async move {
        let account = repo::accounts::create_linear(
            &database,
            SECOND_ACCOUNT,
            "https://api.linear.app/graphql",
            demo::now(),
        )
        .await?;
        let mut issue = repo::issues::get_by_identifier(&database, &identifier)
            .await?
            .with_context(|| format!("{identifier} is not cached"))?;
        issue.account_id = Some(account.id);
        repo::issues::upsert(&database, &issue).await?;
        Ok::<String, anyhow::Error>(account.name)
    });
    futures::executor::block_on(receiver)
        .expect("the write task runs")
        .expect("the second account owns the ticket")
}

/// The accessible name of a triage row, which is the text it shows.
fn row_label(cx: &mut TestAppContext, handle: AnyWindowHandle, identifier: &str) -> String {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window
            .find(row(identifier))
            .label()
            .unwrap_or_default()
            .to_owned()
    })
    .expect("window update")
}

/// Issue rows tag the workspace a ticket comes from while more than one Linear
/// account is configured — and only then (spec 13).
#[gpui_kit::test]
fn issue_rows_tag_their_account_only_when_several_are_connected(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifiers = triage_identifiers(&services);
    let kept = identifiers[0].clone();
    let moved = identifiers[1].clone();

    // A single account says nothing: the tag would only repeat the identifier.
    let label = row_label(cx, handle, &kept);
    assert!(
        !label.contains(demo::ACCOUNT_NAME),
        "one account, no tag: {label:?}"
    );

    // A second workspace is connected and one of its tickets is cached from it.
    second_account_owns(&services, &moved);
    services.notify(DataChanged::Issues);

    let moved_label = drive_until_label(cx, handle, &moved, SECOND_ACCOUNT);
    assert!(
        moved_label.contains(SECOND_ACCOUNT),
        "the ticket of the second workspace is tagged with it: {moved_label:?}"
    );
    let kept_label = row_label(cx, handle, &kept);
    assert!(
        kept_label.contains(demo::ACCOUNT_NAME),
        "the others are tagged with theirs: {kept_label:?}"
    );
}

/// Render frames until the row of `identifier` shows `needle`, and return its
/// label: the tab reloads on `DataChanged::Issues` on another thread, so the
/// tag appears a frame or two after the write.
fn drive_until_label(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    identifier: &str,
    needle: &str,
) -> String {
    let mut label = String::new();
    drive_until(cx, handle, |window, _| {
        let current = window
            .find(row(identifier))
            .label()
            .unwrap_or_default()
            .to_owned();
        let found = current.contains(needle);
        label = current;
        found
    });
    label
}

/// The end of the snooze stored for `issue_id`, if there is one.
fn stored_snooze(services: &Services, issue_id: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let database = services.database().clone();
    let issue_id = issue_id.to_owned();
    let receiver = services.spawn(async move {
        Ok::<_, anyhow::Error>(
            repo::snoozes::list(&database)
                .await?
                .into_iter()
                .find(|row| row.issue_id == issue_id)
                .map(|row| row.until),
        )
    });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the snoozes are readable")
}

/// **Snooze** on a Triage ticket: a visible label until the next working
/// morning, written to the database, and the same control takes it back
/// (spec 03 §Snoozed tickets, spec 08 §Quick actions).
#[gpui_kit::test]
fn snoozing_a_triage_ticket_shows_its_label_until_the_next_morning(cx: &mut TestAppContext) {
    let (handle, _app_view, services) = open_loaded(cx);
    let identifier = "KFF-310";
    let issue_id = identifiers_root(&services, identifier);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(row(identifier), cx);
        window.render_frame(cx);
        window.press("z", cx);
    })
    .expect("window update");

    let tag = autosched_app::quick_actions::snoozed_tag_id(identifier);
    drive_until(cx, handle, |window, _| {
        window
            .try_find(tag.clone())
            .is_some_and(|element| element.visible())
    });

    let now = services.now();
    let until = wait_for_db(|| stored_snooze(&services, &issue_id), Option::is_some)
        .expect("the snooze was written");
    let schedule = services
        .settings()
        .work_schedule()
        .expect("the working week");
    assert_eq!(
        until,
        autosched_core::next_workday_start(now, &schedule).expect("a working morning"),
        "the snooze ends on the next working morning"
    );

    // The same control unsnoozes it.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("z", cx);
    })
    .expect("window update");
    drive_until(cx, handle, |window, _| {
        window
            .try_find(autosched_app::quick_actions::snoozed_tag_id(identifier))
            .is_none()
    });
    assert_eq!(
        wait_for_db(|| stored_snooze(&services, &issue_id), Option::is_none),
        None,
        "unsnoozing removes the row"
    );
}
