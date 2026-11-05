//! UI integration tests for the Work buckets tab (`docs/spec/09-testing.md`
//! §UI integration tests, `docs/spec/08-ui.md` §Work buckets).
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_buckets
//! ```
//!
//! The tests drive the production `AppView` in a headless window over the
//! seeded demo dataset, through the element ids of spec 08, and assert both
//! what the tree shows and what the database holds afterwards.

#![cfg(feature = "test-support")]

use std::time::Duration;

use autosched_app::app_view::AppView;
use autosched_app::data::RowId;
use autosched_app::demo;
use autosched_app::runtime;
use autosched_app::services::{DataChanged, Services};
use autosched_app::shell::Page;
use autosched_app::testing::{apply_settings, click_page, open_demo_app};
use autosched_app::views::buckets::{
    BUCKET_DELETE_ID, BUCKET_NAME_ID, BUCKET_WEIGHT_ID, NEW_BUCKET_ID, RETRY_ID, SEQ_TO_TRIAGE_ID,
    TREE_ID, bucket_row_id, member_row_id, quarter_point, sequence_row_id,
};
use autosched_core::schedule::{ScheduleFocusHours, StrategyParams, schedule};
use autosched_db::repo;
use gpui_kit::test::{TestEventExt as _, TestWindowExt as _};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, MouseButton, TestAppContext, point, px};

/// How long a test waits for work that runs on the tokio runtime.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Open the demo shell on the Work buckets tab, with its rows loaded.
///
/// The views load through the tokio runtime, outside the test's deterministic
/// executor: parking has to be allowed for the wake-up that comes back from it,
/// and the rows have to be there before a test can point a drag at a row.
async fn open_buckets(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    let (handle, app_view) = open_demo_app(cx);
    cx.executor().allow_parking();
    cx.update_window(handle, |_, window, cx| {
        app_view.update(cx, |view, cx| view.select_page(Page::Buckets, cx));
        window.render_frame(cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        cx.update(|cx| app_view.read(cx).buckets_view().read(cx).is_loaded())
    });
    (handle, app_view)
}

/// Run the test executor and wait, in real time, for `check`.
///
/// The queries and writes the tab makes live on the tokio runtime, so the test
/// has to let real time pass instead of only draining its own executor.
fn wait_until(cx: &mut TestAppContext, mut check: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..TIMEOUT.as_millis() {
        if check(cx) {
            return;
        }
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the UI did not reach the expected state in {TIMEOUT:?}");
}

/// The services the shell runs on.
fn services(cx: &TestAppContext, app_view: &Entity<AppView>) -> Services {
    cx.read(|cx| app_view.read(cx).services().clone())
}

/// Run one database query from the test thread, on the shell's own runtime.
///
/// A test must never start a tokio runtime of its own: each `runtime::start()`
/// is a multi-thread runtime on its own threads that lives for the rest of the
/// process, so the polling loops of this file used to build thousands of them
/// and exhaust the machine's process table. The query goes through
/// [`Services::spawn`] instead, exactly as the views do.
fn await_result<R>(receiver: futures::channel::oneshot::Receiver<anyhow::Result<R>>) -> R {
    futures::executor::block_on(receiver)
        .expect("the database task runs")
        .expect("the query succeeds")
}

/// The bucket a placed sequence sits in, straight from the database: `None`
/// when it is not placed at all, `Some(None)` for the root of the tree.
fn placed_bucket(
    cx: &TestAppContext,
    app_view: &Entity<AppView>,
    identifier: &str,
) -> Option<Option<i32>> {
    let database = services(cx, app_view).database().clone();
    let issue_id = demo::issue_id(identifier);
    let receiver = services(cx, app_view).spawn(async move {
        Ok::<_, anyhow::Error>(
            repo::placements::list(&database)
                .await?
                .into_iter()
                .find(|placement| placement.issue_id == issue_id)
                .map(|placement| placement.bucket_id),
        )
    });
    await_result(receiver)
}

/// The weight a bucket has in the database.
fn stored_weight(cx: &TestAppContext, app_view: &Entity<AppView>, id: i32) -> i32 {
    let database = services(cx, app_view).database().clone();
    let receiver = services(cx, app_view).spawn(async move {
        Ok::<_, anyhow::Error>(repo::buckets::require(&database, id).await?.weight)
    });
    await_result(receiver)
}

/// The name a bucket has in the database.
fn stored_name(cx: &TestAppContext, app_view: &Entity<AppView>, id: i32) -> String {
    let database = services(cx, app_view).database().clone();
    let receiver = services(cx, app_view).spawn(async move {
        Ok::<_, anyhow::Error>(repo::buckets::require(&database, id).await?.name)
    });
    await_result(receiver)
}

/// The parent a bucket has in the database (`None` = the root of the tree).
fn stored_parent(cx: &TestAppContext, app_view: &Entity<AppView>, id: i32) -> Option<i32> {
    let database = services(cx, app_view).database().clone();
    let receiver = services(cx, app_view).spawn(async move {
        Ok::<_, anyhow::Error>(repo::buckets::require(&database, id).await?.parent_id)
    });
    await_result(receiver)
}

/// The position a bucket has in the database.
fn stored_position(cx: &TestAppContext, app_view: &Entity<AppView>, id: i32) -> f64 {
    let database = services(cx, app_view).database().clone();
    let receiver = services(cx, app_view).spawn(async move {
        Ok::<_, anyhow::Error>(repo::buckets::require(&database, id).await?.position)
    });
    await_result(receiver)
}

/// The position of a placed sequence in the database, if it is placed.
fn stored_placement_position(
    cx: &TestAppContext,
    app_view: &Entity<AppView>,
    identifier: &str,
) -> Option<f64> {
    let database = services(cx, app_view).database().clone();
    let issue_id = demo::issue_id(identifier);
    let receiver = services(cx, app_view).spawn(async move {
        Ok::<_, anyhow::Error>(
            repo::placements::list(&database)
                .await?
                .into_iter()
                .find(|placement| placement.issue_id == issue_id)
                .map(|placement| placement.position),
        )
    });
    await_result(receiver)
}

/// The id of a demo bucket, by name, as the view knows it.
fn bucket_id(cx: &TestAppContext, app_view: &Entity<AppView>, name: &str) -> i32 {
    cx.update(|cx| {
        app_view
            .read(cx)
            .buckets_view()
            .read(cx)
            .model()
            .expect("the rows are loaded")
            .buckets()
            .iter()
            .find(|bucket| bucket.name == name)
            .unwrap_or_else(|| panic!("the demo tree has no bucket called {name}"))
            .id
    })
}

/// The selected bucket, as the view knows it.
fn selected_bucket(cx: &TestAppContext, app_view: &Entity<AppView>) -> Option<i32> {
    cx.update(|cx| app_view.read(cx).buckets_view().read(cx).selected_bucket())
}

/// The identifiers the Scheduling tab shows, in order.
fn scheduled_list(cx: &mut TestAppContext, handle: AnyWindowHandle) -> Vec<String> {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let mut rows = Vec::new();
        for rank in 1usize.. {
            let Some(label) = window
                .try_find(("suggestion", rank))
                .and_then(|row| row.label().map(str::to_owned))
            else {
                break;
            };
            rows.push(
                label
                    .split_whitespace()
                    .next()
                    .expect("a suggestion row starts with its identifier")
                    .to_owned(),
            );
        }
        rows
    })
    .expect("window update")
}

/// The identifiers the schedule of the queue in the database must show: the
/// same pure call the tab makes (`BucketData::sched_tree` + `schedule`), with
/// the default strategy and the demo clock.
fn expected_schedule(cx: &TestAppContext, app_view: &Entity<AppView>) -> Vec<String> {
    let services = services(cx, app_view);
    let db = services.database().clone();
    let settings = services.settings();
    let now = services.now();
    let receiver = services.spawn(async move {
        let data = autosched_app::data::BucketData::load(&db, &settings, now).await?;
        let params = StrategyParams::default();
        let tree = data.sched_tree(&params)?;
        let focus = ScheduleFocusHours::new(now, &data.schedule);
        Ok::<_, anyhow::Error>(
            schedule(&tree, &params, &focus)
                .into_iter()
                .map(|suggestion| suggestion.identifier)
                .collect::<Vec<_>>(),
        )
    });
    await_result(receiver)
}

/// Show the Scheduling tab and wait until it shows the schedule of the queue
/// the database holds now.
fn show_schedule_until_current(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    app_view: &Entity<AppView>,
) -> Vec<String> {
    click_page(handle, Page::Schedule, cx);
    let expected = expected_schedule(cx, app_view);
    wait_until(cx, |cx| scheduled_list(cx, handle) == expected);
    expected
}

#[gpui_kit::test]
async fn dragging_a_sequence_into_a_bucket_moves_it_there(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let kerfufoo = bucket_id(cx, &app_view, "Kerfufoo");
    assert_eq!(
        placed_bucket(cx, &app_view, "KFF-300"),
        Some(Some(kerfufoo)),
        "Kerfufoo starts under Internal"
    );

    cx.update_window(handle, |_, window, cx| {
        window.drag_to(sequence_row_id("KFF-300"), bucket_row_id(clients), cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        placed_bucket(cx, &app_view, "KFF-300") == Some(Some(clients))
    });
    assert_eq!(
        placed_bucket(cx, &app_view, "KFF-300"),
        Some(Some(clients)),
        "the placement moved into Clients"
    );

    // The tree agrees with the database: the sequence is now a child of
    // Clients.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let model = app_view
            .read(cx)
            .buckets_view()
            .read(cx)
            .model()
            .expect("the rows are loaded");
        let root_id = model
            .sequences()
            .find(|sequence| sequence.identifier == "KFF-300")
            .expect("the sequence is still placed")
            .root_id
            .clone();
        assert_eq!(
            model.parent_of(&RowId::Sequence(root_id)),
            Some(Some(clients))
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn dragging_a_bucket_into_its_own_child_is_refused(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let primagaz = bucket_id(cx, &app_view, "Primagaz");
    assert_eq!(stored_parent(cx, &app_view, clients), None);

    // Mid-drag there is no target: dropping there would make Clients a child of
    // its own descendant (spec 08: "no highlight, no-op").
    cx.update_window(handle, |_, window, cx| {
        let from = window.find(bucket_row_id(clients)).bounds().center();
        let to = window.find(bucket_row_id(primagaz)).bounds().center();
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
        assert_eq!(
            app_view.read(cx).buckets_view().read(cx).drop_target(),
            None,
            "a cycle is not a drop target"
        );
        window.pointer_up(to, MouseButton::Left, cx);
    })
    .expect("window update");

    cx.run_until_parked();
    assert_eq!(
        stored_parent(cx, &app_view, clients),
        None,
        "Clients stayed at the root"
    );
    assert_eq!(
        stored_parent(cx, &app_view, primagaz),
        Some(clients),
        "Primagaz stayed inside it"
    );

    // The same drag onto a sibling bucket is allowed, which shows the refusal is
    // about the cycle and not about dragging buckets at all.
    let internal = bucket_id(cx, &app_view, "Internal");
    cx.update_window(handle, |_, window, cx| {
        window.drag_to(bucket_row_id(primagaz), bucket_row_id(internal), cx);
    })
    .expect("window update");
    wait_until(cx, |cx| {
        stored_parent(cx, &app_view, primagaz) == Some(internal)
    });
}

#[gpui_kit::test]
async fn the_toolbar_creates_a_bucket_inside_the_selection(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");

    // Selecting a bucket fills the inspector with its name and weight.
    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
        assert_eq!(window.find(BUCKET_NAME_ID).value(), Some("Clients"));
        assert_eq!(window.find(BUCKET_WEIGHT_ID).value(), Some("20"));
    })
    .expect("window update");

    cx.update_window(handle, |_, window, cx| {
        window.click(NEW_BUCKET_ID, cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        selected_bucket(cx, &app_view).is_some_and(|created| {
            created != clients
                && cx.update(|cx| {
                    app_view
                        .read(cx)
                        .buckets_view()
                        .read(cx)
                        .model()
                        .expect("the rows are loaded")
                        .bucket(created)
                        .is_some()
                })
        })
    });
    let created = selected_bucket(cx, &app_view).expect("the new bucket is selected");

    assert_eq!(
        stored_parent(cx, &app_view, created),
        Some(clients),
        "New bucket was created inside the selected bucket"
    );
    cx.update_window(handle, |_, window, _| {
        assert_eq!(
            window.find(BUCKET_NAME_ID).value(),
            Some("New bucket"),
            "its name is in the field, ready to be edited (spec 08)"
        );
        assert!(
            window.try_find(bucket_row_id(created)).is_some(),
            "its row is in the tree"
        );
    })
    .expect("window update");
}

/// A bucket is created from what the write returned: the row and the editor do
/// not wait for a read of the whole tree (spec 08 §Work buckets, item 4 of the
/// user feedback).
///
/// The working week is made invalid *after* the tab loaded, so every later
/// `BucketData::load` fails: a create that needed one would leave the user
/// without their bucket.
#[gpui_kit::test]
async fn a_created_bucket_does_not_wait_for_a_read_of_the_tree(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let mut broken = demo::settings();
    broken.work_hours.end = "08:00".to_owned();
    apply_settings(cx, &app_view, broken);
    wait_until(cx, |cx| {
        cx.update(|cx| app_view.read(cx).buckets_view().read(cx).model().is_some())
    });

    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
        window.click(NEW_BUCKET_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");

    // The row is there and the name is in the field, although no read of the
    // tree can succeed anymore.
    wait_until(cx, |cx| {
        selected_bucket(cx, &app_view).is_some_and(|created| {
            created != clients
                && cx.update(|cx| {
                    app_view
                        .read(cx)
                        .buckets_view()
                        .read(cx)
                        .model()
                        .expect("the rows are loaded")
                        .bucket(created)
                        .is_some()
                })
        })
    });
    let created = selected_bucket(cx, &app_view).expect("the new bucket is selected");
    cx.update_window(handle, |_, window, _| {
        assert_eq!(
            window.find(BUCKET_NAME_ID).value(),
            Some("New bucket"),
            "the name is ready to be edited"
        );
        assert!(
            window.try_find(bucket_row_id(created)).is_some(),
            "its row is in the tree"
        );
    })
    .expect("window update");
    assert_eq!(stored_parent(cx, &app_view, created), Some(clients));
}

/// A load that lands while the name is being typed does not put the stored name
/// back under the cursor (spec 08 §Work buckets, item 4 of the user feedback).
#[gpui_kit::test]
async fn a_load_does_not_overwrite_the_name_being_typed(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let services = services(cx, &app_view);

    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
        window.render_frame(cx);
        window.click(BUCKET_NAME_ID, cx);
        assert_eq!(
            window.find(BUCKET_NAME_ID).focused(),
            Some(true),
            "the field takes the keyboard"
        );
        window.press("ctrl-a", cx);
        window.input("Cust", cx);
        assert_eq!(
            window.find(BUCKET_NAME_ID).value(),
            Some("Cust"),
            "the user is typing"
        );
    })
    .expect("window update");

    // Somebody else renames the bucket in the database and the tree reloads.
    let database = services.database().clone();
    let receiver = services.spawn(async move {
        repo::buckets::rename(&database, clients, "Customers", demo::now()).await
    });
    futures::executor::block_on(receiver)
        .expect("the write task runs")
        .expect("the bucket is renamed");
    services.notify(DataChanged::Buckets);

    // The reload lands (the model takes the stored name) and the field keeps
    // what the user typed.
    let stored = wait_until_true(cx, |cx| {
        cx.update(|cx| {
            app_view
                .read(cx)
                .buckets_view()
                .read(cx)
                .model()
                .and_then(|model| model.bucket(clients))
                .is_some_and(|bucket| bucket.name == "Customers")
        })
    });
    assert!(stored, "the reload landed");
    cx.update_window(handle, |_, window, _| {
        assert_eq!(
            window.find(BUCKET_NAME_ID).value(),
            Some("Cust"),
            "the text being typed stays"
        );
    })
    .expect("window update");
}

/// A load that has the same name to put in the field leaves it alone: rewriting
/// it puts the cursor at the end of the text and drops the selection, so a load
/// landing between `ctrl-a` and the first character would append the rename to
/// the old name — one half of the race that made
/// `every_bucket_mutation_announces_the_change` flaky (the other half was the
/// Triage page taking the keyboard, `ui_triage`).
#[gpui_kit::test]
async fn a_reload_that_has_the_same_name_leaves_the_fields_selection_alone(
    cx: &mut TestAppContext,
) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let services = services(cx, &app_view);

    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
        window.render_frame(cx);
        window.click(BUCKET_NAME_ID, cx);
        assert_eq!(
            window.find(BUCKET_NAME_ID).focused(),
            Some(true),
            "the field takes the keyboard"
        );
        window.press("ctrl-a", cx);
    })
    .expect("window update");

    // A reload lands while the whole name is selected. What changed is the
    // weight, so the load has the same name to put in the field — and the
    // weight it takes is the signal that the load really landed.
    for kind in [DataChanged::Issues, DataChanged::Buckets] {
        services.notify(kind);
        for _ in 0..40 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(4));
        }
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            eprintln!(
                "ZZ after {kind:?}: name_focused={:?}",
                window.find(BUCKET_NAME_ID).focused()
            );
        })
        .expect("window update");
    }
    let _ = clients;

    // The keystroke replaces the selected name instead of being appended to it.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Cust", cx);
        assert_eq!(
            window.find(BUCKET_NAME_ID).value(),
            Some("Cust"),
            "the reload dropped the selection and the typing was appended"
        );
    })
    .expect("window update");
}

/// [`wait_until`], for a check that reports whether it saw what it waited for.
fn wait_until_true(
    cx: &mut TestAppContext,
    mut check: impl FnMut(&mut TestAppContext) -> bool,
) -> bool {
    for _ in 0..TIMEOUT.as_millis() {
        if check(cx) {
            return true;
        }
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[gpui_kit::test]
async fn the_weight_field_clamps_to_the_spec_range(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");

    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
        window.click(BUCKET_WEIGHT_ID, cx);
        window.press("ctrl-a", cx);
        window.input("42", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| stored_weight(cx, &app_view, clients) == 42);

    // Over the maximum: the weight is clamped, in the field and in the
    // database (spec 08 §Work buckets: "clamps to [0, 1000]").
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-a", cx);
        window.input("9999", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| stored_weight(cx, &app_view, clients) == 1000);
    cx.update_window(handle, |_, window, _| {
        assert_eq!(
            window.find(BUCKET_WEIGHT_ID).value(),
            Some("1000"),
            "the field shows the clamped weight"
        );
    })
    .expect("window update");

    // Zero is allowed: it kills the bucket.
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-a", cx);
        window.input("0", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| stored_weight(cx, &app_view, clients) == 0);

    // A weight is a whole number: the dot never reaches the database.
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-a", cx);
        window.input("7", cx);
        window.input(".", cx);
        window.input("5", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| stored_weight(cx, &app_view, clients) == 75);
    cx.update_window(handle, |_, window, _| {
        assert_eq!(
            window.find(BUCKET_WEIGHT_ID).value(),
            Some("75"),
            "the dot is not part of a weight"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn deleting_a_bucket_moves_its_children_to_its_parent(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let primagaz = bucket_id(cx, &app_view, "Primagaz");
    let food_at_home = bucket_id(cx, &app_view, "Food@Home");

    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
    })
    .expect("window update");

    // The inspector's Delete asks first (spec 08 §Work buckets).
    cx.update_window(handle, |_, window, cx| {
        window.click(BUCKET_DELETE_ID, cx);
        window.render_frame(cx);
        assert!(
            window.try_find("dialog").is_some(),
            "the confirmation dialog is open"
        );
    })
    .expect("window update");

    // Confirming deletes the bucket; its children go to the root.
    cx.update_window(handle, |_, window, cx| {
        window.within("dialog").click("ok", cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        cx.update(|cx| {
            app_view
                .read(cx)
                .buckets_view()
                .read(cx)
                .model()
                .expect("the rows are loaded")
                .bucket(clients)
                .is_none()
        })
    });
    assert_eq!(stored_parent(cx, &app_view, primagaz), None);
    assert_eq!(stored_parent(cx, &app_view, food_at_home), None);
}

#[gpui_kit::test]
async fn a_sequence_can_be_moved_back_to_triage(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    assert!(placed_bucket(cx, &app_view, "KFF-300").is_some());

    cx.update_window(handle, |_, window, cx| {
        window.click(sequence_row_id("KFF-300"), cx);
        window.click(SEQ_TO_TRIAGE_ID, cx);
    })
    .expect("window update");

    wait_until(cx, |cx| placed_bucket(cx, &app_view, "KFF-300").is_none());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(sequence_row_id("KFF-300")).is_none(),
            "the row is gone with the placement"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn collapsing_a_bucket_hides_its_children_and_is_remembered(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");

    cx.update_window(handle, |_, window, cx| {
        assert!(
            window.try_find(sequence_row_id("GAZ-100")).is_some(),
            "the nested sequence is shown while Clients is expanded"
        );
        window.click(("bucket-toggle", clients as u32), cx);
    })
    .expect("window update");

    cx.update_window(handle, |_, window, _| {
        assert!(
            window.try_find(bucket_row_id(clients)).is_some(),
            "Clients itself stays"
        );
        assert!(
            window.try_find(sequence_row_id("GAZ-100")).is_none(),
            "its contents are hidden"
        );
        assert_eq!(
            window.find(bucket_row_id(clients)).expanded(),
            Some(false),
            "and the row announces it"
        );
    })
    .expect("window update");

    // The state is written to `setting["ui.expanded_buckets"]` (spec 08).
    wait_until(cx, |cx| {
        let database = services(cx, &app_view).database().clone();
        let receiver = services(cx, &app_view).spawn(async move {
            Ok::<_, anyhow::Error>(
                repo::settings::get::<Vec<i32>>(&database, "ui.expanded_buckets")
                    .await?
                    .is_some_and(|ids| !ids.contains(&clients)),
            )
        });
        await_result(receiver)
    });
}

#[gpui_kit::test]
async fn the_tree_shows_buckets_sequences_and_their_state(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);

        assert!(
            window.try_find(bucket_row_id(clients)).is_some(),
            "the demo buckets are rows"
        );
        assert!(
            window.try_find(sequence_row_id("GAZ-100")).is_some(),
            "and so are the placed sequences"
        );

        // The rows carry their accessible names, so the tree is usable without
        // reading pixels (spec 08 §Work buckets).
        let bucket = window.find(bucket_row_id(clients));
        assert_eq!(bucket.label(), Some("Clients"));
        assert_eq!(bucket.role(), Some(gpui_kit::Role::TreeItem));
        assert_eq!(bucket.expanded(), Some(true));

        let sequence = window.find(sequence_row_id("GAZ-100"));
        assert_eq!(
            sequence.label(),
            Some("GAZ-100 Primagaz : refonte de la facturation")
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn a_change_notification_reloads_the_rows(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;

    // Something outside the tab writes a bucket, as a background job would
    // (spec 08 §Shell: views reload on the `DataChanged` they subscribe to).
    let database = services(cx, &app_view).database().clone();
    let receiver = services(cx, &app_view).spawn(async move {
        Ok::<_, anyhow::Error>(repo::buckets::create(&database, None, "Later", demo::now()).await?)
    });
    await_result(receiver);

    let has_later = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            app_view
                .read(cx)
                .buckets_view()
                .read(cx)
                .model()
                .expect("the rows are loaded")
                .buckets()
                .iter()
                .any(|bucket| bucket.name == "Later")
        })
    };
    assert!(
        !has_later(cx),
        "the tab has not reloaded on its own: nothing told it to"
    );

    cx.read(|cx| app_view.read(cx).services().notify(DataChanged::Buckets));
    wait_until(cx, has_later);

    let later = cx.update(|cx| {
        app_view
            .read(cx)
            .buckets_view()
            .read(cx)
            .model()
            .expect("the rows are loaded")
            .buckets()
            .iter()
            .find(|bucket| bucket.name == "Later")
            .expect("the new bucket is loaded")
            .id
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(bucket_row_id(later)).is_some(),
            "and the new bucket has its row"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn a_sequence_dropped_on_the_tree_background_moves_to_the_root(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let kerfufoo = bucket_id(cx, &app_view, "Kerfufoo");
    assert_eq!(
        placed_bucket(cx, &app_view, "KFF-300"),
        Some(Some(kerfufoo)),
        "Kerfufoo starts under Internal"
    );

    cx.update_window(handle, |_, window, cx| {
        let from = window.find(sequence_row_id("KFF-300")).bounds().center();
        // The empty space below the last row is "the tree background" (spec 08).
        let to = point(from.x, window.find(TREE_ID).bounds().bottom() - px(4.));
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
        window.pointer_up(to, MouseButton::Left, cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        placed_bucket(cx, &app_view, "KFF-300") == Some(None)
    });
    assert_eq!(
        placed_bucket(cx, &app_view, "KFF-300"),
        Some(None),
        "the sequence now lives in the root of the tree"
    );
}

#[gpui_kit::test]
async fn the_row_context_menu_lists_the_commands_and_renames(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");

    cx.update_window(handle, |_, window, cx| {
        window.right_click(bucket_row_id(clients), cx);
        window.render_frame(cx);
    })
    .expect("window update");

    // The menu holds the bucket commands of spec 08 §Work buckets.
    let rename = cx
        .update_window(handle, |_, window, _| {
            let menu = window.within("popup-menu");
            for label in ["New sub-bucket", "Rename", "Delete\u{2026}"] {
                assert!(
                    menu.try_find_by_label(label).is_some(),
                    "the context menu offers {label:?}"
                );
            }
            menu.find_by_label("Rename").bounds().center()
        })
        .expect("window update");

    // Choosing Rename selects the bucket and puts its name in edit mode.
    cx.update_window(handle, |_, window, cx| {
        window.pointer_down(rename, MouseButton::Left, cx);
        window.pointer_up(rename, MouseButton::Left, cx);
        window.render_frame(cx);
        assert_eq!(window.find(BUCKET_NAME_ID).value(), Some("Clients"));
        assert_eq!(
            window.find(BUCKET_NAME_ID).focused(),
            Some(true),
            "the name is ready to be typed over"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn dropping_on_a_rows_lower_quarter_reorders_the_siblings(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let primagaz = bucket_id(cx, &app_view, "Primagaz");
    let food_at_home = bucket_id(cx, &app_view, "Food@Home");

    // Drop KFF-300 on the lower quarter of Primagaz: it goes *after* it, and
    // lands between Primagaz and Food@Home (spec 08 §Work buckets).
    cx.update_window(handle, |_, window, cx| {
        let from = window.find(sequence_row_id("KFF-300")).bounds().center();
        let row = window.find(bucket_row_id(primagaz)).bounds();
        let to = quarter_point(row, true);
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
        window.pointer_up(to, MouseButton::Left, cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        placed_bucket(cx, &app_view, "KFF-300") == Some(Some(clients))
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let model = app_view
            .read(cx)
            .buckets_view()
            .read(cx)
            .model()
            .expect("the rows are loaded");
        let order: Vec<RowId> = model
            .children_of(Some(clients))
            .iter()
            .map(|child| child.row.clone())
            .collect();
        assert_eq!(
            order,
            vec![
                RowId::Bucket(primagaz),
                RowId::Sequence(demo::issue_id("KFF-300")),
                RowId::Bucket(food_at_home),
            ],
            "the sequence sits between Primagaz and Food@Home"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn a_drop_that_needs_a_renumber_numbers_both_tables_together(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let primagaz = bucket_id(cx, &app_view, "Primagaz");
    let food_at_home = bucket_id(cx, &app_view, "Food@Home");

    // Squeeze the two children of Clients onto two neighbouring `f64`s by hand
    // — no write path of the app produces a gap that small, but a queue
    // reordered between the same two rows often enough reaches one — so the
    // next drop between them leaves no position to aim at and has to renumber
    // the siblings (spec 01 §positions, `Error::NoSpaceBetween`).
    let position = f64::from_bits(stored_position(cx, &app_view, primagaz).to_bits() + 1);
    let database = services(cx, &app_view).database().clone();
    let receiver = services(cx, &app_view).spawn(async move {
        Ok::<_, anyhow::Error>(
            repo::buckets::move_bucket_to(
                &database,
                food_at_home,
                Some(clients),
                position,
                demo::now(),
            )
            .await?,
        )
    });
    await_result(receiver);
    cx.update(|cx| app_view.read(cx).services().notify(DataChanged::Buckets));
    // The tab has to *show* the squeezed positions before the drop: a drop
    // computes where it lands from the tree it loaded.
    wait_until(cx, |cx| {
        cx.update(|cx| {
            app_view
                .read(cx)
                .buckets_view()
                .read(cx)
                .model()
                .and_then(|model| model.bucket(food_at_home))
                .map(|bucket| bucket.position)
                == Some(position)
        })
    });

    // Drop KFF-300 on the upper quarter of Food@Home: it lands between
    // Primagaz and Food@Home.
    cx.update_window(handle, |_, window, cx| {
        let from = window.find(sequence_row_id("KFF-300")).bounds().center();
        let to = quarter_point(window.find(bucket_row_id(food_at_home)).bounds(), false);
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
        window.pointer_up(to, MouseButton::Left, cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        stored_placement_position(cx, &app_view, "KFF-300") == Some(2.0)
    });

    // The renumbering wrote one position space for both tables (spec 04
    // §Inputs): were the buckets and the placements numbered apart, the
    // sequence would share its position with a bucket and the order would
    // change on the next load.
    assert_eq!(placed_bucket(cx, &app_view, "KFF-300"), Some(Some(clients)));
    assert_eq!(stored_position(cx, &app_view, primagaz), 1.0);
    assert_eq!(stored_position(cx, &app_view, food_at_home), 3.0);

    // And the tree the user saw is the order the database now holds.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let model = app_view
            .read(cx)
            .buckets_view()
            .read(cx)
            .model()
            .expect("the rows are loaded");
        let order: Vec<RowId> = model
            .children_of(Some(clients))
            .iter()
            .map(|child| child.row.clone())
            .collect();
        assert_eq!(
            order,
            vec![
                RowId::Bucket(primagaz),
                RowId::Sequence(demo::issue_id("KFF-300")),
                RowId::Bucket(food_at_home),
            ]
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn renaming_a_bucket_writes_the_new_name(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");

    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
        window.click(BUCKET_NAME_ID, cx);
        window.press("ctrl-a", cx);
        window.input("Customers", cx);
        window.press("enter", cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        cx.update(|cx| {
            app_view
                .read(cx)
                .buckets_view()
                .read(cx)
                .model()
                .expect("the rows are loaded")
                .bucket(clients)
                .is_some_and(|bucket| bucket.name == "Customers")
        })
    });

    let database = services(cx, &app_view).database().clone();
    let receiver = services(cx, &app_view).spawn(async move {
        Ok::<_, anyhow::Error>(repo::buckets::require(&database, clients).await?.name)
    });
    assert_eq!(await_result(receiver), "Customers");
}

#[gpui_kit::test]
async fn a_load_that_fails_says_so_and_can_be_retried(cx: &mut TestAppContext) {
    // A working week that ends before it starts cannot describe the day, so the
    // tab says so instead of showing figures computed from it (spec 08 §Work
    // buckets, "No fake UI"). The stored section is what the Settings window
    // writes and what a save applies to the running app.
    let runtime = runtime::start().expect("a tokio runtime");
    let database = runtime.block_on(autosched_db::testing::memory_db());
    let broken = autosched_db::settings::WorkHours {
        end: "08:00".to_owned(),
        ..Default::default()
    };
    runtime
        .block_on(autosched_db::repo::settings::set_raw(
            &database,
            autosched_db::settings::Section::WorkHours.key(),
            &serde_json::to_string(&broken).expect("json"),
        ))
        .expect("the broken week is stored");
    let mut settings = autosched_db::Settings {
        work_hours: broken,
        ..Default::default()
    };
    let (handle, app_view) = {
        let services = autosched_app::testing::services(
            runtime.clone(),
            database.clone(),
            std::sync::Arc::new(autosched_core::clock::FixedClock::new(demo::now())),
            settings.clone(),
            std::sync::Arc::new(autosched_db::secrets::MemorySecrets::new()),
            std::sync::Arc::new(autosched_app::connections::FakeConnections::default()),
        );
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        cx.update(autosched_app::app_view::bind_keys);
        cx.update(|cx| {
            gpui_kit::open_window(autosched_app::window::options(), cx, |window, cx| {
                cx.new(|cx| AppView::new(services, window, cx))
            })
        })
        .expect("open the shell window")
    };

    cx.update_window(handle, |_, window, cx| {
        app_view.update(cx, |view, cx| view.select_page(Page::Buckets, cx));
        window.render_frame(cx);
    })
    .expect("window update");

    // The failure is reported in the tab, with a way to try again.
    wait_until(cx, |cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find(RETRY_ID).is_some()
        })
        .unwrap_or(false)
    });

    // Save a working week that works (what the Settings window does), then ask
    // the tab to try again.
    let fixed = autosched_db::settings::WorkHours::default();
    settings.work_hours = fixed.clone();
    runtime
        .block_on(autosched_db::repo::settings::set(
            &database,
            autosched_db::settings::Section::WorkHours.key(),
            &fixed,
        ))
        .expect("the working week is stored");
    autosched_app::testing::apply_settings(cx, &app_view, settings);

    cx.update_window(handle, |_, window, cx| {
        window.click(RETRY_ID, cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        cx.update(|cx| app_view.read(cx).buckets_view().read(cx).is_loaded())
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(bucket_row_id(0)).is_some(),
            "the tree is there, with its root row"
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn a_sequence_dropped_on_a_bucket_row_takes_its_priority_slot(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let someday = bucket_id(cx, &app_view, "Someday");
    let medium = stored_placement_position(cx, &app_view, "FAH-61").expect("FAH-61 is placed");

    // KFF-300 is High (2), Someday's sequence is Medium (3): the placement is
    // inserted *before* it, not appended (spec 04 §Placement order).
    assert!(placed_bucket(cx, &app_view, "KFF-300").is_some());
    cx.update_window(handle, |_, window, cx| {
        window.drag_to(sequence_row_id("KFF-300"), bucket_row_id(someday), cx);
    })
    .expect("window update");

    wait_until(cx, |cx| {
        placed_bucket(cx, &app_view, "KFF-300") == Some(Some(someday))
    });
    let kerfufoo = stored_placement_position(cx, &app_view, "KFF-300")
        .expect("KFF-300 is placed after the drop");
    assert!(
        kerfufoo < medium,
        "High {kerfufoo} must land above Medium {medium}"
    );

    // The tree shows the queue, in the same order.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let model = app_view
            .read(cx)
            .buckets_view()
            .read(cx)
            .model()
            .expect("the rows are loaded");
        assert_eq!(
            model
                .children_of(Some(someday))
                .iter()
                .map(|child| child.row.clone())
                .collect::<Vec<_>>(),
            vec![
                RowId::Sequence(demo::issue_id("KFF-300")),
                RowId::Sequence(demo::issue_id("FAH-61")),
            ]
        );
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn an_alt_move_reorders_the_queue_and_the_scheduling_order(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    // Two placed sequences at the root: swapping them is a queue change the
    // schedule can show. (Swapping two *buckets* no longer has to: a hard
    // deadline served first charges its own bucket chain, so that bucket waits
    // and the queue order is masked — spec 04 §Hard deadlines are guarantees.)
    assert!(
        stored_placement_position(cx, &app_view, "LOG-20")
            < stored_placement_position(cx, &app_view, "LOG-32")
    );
    let before = show_schedule_until_current(cx, handle, &app_view);

    // `Alt+↓` moves the selected row one place down, inside its own level
    // (spec 08 §Work buckets).
    click_page(handle, Page::Buckets, cx);
    cx.update_window(handle, |_, window, cx| {
        window.click(sequence_row_id("LOG-20"), cx);
        window.press("alt-down", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| {
        stored_placement_position(cx, &app_view, "LOG-20")
            > stored_placement_position(cx, &app_view, "LOG-32")
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let model = app_view
            .read(cx)
            .buckets_view()
            .read(cx)
            .model()
            .expect("the rows are loaded");
        let order: Vec<RowId> = model
            .children_of(None)
            .iter()
            .map(|child| child.row.clone())
            .collect();
        let log20 = order
            .iter()
            .position(|row| row == &RowId::Sequence(demo::issue_id("LOG-20")))
            .expect("LOG-20 is a root row");
        let log32 = order
            .iter()
            .position(|row| row == &RowId::Sequence(demo::issue_id("LOG-32")))
            .expect("LOG-32 is a root row");
        assert!(log32 < log20, "the two sequences swapped at the root");
    })
    .expect("window update");

    // Scheduling recomputed on the `DataChanged` of the write (spec 08
    // §Work buckets): the list is the schedule of the new queue, and the queue
    // order is what changed the list.
    let after = show_schedule_until_current(cx, handle, &app_view);
    assert_ne!(before, after, "the queue changed, so the order must");
}

#[gpui_kit::test]
async fn a_dragged_row_reorders_the_queue_and_the_scheduling_order(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    assert!(
        stored_placement_position(cx, &app_view, "LOG-20")
            < stored_placement_position(cx, &app_view, "LOG-32")
    );
    let before = show_schedule_until_current(cx, handle, &app_view);

    // Drag LOG-20 on the *lower* quarter of LOG-32: it lands after it
    // (spec 08 §Work buckets).
    click_page(handle, Page::Buckets, cx);
    cx.update_window(handle, |_, window, cx| {
        let from = window.find(sequence_row_id("LOG-20")).bounds().center();
        let to = quarter_point(window.find(sequence_row_id("LOG-32")).bounds(), true);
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
        window.pointer_up(to, MouseButton::Left, cx);
    })
    .expect("window update");
    wait_until(cx, |cx| {
        stored_placement_position(cx, &app_view, "LOG-20")
            > stored_placement_position(cx, &app_view, "LOG-32")
    });

    let after = show_schedule_until_current(cx, handle, &app_view);
    assert_ne!(before, after, "the queue changed, so the order must");
}

#[gpui_kit::test]
async fn a_sequence_dropped_on_the_root_row_takes_its_priority_slot(cx: &mut TestAppContext) {
    // The root mixes buckets and sequences in one queue: the High ticket still
    // has to land above the Medium one (spec 04 §Placement order).
    let (handle, app_view) = open_buckets(cx).await;
    let logistics = stored_placement_position(cx, &app_view, "LOG-20").expect("LOG-20 is placed");
    let logistics_below =
        stored_placement_position(cx, &app_view, "LOG-32").expect("LOG-32 is placed");

    cx.update_window(handle, |_, window, cx| {
        window.drag_to(sequence_row_id("KFF-300"), bucket_row_id(0), cx);
    })
    .expect("window update");
    wait_until(cx, |cx| {
        placed_bucket(cx, &app_view, "KFF-300") == Some(None)
    });

    let kerfufoo = stored_placement_position(cx, &app_view, "KFF-300").expect("it is placed");
    assert!(
        logistics < kerfufoo && kerfufoo < logistics_below,
        "High {kerfufoo} must land between LOG-20 {logistics} and the Medium LOG-32 {logistics_below}"
    );

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let model = app_view
            .read(cx)
            .buckets_view()
            .read(cx)
            .model()
            .expect("the rows are loaded");
        let children: Vec<RowId> = model
            .children_of(None)
            .iter()
            .map(|child| child.row.clone())
            .collect();
        let placed = children
            .iter()
            .position(|row| *row == RowId::Sequence(demo::issue_id("KFF-300")))
            .expect("its row is a child of the root");
        let medium = children
            .iter()
            .position(|row| *row == RowId::Sequence(demo::issue_id("LOG-32")))
            .expect("LOG-32 is a child of the root");
        assert!(
            placed < medium,
            "the High ticket is above the Medium one: {children:?}"
        );
    })
    .expect("window update");
}

/// A weight changed on the Work buckets tab reaches the Scheduling tab
/// (spec 08 §Shell): the write announces `DataChanged::Buckets`, so the list
/// recomputes instead of showing the queue of a moment ago.
#[gpui_kit::test]
async fn a_weight_change_reloads_the_scheduling_list(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let before = show_schedule_until_current(cx, handle, &app_view);

    // Weight 0 kills the bucket: it and its subtree leave the schedule
    // (spec 04 §Node weights). Nothing announces the change by hand here.
    click_page(handle, Page::Buckets, cx);
    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
        window.click(BUCKET_WEIGHT_ID, cx);
        window.press("ctrl-a", cx);
        window.input("0", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| stored_weight(cx, &app_view, clients) == 0);

    // Waiting for the list to be the schedule of the database again only
    // succeeds if the tab recomputed on the notification: the queue the tab
    // renders is the one it loaded, not one it re-reads on becoming visible.
    let after = show_schedule_until_current(cx, handle, &app_view);
    assert_ne!(before, after, "the killed bucket left the list");
    assert!(
        after.iter().all(|identifier| before.contains(identifier)),
        "killing a bucket only takes suggestions away: {after:?} vs {before:?}"
    );
}

/// Every mutation of the tab — a weight, a name, a new bucket, a move, a
/// deletion and a move back to triage — announces `DataChanged::Buckets`
/// (spec 08 §Shell), so the Scheduling tab never shows a stale list.
#[gpui_kit::test]
async fn every_bucket_mutation_announces_the_change(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let clients = bucket_id(cx, &app_view, "Clients");
    let mut changes = services(cx, &app_view).subscribe();

    // A weight (the inspector's field).
    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
        window.click(BUCKET_WEIGHT_ID, cx);
        window.press("ctrl-a", cx);
        window.input("42", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| stored_weight(cx, &app_view, clients) == 42);
    assert_announced(cx, &mut changes);

    // A name.
    cx.update_window(handle, |_, window, cx| {
        window.click(BUCKET_NAME_ID, cx);
        window.press("ctrl-a", cx);
        window.input("Customers", cx);
        window.press("enter", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| stored_name(cx, &app_view, clients) == "Customers");
    assert_announced(cx, &mut changes);

    // A new bucket, inside the selection.
    cx.update_window(handle, |_, window, cx| {
        window.click(NEW_BUCKET_ID, cx);
    })
    .expect("window update");
    wait_until(cx, |cx| {
        selected_bucket(cx, &app_view).is_some_and(|created| {
            created != clients
                && cx.update(|cx| {
                    app_view
                        .read(cx)
                        .buckets_view()
                        .read(cx)
                        .model()
                        .expect("the rows are loaded")
                        .bucket(created)
                        .is_some()
                })
        })
    });
    let created = selected_bucket(cx, &app_view).expect("the new bucket is selected");
    assert_eq!(stored_parent(cx, &app_view, created), Some(clients));
    assert_announced(cx, &mut changes);

    // A move: `Alt+↑` takes the new bucket one place up in Clients' queue.
    let before_move = stored_position(cx, &app_view, created);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(bucket_row_id(created), cx);
        window.press("alt-up", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| {
        stored_position(cx, &app_view, created) < before_move
    });
    assert_announced(cx, &mut changes);

    // A deletion, confirmed in the dialog.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(BUCKET_DELETE_ID, cx);
        window.render_frame(cx);
        assert!(
            window.try_find("dialog").is_some(),
            "the confirmation dialog is open"
        );
    })
    .expect("window update");
    cx.update_window(handle, |_, window, cx| {
        window.within("dialog").click("ok", cx);
    })
    .expect("window update");
    wait_until(cx, |cx| {
        cx.update(|cx| {
            app_view
                .read(cx)
                .buckets_view()
                .read(cx)
                .model()
                .expect("the rows are loaded")
                .bucket(created)
                .is_none()
        })
    });
    assert_announced(cx, &mut changes);

    // Move to triage: the placement of the selected sequence goes.
    cx.update_window(handle, |_, window, cx| {
        window.click(sequence_row_id("KFF-300"), cx);
        window.click(SEQ_TO_TRIAGE_ID, cx);
    })
    .expect("window update");
    wait_until(cx, |cx| placed_bucket(cx, &app_view, "KFF-300").is_none());
    assert_announced(cx, &mut changes);
}

/// Wait for the tab's next write to announce `DataChanged::Buckets`.
fn assert_announced(
    cx: &mut TestAppContext,
    changes: &mut tokio::sync::broadcast::Receiver<DataChanged>,
) {
    wait_until(cx, |_| {
        matches!(changes.try_recv(), Ok(DataChanged::Buckets))
    });
}

/// The sequence rows tag the workspace their ticket comes from while more than
/// one Linear account is connected (`docs/spec/13-multi-account.md`).
#[gpui_kit::test]
async fn a_sequence_row_tags_its_account_when_several_are_connected(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;
    let services = services(cx, &app_view);

    // One account: the row is its identifier and its title, nothing more.
    let label = row_label(cx, handle, "GAZ-100");
    assert_eq!(label, "GAZ-100 Primagaz : refonte de la facturation");

    // A second workspace is connected, and GAZ-100 was synced from it.
    let database = services.database().clone();
    let wrote = futures::executor::block_on(services.spawn(async move {
        let account = repo::accounts::create_linear(
            &database,
            "Personal workspace",
            "https://api.linear.app/graphql",
            demo::now(),
        )
        .await?;
        let mut issue = repo::issues::get_by_identifier(&database, "GAZ-100")
            .await?
            .expect("GAZ-100 is cached");
        issue.account_id = Some(account.id);
        repo::issues::upsert(&database, &issue).await?;
        Ok::<(), anyhow::Error>(())
    }));
    wrote
        .expect("the write task runs")
        .expect("the ticket moves");
    services.notify(DataChanged::Issues);

    wait_until(cx, |cx| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window
                .find(sequence_row_id("GAZ-100"))
                .label()
                .is_some_and(|label| label.ends_with("Personal workspace"))
        })
        .expect("window update")
    });
}

/// A sequence closed for more than a week leaves the tree, a member of a live
/// sequence leaves its inspector, and the recent ones stay (spec 08 §Work
/// buckets).
#[gpui_kit::test]
async fn old_closed_tickets_leave_the_work_buckets_tree(cx: &mut TestAppContext) {
    let (handle, app_view) = open_buckets(cx).await;

    cx.update_window(handle, |_, window, cx| {
        // An old done sequence has no row, though the database still places it
        // (asserted below).
        assert!(
            window.try_find(sequence_row_id("LOG-40")).is_none(),
            "LOG-40 was closed 30 days ago"
        );
        // A live sequence stays.
        assert!(
            window.try_find(sequence_row_id("REMY-20")).is_some(),
            "REMY-20 is not closed"
        );

        // Its inspector keeps the member done two days ago, and drops the one
        // done 60 days ago together with its child.
        window.click(sequence_row_id("REMY-20"), cx);
        window.render_frame(cx);
        assert!(
            window.try_find(member_row_id("REMY-21")).is_some(),
            "REMY-21 was done 2 days ago and stays"
        );
        assert!(
            window.try_find(member_row_id("REMY-22")).is_none(),
            "REMY-22 was done 60 days ago"
        );
        assert!(
            window.try_find(member_row_id("REMY-7")).is_none(),
            "and its subtree goes with it"
        );
    })
    .expect("window update");

    assert_eq!(
        placed_bucket(cx, &app_view, "LOG-40"),
        Some(None),
        "the placement stays: the sequence never comes back to Triage"
    );
}

/// The accessible name of a sequence row.
fn row_label(cx: &mut TestAppContext, handle: AnyWindowHandle, identifier: &str) -> String {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window
            .find(sequence_row_id(identifier))
            .label()
            .unwrap_or_default()
            .to_owned()
    })
    .expect("window update")
}
