//! UI integration tests for the quick actions every page offers
//! (`docs/spec/08-ui.md` §Quick actions).
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_quick_actions
//! ```
//!
//! The production `AppView` runs in a headless window over the seeded demo
//! database; the Linear writes go to a `wiremock` server, and the manual work
//! markers are written into the test's own work-report tree
//! (`autosched_app::testing`, `/tmp/autosched-tests`), never the user's.

#![cfg(feature = "test-support")]

use std::sync::Arc;
use std::time::Duration;

use autosched_app::app_view::AppView;
use autosched_app::demo;
use autosched_app::jobs::{FakeBackup, FakeJobClients, JobClients};
use autosched_app::quick_actions::{
    self, COPY_IDENTIFIER_ID, COPY_PROMPT_ID, HARD_DEADLINE_ID, WORKING_ID,
    undo_button_id as undo_hard_deadline,
};
use autosched_app::services::Services;
use autosched_app::shell::Page;
use autosched_app::shell::WORKING_ROW_ID;
use autosched_app::testing::{click_page, demo_services_in, open_app};
use autosched_app::views::triage::row_id;
use autosched_app::views::worklog::{SEARCH_ID, WORKLOG_VIEW_ID, ticket_id};
use autosched_db::repo;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, Window};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// How long a test waits for the runtime and the page to catch up.
const TIMEOUT: Duration = Duration::from_secs(10);

/// A mock Linear server with the runtime that serves it.
///
/// The runtime is kept for the whole test: a wiremock server answers on the
/// runtime that started it, and dropping that runtime would leave the
/// application's requests unanswered (the test would hang, not fail).
struct MockLinear {
    server: MockServer,
    runtime: tokio::runtime::Handle,
}

impl MockLinear {
    /// Start a server on a runtime of its own.
    ///
    /// The runtime runs on a thread of its own (`autosched_app::runtime`, which
    /// the whole application uses) and outlives the test: a wiremock server
    /// answers on the runtime that started it, and a runtime that went away
    /// would leave the application's requests unanswered.
    fn start() -> Self {
        let runtime = autosched_app::runtime::start().expect("a tokio runtime");
        let server = runtime.block_on(MockServer::start());
        Self { server, runtime }
    }

    /// The base URL a Linear account is pointed at.
    fn url(&self) -> String {
        format!("{}/graphql", self.server.uri())
    }

    /// Mount `future` (a wiremock set-up) on the server's runtime.
    fn on<T>(&self, future: impl std::future::Future<Output = T>) -> T {
        self.runtime.block_on(future)
    }
}

/// The Linear UUID of a demo ticket, as the fixtures build it.
fn issue_id(identifier: &str) -> String {
    demo::issue_id(identifier)
}

/// Render frames — and let the tokio runtime finish its writes — until the
/// window satisfies `check` (the pattern of the other UI test files).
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

/// Wait for a database answer, driving the runtime in between.
fn wait_for_db<T>(mut read: impl FnMut() -> T, ready: impl Fn(&T) -> bool) -> T {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let value = read();
        if ready(&value) {
            return value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the database never reached the expected state"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Open the shell on the demo database whose jobs reach `linear` and whose
/// work-report tree is `data_dir`.
///
/// Every test owns its tree: the manual markers of spec 08 are written into it,
/// and the shared test directory would show them to the other tests' pages.
fn open_with_linear(
    cx: &mut TestAppContext,
    linear: &MockLinear,
    data_dir: &std::path::Path,
) -> (AnyWindowHandle, Entity<AppView>, Services) {
    let clients: Arc<dyn JobClients> = Arc::new(FakeJobClients::new(
        linear.url(),
        Arc::new(FakeBackup::new(
            std::path::PathBuf::from("/nonexistent/autosched.db"),
            Arc::new(autosched_core::clock::FixedClock::new(demo::now())),
        )),
    ));
    let services = demo_services_in(data_dir.to_path_buf(), clients);
    let (handle, app_view) = open_app(services.clone(), cx);
    drive_until(cx, handle, |window, _| {
        window.try_find(row_id("KFF-310")).is_some()
    });
    (handle, app_view, services)
}

/// The work-report tree of one test: a temporary directory that goes away with
/// the test, so nothing is left behind and no other test reads it.
fn work_reports() -> tempfile::TempDir {
    tempfile::TempDir::new().expect("a temporary directory")
}

/// Select the triage row of `identifier` and draw its details pane.
fn select(cx: &mut TestAppContext, handle: AnyWindowHandle, identifier: &str) {
    cx.update_window(handle, |_, window, cx| {
        window.click(row_id(identifier), cx);
        window.render_frame(cx);
    })
    .expect("window update");
}

/// The manual events stored for the demo machine.
fn manual_events(services: &Services) -> Vec<autosched_core::worklog::WorkEvent> {
    let database = services.database().clone();
    let receiver =
        services.spawn(async move { repo::worklog::manual_events(&database, "zbook").await });
    futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the manual events load")
}

/// **Start working** / **Stop working** writes this machine's own report file
/// and the row says so (spec 08 §Quick actions, spec 05 §1).
#[gpui_kit::test]
fn starting_and_stopping_work_records_the_manual_events(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let (handle, _app_view, services) = open_with_linear(cx, &linear, &reports.path());
    select(cx, handle, "KFF-310");

    // The buttons of the details pane are there before anything is written.
    assert!(
        cx.update_window(handle, |_, window, _| window.try_find(WORKING_ID).is_some())
            .expect("window update"),
        "the selected ticket offers Start working"
    );

    cx.update_window(handle, |_, window, cx| {
        window.click(WORKING_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");

    let started = wait_for_db(|| manual_events(&services), |events| !events.is_empty());
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].kind, autosched_core::worklog::EventKind::Marker);
    assert_eq!(
        started[0].source,
        Some(autosched_core::worklog::MarkerSource::Manual)
    );
    assert_eq!(started[0].confidence, Some(1.0));
    assert_eq!(started[0].ticket.as_deref(), Some("KFF-310"));
    assert_eq!(started[0].machine, "zbook");

    // The file is the durable record: the machine's own live report file.
    let path = autosched_worklog::event_path(
        &autosched_worklog::work_reports_root(reports.path(), "zbook"),
        started[0].ts,
    );
    let contents = std::fs::read_to_string(&path).expect("the manual event was appended");
    assert!(
        contents.contains("\"source\":\"manual\""),
        "{path:?}: {contents}"
    );

    // The row tag and the status panel say what is being worked on.
    drive_until(cx, handle, |window, _| {
        window
            .try_find(quick_actions::working_tag_id("KFF-310"))
            .is_some()
    });
    drive_until(cx, handle, |window, _| {
        window.try_find(WORKING_ROW_ID).is_some()
    });

    // Stop: one more event, and the tags are gone.
    drive_until(cx, handle, |window, _| {
        window
            .try_find(WORKING_ID)
            .is_some_and(|button| button.label().is_some_and(|label| label.contains("Stop")))
    });
    cx.update_window(handle, |_, window, cx| {
        window.click(WORKING_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");

    // Both events share the demo instant, so the order they are stored in is
    // the id's: what matters is that the session now holds a Start and a Stop.
    let stopped = wait_for_db(|| manual_events(&services), |events| events.len() == 2);
    let kinds: Vec<autosched_core::worklog::EventKind> =
        stopped.iter().map(|event| event.kind).collect();
    assert!(
        kinds.contains(&autosched_core::worklog::EventKind::End),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&autosched_core::worklog::EventKind::Marker),
        "{kinds:?}"
    );
    drive_until(cx, handle, |window, _| {
        window
            .try_find(quick_actions::working_tag_id("KFF-310"))
            .is_none()
    });
    drive_until(cx, handle, |window, _| {
        window.try_find(WORKING_ROW_ID).is_none()
    });
}

/// The two copy commands put what the spec says on the clipboard and confirm it
/// (spec 08 §Quick actions, item 4).
#[gpui_kit::test]
fn the_copy_commands_fill_the_clipboard(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let (handle, _app_view, _services) = open_with_linear(cx, &linear, &reports.path());
    select(cx, handle, "KFF-310");

    cx.update_window(handle, |_, window, cx| {
        window.click(COPY_IDENTIFIER_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");
    assert_eq!(
        cx.update(|cx| cx.read_from_clipboard())
            .and_then(|item| item.text()),
        Some("KFF-310".to_owned()),
        "the identifier is on the clipboard"
    );

    cx.update_window(handle, |_, window, cx| {
        window.click(COPY_PROMPT_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");
    let prompt = cx
        .update(|cx| cx.read_from_clipboard())
        .and_then(|item| item.text())
        .expect("the prompt is on the clipboard");
    assert!(
        prompt.starts_with("Work on KFF-310 — "),
        "the prompt is the detector's own work-start shape: {prompt:?}"
    );
    assert!(
        prompt.contains("https://linear.app/"),
        "and it carries the ticket's Linear URL: {prompt:?}"
    );

    // The shortcuts do the same thing (`ctrl+c` is `secondary-c` on Linux).
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-c", cx);
        window.render_frame(cx);
    })
    .expect("window update");
    assert_eq!(
        cx.update(|cx| cx.read_from_clipboard())
            .and_then(|item| item.text()),
        Some("KFF-310".to_owned())
    );
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-shift-c", cx);
        window.render_frame(cx);
    })
    .expect("window update");
    assert!(
        cx.update(|cx| cx.read_from_clipboard())
            .and_then(|item| item.text())
            .is_some_and(|prompt| prompt.starts_with("Work on KFF-310 — "))
    );
}

/// The **Hard deadline** toggle asks for the due date the ticket does not have,
/// writes the label and the date in one `issueUpdate`, and offers the undo
/// (spec 08 §Quick actions, spec 02 §Mutations).
#[gpui_kit::test]
fn the_hard_deadline_toggle_writes_the_label_and_the_due_date(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let identifier = "KFF-310";
    let issue = issue_id(identifier);
    let label = "label-team-hard";

    linear.on(async {
        mount_viewer(&linear.server).await;
        mount_issue_labels(&linear.server, &demo::team_id("KFF"), label).await;
        mount_update(&linear.server, &issue).await;
    });

    let (handle, _app_view, services) = open_with_linear(cx, &linear, &reports.path());
    select(cx, handle, identifier);

    cx.update_window(handle, |_, window, cx| {
        window.click(HARD_DEADLINE_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");

    // The ticket has no due date: the dialog asks for one.
    assert!(
        cx.update_window(handle, |_, window, _| window.try_find("dialog").is_some())
            .expect("window update"),
        "a hard deadline without a due date asks for one"
    );
    cx.update_window(handle, |_, window, cx| {
        // The picker opens its calendar and its first preset is "Today": the
        // date the user clicks (the same drive as the Work log's range test).
        window.click(quick_actions::DUE_DATE_ID, cx);
        window.click(("preset", 0usize), cx);
        window.within("dialog").click("quick-due-date-ok", cx);
        window.render_frame(cx);
    })
    .expect("window update");

    let updates = wait_for_db(
        || update_inputs(&linear.server),
        |inputs| !inputs.is_empty(),
    );
    assert_eq!(
        updates[0]["input"],
        json!({
            "addedLabelIds": [label],
            "dueDate": demo::date().to_string(),
        }),
        "one write: the team's own label and the date the picker returned"
    );

    // The cache follows Linear's own answer, and the undo puts it back.
    let stored = wait_for_db(
        || stored_labels(&services, &issue),
        |labels| labels.contains(&"Hard Deadline".to_owned()),
    );
    assert!(stored.contains(&"Hard Deadline".to_owned()));
    drive_until(cx, handle, |window, _| {
        window
            .try_find(undo_hard_deadline(&issue))
            .is_some_and(|button| button.visible())
    });

    // The pages reload on `DataChanged::Issues`, so the ticket comes back from
    // the cache as a hard deadline: the toggle reads its new state, which is
    // what re-plans it (spec 04 §Hard deadlines are guarantees, spec 08 §Quick
    // actions).
    drive_until(cx, handle, |window, cx| {
        window.render_frame(cx);
        window.find(HARD_DEADLINE_ID).checked() == Some(true)
    });
}

/// **Mark done** by its shortcut writes the team's first completed state
/// (spec 08 §Quick actions, item 3).
#[gpui_kit::test]
fn the_shortcuts_mark_the_ticket_done_and_canceled(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let issue = issue_id("KFF-310");
    linear.on(async {
        mount_viewer(&linear.server).await;
        mount_set_state(&linear.server, &issue).await;
    });

    let (handle, _app_view, _services) = open_with_linear(cx, &linear, &reports.path());
    select(cx, handle, "KFF-310");

    cx.update_window(handle, |_, window, cx| {
        window.press("e", cx);
        window.render_frame(cx);
    })
    .expect("window update");

    let updates = wait_for_db(
        || update_inputs(&linear.server),
        |inputs| !inputs.is_empty(),
    );
    assert_eq!(
        updates[0]["stateId"],
        json!(demo::state_id("KFF", "done")),
        "`e` takes the team's first completed state, in Linear's order"
    );

    cx.update_window(handle, |_, window, cx| {
        window.press("x", cx);
        window.render_frame(cx);
    })
    .expect("window update");
    let updates = wait_for_db(|| update_inputs(&linear.server), |inputs| inputs.len() == 2);
    assert_eq!(
        updates[1]["stateId"],
        json!(demo::state_id("KFF", "canceled")),
        "`x` marks the ticket canceled"
    );
}

/// A right click on a row offers the same commands as the details pane
/// (spec 08 §Quick actions: the context menu).
#[gpui_kit::test]
fn the_row_context_menu_offers_the_quick_actions(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let (handle, _app_view, _services) = open_with_linear(cx, &linear, &reports.path());

    // A right click on a row opens its menu: the menu is built in a deferred
    // callback, so it is drawn on the frame that follows.
    cx.update_window(handle, |_, window, cx| {
        window.right_click(row_id("KFF-310"), cx);
    })
    .expect("window update");
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .expect("window update");

    cx.update_window(handle, |_, window, _| {
        let menu = window.within("popup-menu");
        for label in [
            "Hard deadline",
            "Start working",
            "Mark done",
            "Mark canceled",
            "Copy identifier",
            "Copy start prompt",
        ] {
            assert!(
                menu.try_find_by_label(label).is_some(),
                "the context menu offers {label}"
            );
        }
    })
    .expect("window update");
}

/// The Scheduling page carries the same actions for the selected suggestion
/// (spec 08 §Quick actions, §Scheduling).
#[gpui_kit::test]
fn the_scheduling_explanation_offers_the_quick_actions(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let (handle, _app_view, _services) = open_with_linear(cx, &linear, &reports.path());
    click_page(handle, Page::Schedule, cx);
    drive_until(cx, handle, |window, _| {
        window.try_find(("suggestion", 1usize)).is_some()
    });

    cx.update_window(handle, |_, window, cx| {
        window.click(("suggestion", 1usize), cx);
        window.render_frame(cx);
    })
    .expect("window update");

    cx.update_window(handle, |_, window, _| {
        for id in [HARD_DEADLINE_ID, WORKING_ID, COPY_IDENTIFIER_ID] {
            assert!(
                window.try_find(id).is_some(),
                "the explanation panel offers the quick action {id}"
            );
        }
    })
    .expect("window update");
}

/// The Work buckets inspector carries them too (spec 08 §Quick actions).
#[gpui_kit::test]
fn the_bucket_inspector_offers_the_quick_actions(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let (handle, _app_view, _services) = open_with_linear(cx, &linear, &reports.path());
    click_page(handle, Page::Buckets, cx);
    drive_until(cx, handle, |window, _| {
        window
            .try_find(autosched_app::views::buckets::sequence_row_id("GAZ-100"))
            .is_some()
    });

    cx.update_window(handle, |_, window, cx| {
        window.click(
            autosched_app::views::buckets::sequence_row_id("GAZ-100"),
            cx,
        );
        window.render_frame(cx);
    })
    .expect("window update");

    cx.update_window(handle, |_, window, _| {
        for id in [
            HARD_DEADLINE_ID,
            WORKING_ID,
            COPY_IDENTIFIER_ID,
            COPY_PROMPT_ID,
        ] {
            assert!(
                window.try_find(id).is_some(),
                "the sequence inspector offers the quick action {id}"
            );
        }
    })
    .expect("window update");
}

/// A right click on a row of the Work buckets tree offers them too
/// (spec 08 §Quick actions: the context menu of the page's rows).
#[gpui_kit::test]
fn the_bucket_row_context_menu_offers_the_quick_actions(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let (handle, _app_view, _services) = open_with_linear(cx, &linear, &reports.path());
    click_page(handle, Page::Buckets, cx);
    drive_until(cx, handle, |window, _| {
        window
            .try_find(autosched_app::views::buckets::sequence_row_id("GAZ-100"))
            .is_some()
    });

    cx.update_window(handle, |_, window, cx| {
        window.right_click(
            autosched_app::views::buckets::sequence_row_id("GAZ-100"),
            cx,
        );
    })
    .expect("window update");
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .expect("window update");

    cx.update_window(handle, |_, window, _| {
        let menu = window.within("popup-menu");
        assert!(
            menu.try_find_by_label("Move to triage").is_some(),
            "the row keeps its own command"
        );
        for label in ["Hard deadline", "Start working", "Copy identifier"] {
            assert!(
                menu.try_find_by_label(label).is_some(),
                "the tree row's menu offers {label}"
            );
        }
    })
    .expect("window update");
}

/// The Work log's ticket detail carries the same commands (spec 08 §Quick
/// actions): its buttons run them for real.
#[gpui_kit::test]
fn the_work_log_ticket_detail_offers_the_quick_actions(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let (handle, app_view, _services) = open_with_linear(cx, &linear, &reports.path());
    click_page(handle, Page::Worklog, cx);
    drive_until(cx, handle, |window, _| {
        window.try_find(WORKLOG_VIEW_ID).is_some()
    });

    let (date, ticket) = cx
        .read_entity(&app_view, |view, cx| {
            view.worklog_view().read(cx).first_ticket()
        })
        .expect("the demo work history lists a ticket");
    cx.update_window(handle, |_, window, cx| {
        window.click(ticket_id(date, &ticket), cx);
        window.render_frame(cx);
    })
    .expect("window update");

    cx.update_window(handle, |_, window, _| {
        for id in [HARD_DEADLINE_ID, WORKING_ID, COPY_IDENTIFIER_ID] {
            assert!(
                window.try_find(id).is_some(),
                "the ticket detail offers the quick action {id}"
            );
        }
    })
    .expect("window update");

    // And the buttons do what they say: the identifier of the ticket the
    // detail describes lands on the clipboard.
    cx.update_window(handle, |_, window, cx| {
        window.click(COPY_IDENTIFIER_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");
    assert_eq!(
        cx.update(|cx| cx.read_from_clipboard())
            .and_then(|item| item.text()),
        Some(ticket),
        "the Work log's Copy id copies the ticket it describes"
    );
}

/// A single letter of the quick actions never fires while a text field of the
/// page holds the keyboard (spec 08 §Quick actions): typing a search must not
/// start work or close a ticket.
#[gpui_kit::test]
fn the_shortcuts_stay_out_of_the_text_fields(cx: &mut TestAppContext) {
    let linear = MockLinear::start();
    let reports = work_reports();
    let (handle, app_view, services) = open_with_linear(cx, &linear, &reports.path());
    click_page(handle, Page::Worklog, cx);
    drive_until(cx, handle, |window, _| {
        window.try_find(WORKLOG_VIEW_ID).is_some()
    });
    let (date, ticket) = cx
        .read_entity(&app_view, |view, cx| {
            view.worklog_view().read(cx).first_ticket()
        })
        .expect("the demo work history lists a ticket");

    cx.update_window(handle, |_, window, cx| {
        window.click(ticket_id(date, &ticket), cx);
        window.click(SEARCH_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");

    // Every letter of the quick actions, with the search field focused.
    cx.update_window(handle, |_, window, cx| {
        for key in ["h", "s", "e", "x"] {
            window.press(key, cx);
        }
        window.render_frame(cx);
    })
    .expect("window update");

    assert!(
        manual_events(&services).is_empty(),
        "`s` must not have started work from inside the search field"
    );
    assert_eq!(
        update_inputs(&linear.server).len(),
        0,
        "`e` and `x` must not have written to Linear from inside the search field"
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("dialog").is_none(),
            "`h` must not have opened the due-date dialog"
        );
    })
    .expect("window update");
}

// ----- the Linear side of the tests (wiremock, never the real API) -----

/// Answer the workspace label query with one team label named `Hard Deadline`.
async fn mount_issue_labels(server: &MockServer, team: &str, label: &str) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("query IssueLabels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "issueLabels": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [{ "id": label, "name": "Hard Deadline", "team": { "id": team } }]
            } }
        })))
        .mount(server)
        .await;
}

/// Answer the account's viewer (the write reads it to know who "me" is).
async fn mount_viewer(server: &MockServer) {
    use wiremock::matchers::body_partial_json;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(json!({ "variables": null })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "viewer": {
                "id": demo::USER,
                "name": "Rémy",
                "organization": {
                    "id": demo::viewer().organization.id,
                    "urlKey": demo::WORKSPACE_URL_KEY
                }
            }}
        })))
        .mount(server)
        .await;
}

/// Answer the state change a **Mark done** / **Mark canceled** sends: the
/// `SetState` mutation answers the issue in its new state (spec 02 §Mutations).
async fn mount_set_state(server: &MockServer, issue_id: &str) {
    let mut issue = demo_issue(issue_id);
    issue["state"] = json!({
        "id": demo::state_id("KFF", "done"),
        "name": "Done",
        "type": "completed",
    });
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("mutation SetState"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "issueUpdate": { "success": true, "issue": issue } }
        })))
        .mount(server)
        .await;
}

/// Answer any issue update by handing `issue_id` back as the demo ticket.
async fn mount_update(server: &MockServer, issue_id: &str) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("mutation UpdateIssue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "issueUpdate": { "success": true, "issue": demo_issue(issue_id) } }
        })))
        .mount(server)
        .await;
}

/// The `IssueFields` node of a demo ticket, as Linear answers a write with it.
///
/// The row comes from the demo fixture itself (`demo::issue_rows`), not from a
/// database: this runs while the mock server answers, inside a tokio runtime
/// where a blocking database call would spin.
fn demo_issue(issue_id: &str) -> Value {
    let row = demo::issue_rows(demo::ACCOUNT_ID)
        .expect("the demo fixture builds its rows")
        .into_iter()
        .find(|row| row.id == issue_id)
        .expect("the demo has that ticket");
    let labels: Vec<String> = serde_json::from_str(&row.labels_json).expect("labels");
    let (labels, due) = match row.identifier.as_str() {
        // The ticket the hard-deadline test writes to: the answer carries the
        // label the write added and the date it set.
        "KFF-310" => (
            vec!["Hard Deadline".to_owned()],
            Some(demo::date().to_string()),
        ),
        _ => (labels, row.due_date.map(|date| date.to_string())),
    };
    json!({
        "id": row.id,
        "identifier": row.identifier,
        "title": row.title,
        "description": row.description,
        "url": row.url,
        "priority": f64::from(row.priority),
        "estimate": row.linear_estimate,
        "dueDate": due,
        "sortOrder": row.sort_order,
        "subIssueSortOrder": row.sub_issue_sort_order,
        "createdAt": row.created_at.to_rfc3339(),
        "updatedAt": demo::now().to_rfc3339(),
        "startedAt": row.started_at.map(|at| at.to_rfc3339()),
        "completedAt": row.completed_at.map(|at| at.to_rfc3339()),
        "canceledAt": row.canceled_at.map(|at| at.to_rfc3339()),
        "archivedAt": row.archived_at.map(|at| at.to_rfc3339()),
        "team": { "id": demo::team_id("KFF"), "key": row.team_key },
        "project": row.project_name.map(|name| json!({ "name": name })),
        "state": {
            "id": row.state_id.clone().unwrap_or_default(),
            "name": row.state_name,
            "type": row.state_type,
        },
        "labels": { "nodes": labels.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>() },
        "parent": null,
        "creator": { "id": demo::USER },
        "assignee": { "id": demo::USER },
        "children": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
        "relations": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
        "inverseRelations": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] }
    })
}

/// The variables of every `issueUpdate` the server received, in order: the
/// name both writes share (`SetState` for a state change, `UpdateIssue` for the
/// hard deadline, spec 02 §Mutations).
fn update_inputs(server: &MockServer) -> Vec<Value> {
    futures::executor::block_on(server.received_requests())
        .unwrap_or_default()
        .iter()
        .filter_map(|request| {
            let body: Value = request.body_json().ok()?;
            body["query"]
                .as_str()?
                .contains("issueUpdate(id:")
                .then(|| body["variables"].clone())
        })
        .collect()
}

/// The label names cached for one issue.
fn stored_labels(services: &Services, issue_id: &str) -> Vec<String> {
    let database = services.database().clone();
    let issue_id = issue_id.to_owned();
    let receiver = services.spawn(async move {
        Ok::<_, anyhow::Error>(repo::issues::get(&database, &issue_id).await?)
    });
    let row = futures::executor::block_on(receiver)
        .expect("the query task runs")
        .expect("the issue loads")
        .expect("the issue is cached");
    serde_json::from_str(&row.labels_json).unwrap_or_default()
}
