//! UI integration tests for the Work log page (`docs/spec/14-work-log.md`,
//! `docs/spec/09-testing.md` §UI integration tests).
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_worklog
//! ```
//!
//! The tests drive the production `AppView` over the demo dataset, whose work
//! history is real stored data (`demo::seed` derives intervals from recorded
//! events), and over work they stage themselves: the page reads the same
//! `work_interval` / `work_event` rows the pipeline writes, so staging a row
//! and announcing `DataChanged::Work` is exactly what an ingestion does.

#![cfg(feature = "test-support")]

use std::collections::HashSet;

use autosched_app::app_view::AppView;
use autosched_app::demo;
use autosched_app::services::{DataChanged, Services};
use autosched_app::shell::Page;
use autosched_app::testing::{click_page, open_demo_app, wait_for_ui};
use autosched_app::views::BUCKETS_VIEW_ID;
use autosched_app::views::activity::ACTIVITY_VIEW_ID;
use autosched_app::views::buckets::sequence_row_id;
use autosched_app::views::range::RangePreset;
use autosched_app::views::worklog::{
    COPY_MARKDOWN_ID, DAYS_ID, DETAIL_ID, EMPTY_ID, LOCATE_IN_BUCKETS_ID, RANGE_ID, RANGE_LABEL_ID,
    SEARCH_ID, TOTAL_ID, WORKLOG_VIEW_ID, day_id, ignored_id, ignored_toggle_id, lane_id,
    ticket_id, timeline_id, week_day_id, week_id,
};
use autosched_core::worklog::{
    EventKind, MarkerSource, Role, WORK_EVENT_VERSION, WorkEvent, WorkInterval,
};
use autosched_db::repo;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, Entity, TestAppContext};

/// The ticket the empty-state test searches for: it matches nothing.
const NO_TICKET: &str = "ZZZ-9";

/// **Locate in buckets** from a ticket's detail switches to the Work buckets
/// tree with the ticket's row revealed (spec 08, item 7 of the user feedback).
#[gpui_kit::test]
async fn locating_a_ticket_in_the_tree(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let (date, ticket) = first_ticket(cx, &app_view);

    cx.update_window(handle, |_, window, cx| {
        window.click(ticket_id(date, &ticket), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the ticket detail", |window, _| {
        window.try_find(LOCATE_IN_BUCKETS_ID).is_some()
    });
    cx.update_window(handle, |_, window, cx| {
        window.click(LOCATE_IN_BUCKETS_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");

    // The shell switches to the tree, which reveals the ticket's row once its
    // own load has it (spec 08 §Layout & balance).
    wait_for_ui(cx, handle, "the Work buckets page", |window, _| {
        window.try_find(BUCKETS_VIEW_ID).is_some()
    });
    let selected = wait_for_ui_selection(cx, handle, &app_view, &ticket);
    assert!(
        selected.is_some(),
        "the tree selected the sequence of {ticket}"
    );
    cx.update_window(handle, |_, window, _| {
        let row = window
            .try_find(sequence_row_id(&ticket))
            .expect("the row of the ticket is in the tree");
        assert_eq!(row.selected(), Some(true), "and it is the selected row");
        assert!(row.visible(), "scrolled into view");
    })
    .expect("window update");
}

/// **Locate in buckets** on a ticket that is in no bucket says so instead of
/// switching to a tree that selected nothing (spec 08, item 7 of the user
/// feedback).
#[gpui_kit::test]
async fn locating_a_ticket_that_is_in_no_bucket_says_so(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let (date, ticket) = a_ticket_in_no_bucket(cx, handle, &app_view);
    cx.update_window(handle, |_, window, cx| {
        window.click(ticket_id(date, &ticket), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the ticket detail", |window, _| {
        window.try_find(LOCATE_IN_BUCKETS_ID).is_some()
    });

    cx.update_window(handle, |_, window, cx| {
        window.click(LOCATE_IN_BUCKETS_ID, cx);
    })
    .expect("window update");
    settle(cx, handle);

    // The page stayed: the command promises a row in the tree, this ticket has
    // none, and the notification is what says so.
    cx.update_window(handle, |_, window, _| {
        assert!(
            window
                .try_find(WORKLOG_VIEW_ID)
                .is_some_and(|page| page.visible()),
            "the Work log stays on screen"
        );
        assert!(
            window.try_find(BUCKETS_VIEW_ID).is_none(),
            "the tree is not shown for a ticket it cannot show"
        );
        assert!(
            !window.find_all("notification").is_empty(),
            "and the page says why it did not switch"
        );
    })
    .expect("window update");
}

/// Give the shell the frames its answer needs: a page switch lands on a later
/// frame than the click that asked for it.
fn settle(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    for _ in 0..20 {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .expect("window update");
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A ticket of the page the bucket tree holds no row for, narrowed to by the
/// search so its row is on screen: what "Locate in buckets" cannot show
/// (spec 08).
///
/// The whole demo history is in range ("This month"), because a ticket worked
/// on before this week is exactly one the tree may not hold.
fn a_ticket_in_no_bucket(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    app_view: &Entity<AppView>,
) -> (NaiveDate, String) {
    cx.update_window(handle, |_, window, cx| {
        window.click(RANGE_ID, cx);
        window.click(("preset", 2usize), cx);
    })
    .expect("window update");

    // The tree's rows are loaded before the question is asked: a model that is
    // still loading answers "no row" for every ticket.
    wait_for_ui(cx, handle, "the tree's rows", |window, cx| {
        window.render_frame(cx);
        app_view.read(cx).buckets_view().read(cx).is_loaded()
    });
    let mut found = None;
    wait_for_ui(cx, handle, "a ticket that is in no bucket", |window, cx| {
        window.render_frame(cx);
        found = app_view
            .read(cx)
            .worklog_view()
            .read(cx)
            .tickets()
            .into_iter()
            .find(|(_, ticket)| {
                app_view
                    .read(cx)
                    .buckets_view()
                    .read(cx)
                    .model()
                    .and_then(|model| model.row_of(ticket))
                    .is_none()
            });
        found.is_some()
    });
    let (_, ticket) = found.expect("the page lists a ticket that is in no bucket");

    // The search keeps the days the ticket worked on, so its row is the one
    // the page shows first.
    cx.update_window(handle, |_, window, cx| {
        window.click(SEARCH_ID, cx);
        window.input(&ticket, cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the searched ticket", |window, cx| {
        window.render_frame(cx);
        app_view
            .read(cx)
            .worklog_view()
            .read(cx)
            .first_ticket()
            .is_some_and(|(_, found)| found == ticket)
    });
    first_ticket(cx, app_view)
}

/// Open the shell on the demo dataset and show the Work log.
fn open_worklog(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppView>) {
    let (handle, app_view) = open_demo_app(cx);
    click_page(handle, Page::Worklog, cx);
    wait_for_ui(cx, handle, "the work log", |window, _| {
        window.try_find(WORKLOG_VIEW_ID).is_some()
            && (window.try_find(DAYS_ID).is_some() || window.try_find(EMPTY_ID).is_some())
    });
    (handle, app_view)
}

/// The row the tree selected, once it holds the ticket.
fn wait_for_ui_selection(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    app_view: &Entity<AppView>,
    ticket: &str,
) -> Option<String> {
    let mut selected = None;
    wait_for_ui(cx, handle, "the revealed row", |window, cx| {
        window.render_frame(cx);
        selected = app_view
            .read(cx)
            .buckets_view()
            .read(cx)
            .selected_sequence()
            .map(str::to_owned);
        selected.is_some() && window.try_find(sequence_row_id(ticket)).is_some()
    });
    selected
}

/// The accessible name of an element, after a frame.
fn label_of(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<ElementId>) -> String {
    let id = id.into();
    cx.update_window(handle, |_, window, _cx| {
        window.find(id).label().unwrap_or_default().to_owned()
    })
    .expect("window update")
}

/// Whether `id` is drawn, after a frame.
fn shows(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<ElementId>) -> bool {
    let id = id.into();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
    .expect("window update")
}

/// The ISO week of the demo instant: what the week strip keys its row by.
fn demo_week() -> (i32, u32) {
    let iso = chrono::Datelike::iso_week(&demo::date());
    (iso.year(), iso.week())
}

/// The time zone the demo settings name (`demo::settings`).
fn tz() -> Tz {
    chrono_tz::Europe::Madrid
}

/// The first day and ticket the page lists.
fn first_ticket(cx: &TestAppContext, app_view: &Entity<AppView>) -> (NaiveDate, String) {
    cx.read_entity(app_view, |view, cx| {
        view.worklog_view()
            .read(cx)
            .first_ticket()
            .expect("the demo work history lists a ticket")
    })
}

/// `hours` after the start of `date`'s working day: an instant the page shows
/// whatever the settings' day boundary is (`docs/spec/14-work-log.md`: the
/// days run 04:00 to 04:00 by default).
fn in_day(date: NaiveDate, hours: i64) -> DateTime<Utc> {
    let (start, _) = autosched_core::day::window(
        date,
        autosched_core::day::DayBoundary::default(),
        chrono_tz::Europe::Madrid,
    )
    .expect("the day has a window");
    start + chrono::Duration::hours(hours)
}

/// The work intervals the database holds, read on the app's runtime.
fn stored_intervals(services: &Services) -> Vec<WorkInterval> {
    let db = services.database().clone();
    futures::executor::block_on(services.spawn(async move { repo::worklog::intervals(&db).await }))
        .expect("the query task runs")
        .expect("the intervals load")
}

/// Add `extra` to the stored intervals, the way an ingestion rewrites them.
fn stage_intervals(services: &Services, extra: Vec<WorkInterval>) {
    let mut intervals = stored_intervals(services);
    intervals.extend(extra);
    let db = services.database().clone();
    let now = services.now();
    futures::executor::block_on(
        services.spawn(async move { repo::worklog::replace_intervals(&db, &intervals, now).await }),
    )
    .expect("the write task runs")
    .expect("the intervals are written");
    services.notify(DataChanged::Work);
}

/// Store `events`, the way an ingestion writes them.
fn stage_events(services: &Services, events: Vec<WorkEvent>) {
    let db = services.database().clone();
    futures::executor::block_on(
        services.spawn(async move { repo::worklog::insert_events(&db, &events).await }),
    )
    .expect("the write task runs")
    .expect("the events are written");
    services.notify(DataChanged::Work);
}

/// A marker event (`docs/spec/05-work-reports.md` §1).
fn marker(ticket: &str, session: &str, ts: DateTime<Utc>, confidence: f64) -> WorkEvent {
    WorkEvent {
        v: WORK_EVENT_VERSION,
        id: format!("{session}-{ticket}"),
        kind: EventKind::Marker,
        ts,
        machine: "zbook".to_owned(),
        session_id: session.to_owned(),
        parent_session_id: None,
        directory: Some("/home/remys/dev/demo".to_owned()),
        role: None,
        message_id: Some(format!("{session}-m1")),
        ticket: Some(ticket.to_owned()),
        source: Some(MarkerSource::UserIntent),
        confidence: Some(confidence),
        evidence: Some(format!("“implement {ticket}”")),
    }
}

/// A user activity event that keeps a session's work running.
fn activity(session: &str, ts: DateTime<Utc>) -> WorkEvent {
    WorkEvent {
        v: WORK_EVENT_VERSION,
        id: format!("{session}-activity"),
        kind: EventKind::Activity,
        ts,
        machine: "zbook".to_owned(),
        session_id: session.to_owned(),
        parent_session_id: None,
        directory: Some("/home/remys/dev/demo".to_owned()),
        role: Some(Role::User),
        message_id: Some(format!("{session}-m1")),
        ticket: None,
        source: None,
        confidence: None,
        evidence: None,
    }
}

#[gpui_kit::test]
fn the_sidebar_navigates_to_the_work_log(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_demo_app(cx);

    // The item of spec 12 §1 shows the page, and the page replaces whatever
    // was on screen.
    click_page(handle, Page::Worklog, cx);
    wait_for_ui(cx, handle, "the work log", |window, _| {
        window.try_find(WORKLOG_VIEW_ID).is_some()
    });
    assert!(
        !shows(cx, handle, ACTIVITY_VIEW_ID),
        "Activity left the screen"
    );

    // Its shortcut is `secondary-4`; Activity moved to `secondary-5` (spec 12
    // §1 lists the Work log before Activity).
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("secondary-1", cx);
        assert!(!shows_after_frame(window, cx, WORKLOG_VIEW_ID));
        window.press("secondary-4", cx);
        assert!(shows_after_frame(window, cx, WORKLOG_VIEW_ID));
        window.press("secondary-5", cx);
        assert!(shows_after_frame(window, cx, ACTIVITY_VIEW_ID));
    })
    .expect("window update");
}

/// **Copy Markdown report** puts the page on the clipboard: each day, its
/// tickets with their full team name, project, labels and attributed time, and
/// the button exists only while there is work to report (spec 14 §Copy
/// Markdown report).
#[gpui_kit::test]
fn the_copy_markdown_report_puts_the_page_on_the_clipboard(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let (date, ticket) = first_ticket(cx, &app_view);
    assert!(
        shows(cx, handle, COPY_MARKDOWN_ID),
        "a range with work offers its report"
    );

    cx.update_window(handle, |_, window, cx| {
        window.click(COPY_MARKDOWN_ID, cx);
        window.render_frame(cx);
    })
    .expect("window update");
    let markdown = cx
        .update(|cx| cx.read_from_clipboard())
        .and_then(|item| item.text())
        .expect("the report is on the clipboard");

    assert!(
        markdown.starts_with("# Work log — ")
            && markdown.contains(" of wall clock over ")
            && markdown.contains(" attributed."),
        "the report names its range and both figures: {markdown:?}"
    );
    assert!(
        markdown.contains("| Ticket | Title | Team | Project | Labels | Time |"),
        "every ticket carries its team, project and labels: {markdown:?}"
    );
    assert!(
        markdown.contains(&format!("## {} — ", date.format("%A %d %B %Y"))),
        "the day of the ticket is a section: {markdown:?}"
    );
    let row = markdown
        .lines()
        .find(|line| line.starts_with(&format!("| {ticket} |")))
        .unwrap_or_else(|| panic!("{ticket} has a row in the report: {markdown:?}"));
    let team = ticket.split_once('-').expect("an identifier").0;
    // The demo workspace's cached team name is its key.
    assert!(row.contains(&format!("| {team} |")), "{row:?}");
    assert!(row.contains('m'), "the row carries its time: {row:?}");

    // A range without any report has nothing to copy: the control is not drawn
    // (nothing appears in the UI unless it works).
    cx.update_window(handle, |_, window, cx| {
        window.click(RANGE_ID, cx);
        window.click(("preset", 3usize), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the empty state", |window, _| {
        window.try_find(EMPTY_ID).is_some()
    });
    assert!(
        !shows(cx, handle, COPY_MARKDOWN_ID),
        "a range with no work offers no report"
    );
}

/// Whether `id` is drawn after a frame, in a `Window` closure.
fn shows_after_frame(
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::App,
    id: &'static str,
) -> bool {
    window.render_frame(cx);
    window.try_find(id).is_some()
}

#[gpui_kit::test]
fn the_week_is_listed_day_by_day_with_its_totals(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let (date, ticket) = first_ticket(cx, &app_view);

    let range = label_of(cx, handle, RANGE_LABEL_ID);
    assert!(
        range.contains("–") && range.contains("2026"),
        "the header names the days the preset covers: {range:?}"
    );
    assert!(
        shows(cx, handle, day_id(date)),
        "the day {date} is one of the rows"
    );
    assert!(
        shows(cx, handle, timeline_id(date)),
        "every day listed carries its timeline (spec 14 §Day list)"
    );
    assert!(shows(cx, handle, lane_id(date, &ticket)));
    assert!(shows(cx, handle, ticket_id(date, &ticket)));

    // The headline is the wall clock — the time that actually passed — over
    // the range and over its ISO week; the attributed sum is the muted note
    // beside every one of them (spec 14 §Header).
    let total = label_of(cx, handle, TOTAL_ID);
    assert!(
        total.contains("of wall clock over"),
        "the total says which clock it is: {total:?}"
    );
    assert!(total.contains('h'), "the total is a duration: {total:?}");

    // The week strip: one row per ISO week of the range, one cell per day of
    // that week, and the week's own wall clock at its trailing edge.
    let week = demo_week();
    assert!(
        shows(cx, handle, week_id(week)),
        "the strip lists the week the range covers"
    );
    let monday = RangePreset::ThisWeek.dates(demo::now(), tz()).from;
    let cell = label_of(cx, handle, week_day_id(monday));
    assert!(
        cell.contains(&monday.format("%a").to_string()) && cell.contains('m'),
        "a cell names its weekday and its wall clock: {cell:?}"
    );
    assert!(
        !shows(cx, handle, week_day_id(monday + chrono::Duration::days(20))),
        "a day outside the range has no cell"
    );

    let day = label_of(cx, handle, day_id(date));
    assert!(
        day.contains('h') || day.contains('m'),
        "the day carries its wall clock: {day:?}"
    );
    assert!(
        day.contains("of wall clock"),
        "and says which clock it is: {day:?}"
    );
    assert!(
        day.contains("attributed"),
        "and the attributed sum beside it, parallel tickets or not: {day:?}"
    );
    let week_row = label_of(cx, handle, week_id(week));
    assert!(
        week_row.contains("of wall clock") && week_row.contains("attributed"),
        "the week gives both too: {week_row:?}"
    );
}

#[gpui_kit::test]
fn a_ticket_line_names_its_intervals(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let (date, ticket) = first_ticket(cx, &app_view);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());

    let line = label_of(cx, handle, ticket_id(date, &ticket));
    assert!(
        line.starts_with(&ticket),
        "the line reads ticket first: {line:?}"
    );
    assert!(
        line.contains('–'),
        "the intervals of the ticket are on the line: {line:?}"
    );
    assert!(
        line.contains("attributed"),
        "and the time it carries is the ticket's own share: {line:?}"
    );

    // Selecting the ticket opens its detail: the report line of spec 05 §6,
    // the sessions its time came from and the markers that started it.
    cx.update_window(handle, |_, window, cx| {
        window.click(ticket_id(date, &ticket), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the ticket detail", |window, _| {
        window.try_find(DETAIL_ID).is_some()
    });

    let report = label_of(cx, handle, "worklog-report-line");
    assert!(
        report.starts_with(&format!("{ticket}: worked on from ")),
        "the report line names the ticket: {report:?}"
    );
    assert!(
        report.contains('–') && !report.contains('['),
        "the ranges are the hours a person reads, not the raw report text: {report:?}"
    );
    assert!(
        report.contains('(') && report.ends_with(')'),
        "with the total in brackets: {report:?}"
    );

    // The sessions are named: machine, session id and directory.
    let session = label_of(
        cx,
        handle,
        (ElementId::from("worklog-session"), format!("{ticket}/0/0")),
    );
    assert!(
        session.contains("zbook") && session.contains("ses_") && session.contains('/'),
        "the session carries machine, id and directory: {session:?}"
    );

    // More intervals than the column holds: the row counts the rest instead of
    // pushing its own title out (spec 08 §Layout & balance).
    stage_intervals(
        &services,
        (0..4)
            .map(|piece| WorkInterval {
                ticket: ticket.clone(),
                start: in_day(date, 1 + piece * 2),
                end: in_day(date, 1 + piece * 2) + chrono::Duration::minutes(30),
                session_id: format!("ses_more_{piece}"),
                machine: "zbook".to_owned(),
            })
            .collect(),
    );
    wait_for_ui(cx, handle, "the counted intervals", |window, _| {
        window
            .find(ticket_id(date, &ticket))
            .label()
            .unwrap_or_default()
            .contains("more")
    });
    let line = label_of(cx, handle, ticket_id(date, &ticket));
    assert!(
        line.contains("+") && line.contains("more"),
        "the row counts what its column does not hold: {line:?}"
    );
}

#[gpui_kit::test]
fn tickets_worked_in_parallel_are_listed_together(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let (date, ticket) = first_ticket(cx, &app_view);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());

    // Two sessions at once on two tickets, on the day the page already shows:
    // the user's own case, "several tickets can be worked in parallel".
    let (start, end) = (in_day(date, 5), in_day(date, 7));
    let _ = &ticket;

    let other = "GAZ-103";
    stage_intervals(
        &services,
        vec![
            WorkInterval {
                ticket: other.to_owned(),
                start,
                end,
                session_id: "ses_parallel".to_owned(),
                machine: "desktop".to_owned(),
            },
            // A second ticket on the other machine, at the same instant.
            WorkInterval {
                ticket: "LOG-22".to_owned(),
                start,
                end,
                session_id: "ses_parallel_2".to_owned(),
                machine: "zbook".to_owned(),
            },
        ],
    );

    wait_for_ui(cx, handle, "the parallel tickets", |window, _| {
        window.try_find(ticket_id(date, other)).is_some()
            && window.try_find(ticket_id(date, "LOG-22")).is_some()
    });

    // Both are listed on the same day, each with its own line and lane, and
    // the day's total is their sum (Full attribution, spec 05 §6 step 6) with
    // the day's wall clock beside it, which is smaller (spec 11 §1).
    for identifier in [other, "LOG-22"] {
        assert!(shows(cx, handle, lane_id(date, identifier)));
        let line = label_of(cx, handle, ticket_id(date, identifier));
        assert!(line.starts_with(identifier), "{line:?}");
    }
    let day = label_of(cx, handle, day_id(date));
    assert!(day.contains('h'), "{day:?}");
    assert!(
        day.contains("wall"),
        "the two tickets overlap, so the day's total is a sum of shares and the \
         clock has to be shown beside it: {day:?}"
    );

    // The machine filter takes the rows of the other machine with it.
    cx.update_window(handle, |_, window, cx| {
        window.click(
            (ElementId::from("worklog-machine"), "desktop".to_owned()),
            cx,
        );
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the desktop only", |window, _| {
        window.try_find(ticket_id(date, other)).is_some()
            && window.try_find(ticket_id(date, "LOG-22")).is_none()
    });
    assert!(
        shows(cx, handle, ticket_id(date, other)),
        "the machine of the filter stays"
    );
}

#[gpui_kit::test]
fn the_range_and_the_search_filter_the_page(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let (date, _ticket) = first_ticket(cx, &app_view);
    let this_week = label_of(cx, handle, RANGE_LABEL_ID);

    // The picker offers the presets of spec 14 §Header; "Last week" is the
    // second one, and it is reached through the control itself.
    cx.update_window(handle, |_, window, cx| {
        window.click(RANGE_ID, cx);
        window.click(("preset", 1usize), cx);
    })
    .expect("window update");

    wait_for_ui(cx, handle, "last week", |window, _| {
        let label = window
            .find(RANGE_LABEL_ID)
            .label()
            .unwrap_or_default()
            .to_owned();
        label != this_week && window.try_find(day_id(date)).is_none()
    });
    let last_week = label_of(cx, handle, RANGE_LABEL_ID);
    assert_ne!(last_week, this_week);
    assert!(
        !shows(cx, handle, day_id(date)),
        "the day of this week is not in last week any more"
    );

    // The search keeps a ticket whose identifier matches and drops the rest.
    cx.update_window(handle, |_, window, cx| {
        window.click(SEARCH_ID, cx);
        window.input(NO_TICKET, cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the empty state", |window, _| {
        window.try_find(EMPTY_ID).is_some()
    });
    assert!(
        !shows(cx, handle, DAYS_ID),
        "nothing matches {NO_TICKET}: the day list is not drawn"
    );

    // Clearing the filters brings the days back.
    cx.update_window(handle, |_, window, cx| {
        window.click("worklog-clear-filters", cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the days again", |window, _| {
        window.try_find(DAYS_ID).is_some()
    });
}

#[gpui_kit::test]
fn the_empty_state_is_truthful_and_reachable(cx: &mut TestAppContext) {
    let (handle, _app_view) = open_worklog(cx);

    // A range no report covers: "Last month" is a preset of the control, and
    // the demo history stops three weeks before the demo instant.
    cx.update_window(handle, |_, window, cx| {
        window.click(RANGE_ID, cx);
        window.click(("preset", 3usize), cx);
    })
    .expect("window update");

    wait_for_ui(cx, handle, "the empty state", |window, _| {
        window.try_find(EMPTY_ID).is_some()
    });
    assert!(
        !shows(cx, handle, DAYS_ID),
        "no day is listed for a month without reports"
    );
    assert!(
        !shows(cx, handle, TOTAL_ID),
        "and no total claims there was work"
    );

    let empty = label_of(cx, handle, EMPTY_ID);
    assert!(
        empty.contains("No work report") && empty.contains("Settings"),
        "the empty state says what is missing and where reports come from: {empty:?}"
    );
}

#[gpui_kit::test]
fn ignored_signals_are_explained_on_the_day(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let (date, ticket) = first_ticket(cx, &app_view);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());

    // Inside the window the page shows for that day.
    let at = in_day(date, 5);
    let _ = &ticket;

    // A marker of a ticket the cache does not know, and a cheap mention of a
    // cached ticket that was not worked on that day: the rules ignore both,
    // and the page says why (spec 14 §Ticket detail).
    // A cached ticket no session ever worked on: it cannot be one of the
    // day's tickets, so its mention cannot end up in the ticket detail.
    let known_ticket = {
        let db = services.database().clone();
        futures::executor::block_on(services.spawn(async move {
            let worked: HashSet<String> = repo::worklog::intervals(&db)
                .await?
                .into_iter()
                .map(|interval| interval.ticket)
                .collect();
            let issues = repo::issues::list(&db).await?;
            issues
                .into_iter()
                .map(|issue| issue.identifier)
                .find(|identifier| !worked.contains(identifier))
                .ok_or_else(|| anyhow::anyhow!("an issue without work history"))
        }))
        .expect("the query task runs")
        .expect("an issue loads")
    };

    stage_events(
        &services,
        vec![
            activity("ses_unknown", at),
            marker(NO_TICKET, "ses_unknown", at, 0.85),
            marker(
                &known_ticket,
                "ses_mention",
                at + chrono::Duration::hours(1),
                0.4,
            ),
        ],
    );

    wait_for_ui(cx, handle, "the ignored signals", |window, _| {
        window.try_find(ignored_id(date)).is_some()
    });

    // Closed by default: the list explains the work, it is not the work
    // (spec 14 §Day list). Its header counts the signals.
    let signal = (
        ElementId::from("worklog-ignored-signal"),
        format!("{date}/0"),
    );
    assert!(
        !shows(cx, handle, signal.clone()),
        "the signals stay closed until the user asks for them"
    );
    let toggle = label_of(cx, handle, ignored_toggle_id(date));
    assert!(
        toggle.contains("Ignored signals") && toggle.contains('2'),
        "the header counts the signals it hides: {toggle:?}"
    );

    cx.update_window(handle, |_, window, cx| {
        window.click(ignored_toggle_id(date), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the opened list", |window, _| {
        window.try_find(signal.clone()).is_some()
    });

    let unknown = label_of(
        cx,
        handle,
        (
            ElementId::from("worklog-ignored-signal"),
            format!("{date}/0"),
        ),
    );
    let mention = label_of(
        cx,
        handle,
        (
            ElementId::from("worklog-ignored-signal"),
            format!("{date}/1"),
        ),
    );
    assert!(
        unknown.contains(NO_TICKET) && unknown.contains("not cached"),
        "the unknown ticket says so: {unknown:?}"
    );
    assert!(
        mention.contains(&known_ticket) && mention.contains("confidence"),
        "the cheap mention says what stopped it: {mention:?}"
    );
    assert!(
        unknown.contains("0.85") && unknown.contains("user_intent"),
        "the signal carries what the detector said: {unknown:?}"
    );
    assert!(
        unknown.contains("implement"),
        "and the excerpt it decided on: {unknown:?}"
    );
}

/// The signals of the selected ticket are the same closed list the days show
/// (spec 14 §Day list): one line each, opened on demand.
#[gpui_kit::test]
fn the_signals_of_a_ticket_stay_closed_until_asked_for(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let (date, ticket) = first_ticket(cx, &app_view);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());

    // A cheap mention of a ticket the day worked on: the rules ignore it, and
    // it belongs to that ticket's detail, not to the day (spec 14 §Ticket
    // detail).
    stage_events(
        &services,
        vec![marker(&ticket, "ses_detail", in_day(date, 5), 0.4)],
    );

    let toggle = (
        ElementId::from("worklog-detail-ignored-toggle"),
        ticket.clone(),
    );
    let line = (
        ElementId::from("worklog-detail-ignored"),
        format!("{ticket}/0"),
    );
    cx.update_window(handle, |_, window, cx| {
        window.click(ticket_id(date, &ticket), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the ticket's ignored signals", |window, _| {
        window.try_find(toggle.clone()).is_some()
    });

    // Closed by default, and the header counts what it hides.
    assert!(
        !shows(cx, handle, line.clone()),
        "the signals stay closed until the user asks for them"
    );
    let header = label_of(cx, handle, toggle.clone());
    assert!(
        header.contains("Ignored signals") && header.contains('1'),
        "the header counts the signals it hides: {header:?}"
    );

    cx.update_window(handle, |_, window, cx| {
        window.click(toggle.clone(), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the opened list", |window, _| {
        window.try_find(line.clone()).is_some()
    });
    let signal = label_of(cx, handle, line);
    assert!(
        signal.contains(&ticket) && signal.contains("confidence"),
        "the signal says which ticket and what stopped it: {signal:?}"
    );
}

#[gpui_kit::test]
fn a_marker_two_workspaces_claim_names_them(cx: &mut TestAppContext) {
    let (handle, app_view) = open_worklog(cx);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());

    // A second workspace claims a demo ticket, and a confident marker names
    // it: the identifier resolves to no issue, so the ingestion derives no
    // interval and the page must say why instead of hiding the marker
    // (`docs/spec/13-multi-account.md`, spec 14 §Ignored signals).
    let undo = autosched_app::shots::ambiguous_ticket(&services);
    services.notify(DataChanged::Work);

    // Five minutes before the demo instant, on the day the page's default
    // range has: the rules see the marker there, not work.
    let at = autosched_app::demo::now() - chrono::Duration::minutes(5);
    let date = autosched_core::day::day_of(
        at,
        autosched_core::day::DayBoundary::default(),
        chrono_tz::Europe::Madrid,
    );

    wait_for_ui(cx, handle, "the ambiguous signal", |window, _| {
        window.try_find(ignored_id(date)).is_some()
    });

    // The signals are closed until the user opens them (spec 14 §Day list).
    cx.update_window(handle, |_, window, cx| {
        window.click(ignored_toggle_id(date), cx);
    })
    .expect("window update");
    wait_for_ui(cx, handle, "the opened signal", |window, _| {
        window
            .try_find((
                ElementId::from("worklog-ignored-signal"),
                format!("{date}/0"),
            ))
            .is_some()
    });

    let signal = label_of(
        cx,
        handle,
        (
            ElementId::from("worklog-ignored-signal"),
            format!("{date}/0"),
        ),
    );
    assert!(
        signal.contains("ambiguous between Demo workspace and Personal workspace"),
        "the signal names the workspaces that claim the identifier: {signal:?}"
    );
    assert!(
        !signal.contains("not cached"),
        "and does not read as a missing ticket: {signal:?}"
    );

    undo(&services);
}
