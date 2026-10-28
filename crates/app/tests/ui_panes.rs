//! The resizable panes of every page (`docs/spec/08-ui.md` §Layout &
//! balance).
//!
//! Two things are checked here, and only through the production shell:
//!
//! * a divider the user drags is written to `setting["ui.panes.<page>"]`, and a
//!   window opened afterwards comes back at that width;
//! * at the panes' minimum widths their content stays inside the window — the
//!   spec's "content never clipped or overlapped at the minimum".
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_panes
//! ```

#![cfg(feature = "test-support")]

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use autosched_app::app_view::AppView;
use autosched_app::services::Services;
use autosched_app::settings::{SettingsSection, SettingsWindow};
use autosched_app::shell::Page;
use autosched_app::shell::panes::{SIDEBAR_WIDTH, Screen, handle_id, setting_key};
use autosched_app::testing::{click_page, open_app, open_demo_app, wait_for_ui};
use autosched_app::views::activity::{
    ACTIVITY_VIEW_ID, LOG_ID, SEARCH_ID as LOG_SEARCH_ID, run_id, run_status_id,
};
use autosched_app::views::buckets::{BUCKET_NAME_ID, TREE_ID, bucket_row_id};
use autosched_app::views::schedule::{
    EXPLAIN_EMPTY_ID, EXPLAIN_ID, HIDE_PICKS_ID, RAIL_ID, SHOW_PICKS_ID, STRATEGY_ID, TOP_PICKS_ID,
};
use autosched_app::views::triage::{
    ASSIGN_BUCKET_ID, DETAILS_ID, DISCARD_ID, LIST_ID, row_id, triage_panes,
};
use autosched_app::views::worklog::{
    DAYS_ID, DETAIL_ID as WORKLOG_DETAIL_ID, SEARCH_ID, TOTAL_ID, ticket_id, week_day_id, week_id,
};
use autosched_db::repo;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, Pixels, TestAppContext, point, px, rems,
    size,
};

/// How long a test waits for work that runs on the tokio runtime.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The smallest window the shell allows (`crate::window`).
const MIN_WINDOW: (f32, f32) = (960., 600.);

/// One element id of the spec's vocabulary.
fn id(name: &str) -> ElementId {
    ElementId::from(name.to_owned())
}

/// The suggestion row of `rank`.
fn rank(rank: usize) -> ElementId {
    ("suggestion", rank).into()
}

/// The x of every divider of a page, and the width of the window they are in.
fn edges(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    dividers: usize,
) -> (Vec<Pixels>, Pixels) {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let window_width = window.bounds().size.width;
        let mut edges: Vec<Pixels> = vec![px(0.)];
        edges.extend((0..dividers).map(|ix| window.find(handle_id(ix)).bounds().center().x));
        edges.push(window_width);
        (edges, window_width)
    })
    .expect("window update")
}

/// Drag divider `ix` to `x` and report where it came to rest.
fn drag_divider(cx: &mut TestAppContext, handle: AnyWindowHandle, ix: usize, to: Pixels) -> Pixels {
    cx.update_window(handle, |_, window, cx| {
        let from = window.find(handle_id(ix)).bounds().center();
        window.drag(from, point(to, from.y), cx);
        window.render_frame(cx);
        window.render_frame(cx);
        window.find(handle_id(ix)).bounds().center().x
    })
    .expect("window update")
}

/// Assert that every one of `content` lies inside the pane it names, that the
/// panes tile the window without a gap or an overlap, and that nothing is
/// painted outside it.
fn assert_panes_tile(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    page: &str,
    dividers: usize,
    content: &[(ElementId, usize)],
) {
    let (edges, window_width) = edges(cx, handle, dividers);
    assert!(
        (edges[edges.len() - 1] - window_width).abs() < px(0.01),
        "{page}: the panes do not reach the window's trailing edge: {edges:?}"
    );
    assert!(
        edges[1..].windows(2).all(|pair| pair[0] < pair[1]),
        "{page}: the panes overlap: {edges:?}"
    );

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for (id, pane) in content {
            let bounds = window.find(id.clone()).bounds();
            assert!(
                bounds.left() >= edges[*pane] - px(1.)
                    && bounds.right() <= edges[pane + 1] + px(1.),
                "{page}: {} spans {:?}..{:?}, outside its pane {:?}..{:?}",
                id,
                bounds.left(),
                bounds.right(),
                edges[*pane],
                edges[pane + 1],
            );
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= window_width,
                "{page}: {} is painted outside the window: {:?}..{:?} of {window_width:?}",
                id,
                bounds.left(),
                bounds.right(),
            );
        }
    })
    .expect("window update");
}

/// The widths a screen remembers, once the write the drag started has landed.
fn remembered(
    cx: &mut TestAppContext,
    services: &Services,
    screen: Screen,
) -> BTreeMap<String, f32> {
    remembered_when(cx, services, screen, |widths| !widths.is_empty())
}

/// The widths a screen remembers, once they satisfy `holds`.
fn remembered_when(
    cx: &mut TestAppContext,
    services: &Services,
    screen: Screen,
    holds: impl Fn(&BTreeMap<String, f32>) -> bool,
) -> BTreeMap<String, f32> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let widths = stored_widths(services, screen);
        if holds(&widths) {
            return widths;
        }
        assert!(
            Instant::now() < deadline,
            "the widths the user left in {} were never written: {widths:?}",
            setting_key(screen)
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Read `setting["ui.panes.<screen>"]` on the shell's own runtime.
fn stored_widths(services: &Services, screen: Screen) -> BTreeMap<String, f32> {
    let database = services.database().clone();
    let key = setting_key(screen);
    futures::executor::block_on(
        services.spawn(async move {
            repo::settings::get::<BTreeMap<String, f32>>(&database, &key).await
        }),
    )
    .expect("the settings task runs")
    .expect("the setting is read")
    .unwrap_or_default()
}

/// Open the demo shell on the Triage page, with its rows loaded.
fn open_triage(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    let (handle, app_view) = open_demo_app(cx);
    cx.executor().allow_parking();
    wait_for_ui(cx, handle, "the triage rows", |window, cx| {
        window.render_frame(cx);
        window.try_find(row_id("FAH-60")).is_some()
    });
    (handle, app_view)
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

#[gpui_kit::test]
async fn a_dragged_divider_is_remembered_and_restored(cx: &mut TestAppContext) {
    let services = autosched_app::testing::demo_services();
    let (handle, _) = open_app(services.clone(), cx);
    wait_for_ui(cx, handle, "the triage rows", |window, cx| {
        window.render_frame(cx);
        window.try_find(row_id("FAH-60")).is_some()
    });

    let (before, _) = edges(cx, handle, 1);
    let moved = drag_divider(cx, handle, 0, before[1] + px(90.));
    assert!(
        (moved - before[1] - px(90.)).abs() <= px(4.),
        "the divider did not follow the drag: {:?} → {moved:?}",
        before[1]
    );

    // The proportions the user chose are written under the page's own key, by
    // pane name.
    let widths = remembered(cx, &services, Screen::Triage);
    assert_eq!(
        widths.len(),
        2,
        "both panes are remembered, not only the one that was dragged"
    );
    let (_, window_width) = edges(cx, handle, 1);
    assert!(
        ((window_width - moved).as_f32() / 16. - widths["details"]).abs() < 1.,
        "the details pane remembers {} rem, it is {:?} wide",
        widths["details"],
        (window_width - moved) / px(16.),
    );

    // A window opened afterwards comes back on the remembered widths.
    let (again, _) = open_app(services, cx);
    wait_for_ui(cx, again, "the triage rows", |window, cx| {
        window.render_frame(cx);
        window.try_find(row_id("FAH-60")).is_some()
    });
    let (restored, _) = edges(cx, again, 1);
    assert!(
        (restored[1] - moved).abs() <= px(6.),
        "the restored divider is at {:?}, the user left it at {moved:?}",
        restored[1]
    );
}

/// A window that cannot hold the panes gives them room back without writing the
/// squeezed widths to the settings: the sizes the user chose come back when the
/// window grows again (spec 08 §Layout & balance, item 5 of the user feedback).
#[gpui_kit::test]
async fn a_window_too_small_does_not_overwrite_the_chosen_widths(cx: &mut TestAppContext) {
    let services = autosched_app::testing::demo_services();
    let (handle, _) = open_app(services.clone(), cx);
    wait_for_ui(cx, handle, "the triage rows", |window, cx| {
        window.render_frame(cx);
        window.try_find(row_id("FAH-60")).is_some()
    });

    // The user drags the details pane to its widest, which is what the settings
    // remember.
    let (before, _) = edges(cx, handle, 1);
    let moved = drag_divider(cx, handle, 0, before[1] + px(400.));
    let chosen = stored_widths(&services, Screen::Triage);
    assert!(
        !chosen.is_empty(),
        "the drag was remembered (from {before:?} to {moved:?})"
    );

    // The window becomes too small for both panes and is drawn again: the tab
    // fits them (refit) — which is not a width the user chose.
    // Narrower than the panes' minima together: the layout has to give them
    // room back.
    cx.simulate_window_resize(handle, size(px(760.), px(MIN_WINDOW.1)));
    cx.executor().run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        for _ in 0..3 {
            window.render_frame(cx);
        }
    })
    .expect("window update");

    assert_eq!(
        stored_widths(&services, Screen::Triage),
        chosen,
        "fitting the panes to a small window must not replace their widths"
    );
}

#[gpui_kit::test]
async fn the_triage_panes_keep_their_content_inside_the_window(cx: &mut TestAppContext) {
    let (handle, _) = open_triage(cx);

    // The smallest window the shell allows (crate::window).
    cx.simulate_window_resize(handle, size(px(MIN_WINDOW.0), px(MIN_WINDOW.1)));

    // Each extreme of the divider in turn: the list at its minimum, then the
    // details. At the smallest window the shell allows each drag comes to rest
    // on the pane's declared minimum (`views::triage::triage_panes`), which is
    // the width the page promises its content still fits in.
    let panes = triage_panes();
    let list_minimum = drag_divider(cx, handle, 0, px(0.));
    let expected = px(SIDEBAR_WIDTH) + rems(panes[0].narrowest()) * px(16.);
    assert!(
        (list_minimum - expected).abs() <= px(2.),
        "the list came to rest at {list_minimum:?}, its minimum is {expected:?}"
    );
    assert_panes_tile(
        cx,
        handle,
        "triage",
        1,
        &[(row_id("FAH-60"), 0), (id(LIST_ID), 0), (id(DETAILS_ID), 1)],
    );

    let details_minimum = drag_divider(cx, handle, 0, px(MIN_WINDOW.0));
    let expected = px(MIN_WINDOW.0) - rems(panes[1].narrowest()) * px(16.);
    assert!(
        (details_minimum - expected).abs() <= px(2.),
        "the details came to rest at {details_minimum:?}, their minimum is {expected:?}"
    );
    assert_panes_tile(
        cx,
        handle,
        "triage",
        1,
        &[(id(LIST_ID), 0), (id(DETAILS_ID), 1)],
    );
}

#[gpui_kit::test]
async fn the_work_buckets_panes_keep_their_content_inside_the_window(cx: &mut TestAppContext) {
    let (handle, app_view) = open_demo_app(cx);
    cx.executor().allow_parking();
    cx.update_window(handle, |_, window, cx| {
        app_view.update(cx, |view, cx| {
            view.select_page(autosched_app::shell::Page::Buckets, cx)
        });
        window.render_frame(cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the bucket tree", |window, cx| {
        window.render_frame(cx);
        window.try_find(TREE_ID).is_some()
    });

    // Select a bucket, so the inspector holds its own fields.
    let clients = bucket_id(cx, &app_view, "Clients");
    cx.update_window(handle, |_, window, cx| {
        window.click(bucket_row_id(clients), cx);
        window.render_frame(cx);
    })
    .expect("window update");

    cx.simulate_window_resize(handle, size(px(MIN_WINDOW.0), px(MIN_WINDOW.1)));
    drag_divider(cx, handle, 0, px(0.));
    assert_panes_tile(
        cx,
        handle,
        "work buckets",
        1,
        &[(id(TREE_ID), 0), (id(BUCKET_NAME_ID), 1)],
    );

    drag_divider(cx, handle, 0, px(MIN_WINDOW.0));
    assert_panes_tile(
        cx,
        handle,
        "work buckets",
        1,
        &[(id(TREE_ID), 0), (id(BUCKET_NAME_ID), 1)],
    );
}

#[gpui_kit::test]
async fn the_scheduling_panes_keep_their_content_inside_the_window(cx: &mut TestAppContext) {
    let (handle, app_view) = open_demo_app(cx);
    cx.executor().allow_parking();
    cx.update_window(handle, |_, window, cx| {
        app_view.update(cx, |view, cx| {
            view.select_page(autosched_app::shell::Page::Schedule, cx)
        });
        window.render_frame(cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the scheduling page", |window, cx| {
        window.render_frame(cx);
        window.try_find(rank(1)).is_some()
    });

    // A window too narrow for three panes keeps the top picks as a rail — and
    // the control that would open them says that it cannot (spec 08:
    // "collapsed ... instead of disappearing").
    cx.simulate_window_resize(handle, size(px(MIN_WINDOW.0), px(MIN_WINDOW.1)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            window.try_find(RAIL_ID).is_some(),
            "the top picks are not a rail at the smallest window"
        );
        assert!(
            window.try_find(TOP_PICKS_ID).is_none(),
            "the top picks show their cards in a window that cannot hold them"
        );
        assert_eq!(
            window.find(SHOW_PICKS_ID).disabled(),
            Some(true),
            "the rail offers to open a pane this window cannot hold"
        );
    })
    .expect("window update");

    assert_panes_tile(
        cx,
        handle,
        "scheduling",
        2,
        &[(id(RAIL_ID), 0), (rank(1), 1)],
    );

    // Select a suggestion, so the explanation panel holds a suggestion's own
    // content rather than its empty state.
    cx.update_window(handle, |_, window, cx| {
        window.click(rank(1), cx);
        window.render_frame(cx);
    })
    .expect("window update");

    // The suggestion list at its minimum, then the explanation at its own.
    drag_divider(cx, handle, 0, px(0.));
    assert_panes_tile(
        cx,
        handle,
        "scheduling",
        2,
        &[(id(RAIL_ID), 0), (rank(1), 1), (id(EXPLAIN_ID), 2)],
    );

    drag_divider(cx, handle, 1, px(MIN_WINDOW.0));
    assert_panes_tile(
        cx,
        handle,
        "scheduling",
        2,
        &[(id(RAIL_ID), 0), (rank(1), 1), (id(EXPLAIN_ID), 2)],
    );
}

#[gpui_kit::test]
async fn the_settings_split_is_resizable_and_remembered(cx: &mut TestAppContext) {
    let services = autosched_app::testing::demo_services();
    let (handle, view) = open_settings(cx, &services);
    wait_for_ui(cx, handle, "the settings form", |window, cx| {
        window.render_frame(cx);
        view.read(cx).is_loaded()
    });

    let (before, _) = edges(cx, handle, 1);
    let moved = drag_divider(cx, handle, 0, before[1] + px(40.));
    assert!(
        (moved - before[1] - px(40.)).abs() <= px(4.),
        "the sections | form divider did not follow the drag: {:?} → {moved:?}",
        before[1]
    );

    let widths = remembered(cx, &services, Screen::Settings);
    assert!(
        (widths["sections"] - moved.as_f32() / 16.).abs() < 1.,
        "the sections pane remembers {} rem, the user dragged it to {moved:?}",
        widths["sections"]
    );
}

/// The top picks the user collapsed stay collapsed: a width the toggle gives a
/// pane is a width like any other, and comes back on the next start
/// (spec 08 §Layout & balance).
#[gpui_kit::test]
async fn a_collapsed_top_picks_pane_is_remembered(cx: &mut TestAppContext) {
    let services = autosched_app::testing::demo_services();
    let (handle, app_view) = open_app(services.clone(), cx);
    cx.update_window(handle, |_, window, cx| {
        app_view.update(cx, |view, cx| {
            view.select_page(autosched_app::shell::Page::Schedule, cx)
        });
        window.render_frame(cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the top picks", |window, cx| {
        window.render_frame(cx);
        window.try_find(id(HIDE_PICKS_ID)).is_some()
    });

    // Hiding the picks leaves the rail behind, and the rail is the width the
    // database now remembers for the pane.
    cx.update_window(handle, |_, window, cx| {
        window.click(id(HIDE_PICKS_ID), cx);
        window.render_frame(cx);
        assert!(
            window.try_find(id(RAIL_ID)).is_some(),
            "hiding the top picks left something other than their rail"
        );
    })
    .expect("window update");
    let widths = remembered_when(cx, &services, Screen::Schedule, |widths| {
        widths.get("picks").is_some_and(|rem| *rem < 5.)
    });
    assert!(
        (widths["picks"] - 2.5).abs() < 1.,
        "the collapsed picks remember {} rem",
        widths["picks"]
    );

    // Reopening them is the other width the pane is remembered at.
    cx.update_window(handle, |_, window, cx| {
        window.click(id(SHOW_PICKS_ID), cx);
        window.render_frame(cx);
        assert!(
            window.try_find(id(TOP_PICKS_ID)).is_some(),
            "the button on the rail did not open the top picks"
        );
    })
    .expect("window update");
    let widths = remembered_when(cx, &services, Screen::Schedule, |widths| {
        widths.get("picks").is_some_and(|rem| *rem > 10.)
    });
    assert!(
        (widths["picks"] - 12.5).abs() < 1.,
        "the open picks remember {} rem",
        widths["picks"]
    );
}

/// Open the Settings window, as the title bar does.
fn open_settings(
    cx: &mut TestAppContext,
    services: &Services,
) -> (AnyWindowHandle, Entity<SettingsWindow>) {
    cx.executor().allow_parking();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        gpui_kit::open_window(autosched_app::settings::options(), cx, |window, cx| {
            cx.new(|cx| SettingsWindow::new(services.clone(), SettingsSection::General, window, cx))
        })
    })
    .expect("open the Settings window")
}

/// A window at the smallest size the shell allows, and the bounds of `ids`
/// inside it: an element painted past the window's trailing edge is not
/// "reachable", it is cut off (`docs/spec/08-ui.md` §Layout & balance).
///
/// `scrolling` are the elements that live *inside* a scroll container (a
/// panel's own content): they are legitimately taller than the pane that
/// scrolls them, so only their width has to keep to the window.
fn assert_within(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    page: &str,
    ids: &[ElementId],
    scrolling: &[ElementId],
) {
    cx.update_window(handle, |_, window, cx| {
        for _ in 0..3 {
            window.render_frame(cx);
        }
        let window_size = window.bounds().size;
        let check = |id: &ElementId, whole: bool| {
            let Some(bounds) = window.try_find(id.clone()).map(|found| found.bounds()) else {
                panic!("{page}: {id} is not on the page at the minimum size");
            };
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= window_size.width + px(0.5),
                "{page}: {id} is painted past the window's trailing edge: {:?}..{:?} of {:?}",
                bounds.left(),
                bounds.right(),
                window_size.width,
            );
            assert!(
                bounds.top() >= px(0.),
                "{page}: {id} is painted above the window: {:?}",
                bounds.top(),
            );
            if whole {
                assert!(
                    bounds.bottom() <= window_size.height + px(0.5),
                    "{page}: {id} is painted past the window's bottom edge: {:?} of {:?}",
                    bounds.bottom(),
                    window_size.height,
                );
            }
        };
        for id in ids {
            check(id, true);
        }
        for id in scrolling {
            check(id, false);
        }
    })
    .expect("window update");
}

/// Every page's pane group fits the smallest window the shell allows, and the
/// content of its panes stays inside it: nothing is cut at the trailing edge
/// (spec 08 §Layout & balance; the user's "the primary pane overflows right on
/// Triage/Work log").
#[gpui_kit::test]
async fn every_page_fits_the_minimum_window(cx: &mut TestAppContext) {
    let (handle, app_view) = open_demo_app(cx);
    cx.executor().allow_parking();
    wait_for_ui(cx, handle, "the triage rows", |window, cx| {
        window.render_frame(cx);
        window.try_find(row_id("FAH-60")).is_some()
    });
    cx.simulate_window_resize(handle, size(px(MIN_WINDOW.0), px(MIN_WINDOW.1)));

    for (page, dividers, ready, select, ids, scrolling) in [
        (
            Page::Triage,
            1,
            row_id("FAH-60"),
            None,
            vec![
                id(LIST_ID),
                id(DETAILS_ID),
                id(ASSIGN_BUCKET_ID),
                id(DISCARD_ID),
                row_id("FAH-60"),
            ],
            vec![],
        ),
        (
            Page::Buckets,
            1,
            ElementId::from(TREE_ID),
            None,
            vec![id(TREE_ID), bucket_row_id(1)],
            vec![],
        ),
        (
            Page::Schedule,
            2,
            rank(1),
            Some(rank(1)),
            vec![id(STRATEGY_ID), rank(1)],
            vec![id(EXPLAIN_ID)],
        ),
        (
            Page::Worklog,
            1,
            week_id((2026, 44)),
            Some(ticket_id(day_of(2026, 10, 26), "GAZ-100")),
            vec![
                id(DAYS_ID),
                id(SEARCH_ID),
                id(TOTAL_ID),
                week_id((2026, 44)),
                week_day_id(day_of(2026, 10, 26)),
                week_day_id(day_of(2026, 11, 1)),
            ],
            vec![id(WORKLOG_DETAIL_ID)],
        ),
        (
            Page::Activity,
            0,
            run_id(1),
            None,
            vec![id(LOG_ID), id(ACTIVITY_VIEW_ID)],
            // The runs are the content of a scroll container: a list longer
            // than its pane scrolls, it does not shrink (spec 08 §Layout &
            // balance: "lists reach their end").
            vec![run_id(1)],
        ),
    ] {
        click_page(handle, page, cx);
        wait_for_ui(cx, handle, page.label(), |window, cx| {
            window.render_frame(cx);
            window.try_find(page.view_id()).is_some() && window.try_find(ready.clone()).is_some()
        });
        if let Some(select) = select {
            cx.update_window(handle, |_, window, cx| {
                window.click(select, cx);
                window.render_frame(cx);
            })
            .expect("window update");
        }
        assert_panes_tile(cx, handle, page.label(), dividers, &[]);
        assert_within(cx, handle, page.label(), &ids, &scrolling);
    }

    // The shell never wrote a width of its own while doing so: the sizes are
    // the user's (spec 08: "a drag never re-persists or re-fits a width").
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    assert!(
        stored_widths(&services, Screen::Triage).is_empty(),
        "fitting a page to the minimum window wrote pane widths"
    );
}

/// The Activity page at the window's minimum: its run table and its log keep
/// their columns inside the column that holds them.
///
/// The page's two columns are not a divider group — they are not resizable —
/// and the run table declares its own minimum width, so nothing here may be
/// painted past the pane's trailing edge (spec 08 §Layout & balance: "content
/// never clipped or overlapped at the minimum"). What the window-relative check
/// of [`every_page_fits_the_minimum_window`] cannot see is exactly this: a
/// column clipped by *its pane* is still inside the window.
#[gpui_kit::test]
async fn the_activity_columns_keep_to_their_panes_at_the_minimum_window(cx: &mut TestAppContext) {
    let (handle, _) = open_demo_app(cx);
    cx.executor().allow_parking();
    click_page(handle, Page::Activity, cx);
    wait_for_ui(cx, handle, "the runs", |window, cx| {
        window.render_frame(cx);
        window.try_find(run_id(1)).is_some() && window.try_find(LOG_ID).is_some()
    });
    cx.simulate_window_resize(handle, size(px(MIN_WINDOW.0), px(MIN_WINDOW.1)));

    cx.update_window(handle, |_, window, cx| {
        for _ in 0..3 {
            window.render_frame(cx);
        }
        // The run table's status lane is the last column of the row: it is the
        // one a table narrower than its columns loses first, and it is the one
        // the reader cannot guess from the dot's colour. The pane declares the
        // width its six columns need, so the lane keeps enough of it to read
        // ("Succeeded" is ~3.4 rem at this size): the summary column is what
        // gives way, and the whole of it is in the detail pane.
        let row = window.find(run_id(1)).bounds();
        let status = window.find(run_status_id(1)).bounds();
        assert!(
            status.right() <= row.right() + px(0.5),
            "the status column is painted past its row: {:?} of {:?}",
            status,
            row
        );
        assert!(
            status.size.width >= px(64.),
            "the status column is squeezed to {:?} at {:?}: the word does not fit",
            status.size.width,
            MIN_WINDOW
        );
        let log = window.find(LOG_ID).bounds();
        let search = window.find(LOG_SEARCH_ID).bounds();
        assert!(
            search.right() <= log.right() + px(0.5),
            "the log search field is painted past the log column: {:?} of {:?}",
            search,
            log
        );
    })
    .expect("window update");
}

/// The Scheduling page with nothing selected: the explanation's empty note
/// keeps to its pane as well (spec 08 §Layout & balance — at the window's
/// minimum, no pane's content runs past it).
#[gpui_kit::test]
async fn the_explanation_note_keeps_to_its_pane_at_the_minimum_window(cx: &mut TestAppContext) {
    let (handle, _) = open_demo_app(cx);
    cx.executor().allow_parking();
    click_page(handle, Page::Schedule, cx);
    wait_for_ui(cx, handle, "the suggestions", |window, cx| {
        window.render_frame(cx);
        window.try_find(rank(1)).is_some()
            && window.try_find(ElementId::from(EXPLAIN_EMPTY_ID)).is_some()
    });

    cx.simulate_window_resize(handle, size(px(MIN_WINDOW.0), px(MIN_WINDOW.1)));
    assert_within(
        cx,
        handle,
        "scheduling",
        &[ElementId::from(EXPLAIN_EMPTY_ID)],
        &[],
    );
}

/// The date of a day cell of the demo week (the demo clock is 27 Oct 2026).
fn day_of(year: i32, month: u32, day: u32) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(year, month, day).expect("a valid date")
}

/// A page opens with the proportions it declares: the primary pane (the
/// content the page is read for) takes the larger share, and a secondary pane
/// opens at its declared reading width (spec 08 §Layout & balance: "Balance").
#[gpui_kit::test]
async fn a_page_opens_with_its_declared_proportions(cx: &mut TestAppContext) {
    let (handle, _) = open_demo_app(cx);
    cx.executor().allow_parking();
    wait_for_ui(cx, handle, "the triage rows", |window, cx| {
        window.render_frame(cx);
        window.try_find(row_id("FAH-60")).is_some()
    });

    for (page, dividers, primary, secondary) in [
        (Page::Triage, 1, 0, 1),
        (Page::Buckets, 1, 0, 1),
        (Page::Worklog, 1, 0, 1),
    ] {
        click_page(handle, page, cx);
        wait_for_ui(cx, handle, page.label(), |window, cx| {
            window.render_frame(cx);
            window.try_find(page.view_id()).is_some()
        });
        let (edges, _) = edges(cx, handle, dividers);
        let width = |ix: usize| edges[ix + 1] - edges[ix];
        assert!(
            width(primary) > width(secondary),
            "{}: the primary pane is {:?} wide, the secondary {:?}",
            page.label(),
            width(primary),
            width(secondary)
        );
    }
}

/// The title lane of suggestion row `rank`.
fn suggestion_title(rank: usize) -> ElementId {
    ElementId::from(("suggestion-title", rank))
}

/// The Scheduling page is usable at the smallest window the shell allows: a
/// suggestion row still names its ticket instead of eliding it away
/// (spec 08 §Layout & balance — the list's own minimum is the width one of its
/// rows needs).
#[gpui_kit::test]
async fn a_suggestion_names_its_ticket_at_the_minimum_window(cx: &mut TestAppContext) {
    let (handle, _) = open_demo_app(cx);
    cx.executor().allow_parking();
    click_page(handle, Page::Schedule, cx);
    wait_for_ui(cx, handle, "the suggestions", |window, cx| {
        window.render_frame(cx);
        window.try_find(rank(1)).is_some()
    });

    cx.simulate_window_resize(handle, size(px(MIN_WINDOW.0), px(MIN_WINDOW.1)));
    cx.update_window(handle, |_, window, cx| {
        for _ in 0..3 {
            window.render_frame(cx);
        }
        let title = window.find(suggestion_title(1)).bounds();
        assert!(
            title.size.width >= px(128.),
            "a suggestion's title lane is only {:?} wide at {:?}: a title needs \
             room to be read in",
            title.size.width,
            MIN_WINDOW
        );
        assert!(
            title.right() <= window.bounds().size.width,
            "the title lane is painted past the window's trailing edge"
        );
    })
    .expect("window update");
}
