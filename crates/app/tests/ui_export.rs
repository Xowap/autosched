//! UI integration tests for the Export to Everhour preview
//! (`docs/spec/11-everhour-export.md` §3b, `docs/spec/13-multi-account.md`,
//! `docs/spec/09-testing.md` §UI integration tests).
//!
//! ```text
//! cargo test -p autosched-app --features test-support --test ui_export
//! ```
//!
//! The tests drive the production shell and the real preview window over the
//! demo dataset, with the demo's `FakeEverhour` as the account: opening the
//! window from the title bar, checking that every day's status follows the work
//! reports and what Everhour already holds, changing the range, scrolling to a
//! day and selecting it, and applying — after which the days it posted read
//! `Already in Everhour`, because a posted date is no longer empty.

#![cfg(feature = "test-support")]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;

use autosched_app::app_view::{AppView, EXPORT_ID};
use autosched_app::demo;
use autosched_app::export::{
    APPLY_ID, DAYS_ID, DETAIL_ID, EXPORT_WINDOW_ID, ExportWindow, RANGE_ID, account_toggle_id,
    day_id, dropped_id, lane_id, legend_id, timeline_id,
};
use autosched_app::jobs::{FakeBackup, FakeJobClients, JobId};
use autosched_app::services::{DataChanged, Services};
use autosched_app::shell::status_row_id;
use autosched_app::testing::{demo_services_with, wait_for_ui};
use autosched_app::views::range::{DateRange, RangePreset};
use autosched_core::clock::FixedClock;
use autosched_core::day::{self, DayBoundary};
use autosched_core::export::allocate;
use autosched_core::worklog::{WorkInterval, format_minutes, merge_by_ticket};
use autosched_db::repo;
use autosched_everhour::{DayStatus, DropReason, ExportApi, ExportPlan};
use chrono::{DateTime, NaiveDate};
use chrono_tz::Tz;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, Entity, TestAppContext};

/// The demo dataset's time zone (`demo::settings`).
fn tz() -> Tz {
    chrono_tz::Europe::Madrid
}

/// The services of the demo dataset whose Everhour account is `everhour`, so a
/// test can read what the export posted.
fn demo_with(everhour: Arc<dyn ExportApi>) -> Services {
    let clients = Arc::new(
        FakeJobClients::new(
            // Nothing answers Linear: no test reaches a network.
            "http://127.0.0.1:9/graphql",
            Arc::new(FakeBackup::new(
                std::path::PathBuf::from("/nonexistent/autosched.db"),
                Arc::new(FixedClock::new(demo::now())),
            )),
        )
        .with_everhour(everhour),
    );
    demo_services_with(clients)
}

/// The accessible name of an element, after a frame.
fn label_of(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<ElementId>) -> String {
    let id = id.into();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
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

/// Open the demo shell and the preview window through the title-bar action
/// (spec 12 §1, spec 11 §3b).
fn open_preview(
    cx: &mut TestAppContext,
    everhour: Arc<dyn ExportApi>,
) -> (
    AnyWindowHandle,
    AnyWindowHandle,
    Entity<AppView>,
    Entity<ExportWindow>,
) {
    open_preview_with(cx, everhour, |_| {})
}

/// The same, with `stage` run once the shell is up and before the preview
/// opens: a test that needs more than the demo's own accounts gives them to the
/// running app here.
fn open_preview_with(
    cx: &mut TestAppContext,
    everhour: Arc<dyn ExportApi>,
    stage: impl FnOnce(&Services),
) -> (
    AnyWindowHandle,
    AnyWindowHandle,
    Entity<AppView>,
    Entity<ExportWindow>,
) {
    let (handle, app_view) = autosched_app::testing::open_app(demo_with(everhour), cx);
    stage(&cx.read_entity(&app_view, |view, _| view.services().clone()));

    // The action exists only while an Everhour account is configured
    // (spec 12 §1): the runner publishes the job set on its own task, so the
    // first frames do not carry it.
    wait_for_ui(cx, handle, "the Export to Everhour action", |window, _| {
        window.try_find(EXPORT_ID).is_some()
    });
    cx.update_window(handle, |_, window, cx| window.click(EXPORT_ID, cx))
        .expect("window update");

    let (export, weak) = cx
        .read_entity(&app_view, |view, _| view.export_window())
        .expect("the title-bar action opened the preview window");
    let preview = weak.upgrade().expect("the preview window is alive");
    (handle, export, app_view, preview)
}

/// Wait for the preview to hold its plan.
fn plan_of(
    cx: &mut TestAppContext,
    export: AnyWindowHandle,
    preview: &Entity<ExportWindow>,
) -> ExportPlan {
    wait_for_ui(cx, export, "the plan of the range", |window, cx| {
        window.render_frame(cx);
        preview.read(cx).is_loaded()
    });
    cx.read_entity(preview, |view, _| {
        view.export_plan().cloned().expect("the plan is loaded")
    })
}

/// The days of the demo's last week that carry work, with their tickets and
/// the minutes the allocation gives them, read from the work intervals the
/// pipeline stored (spec 11 §1).
fn worked_days(services: &Services) -> BTreeMap<NaiveDate, Vec<(String, u32)>> {
    let range = RangePreset::LastWeek.dates(demo::now(), tz());
    allocate_range(services, range)
}

/// The days of `range` that carry work, with their tickets and minutes.
fn allocate_range(
    services: &Services,
    range: DateRange,
) -> BTreeMap<NaiveDate, Vec<(String, u32)>> {
    let boundary = DayBoundary::default();
    let tz = tz();
    let (start, end) = day::range_window(range.from, range.to, boundary, tz)
        .expect("the range has a window at 04:00");
    let intervals = on_db(services, {
        let db = services.database().clone();
        async move { repo::worklog::intervals_between(&db, start, end).await }
    })
    .expect("the intervals load");

    allocate(
        &merge_by_ticket(&intervals),
        range.from,
        range.to,
        boundary,
        tz,
    )
    .expect("the range has a window at 04:00")
    .into_iter()
    .map(|allocation| (allocation.date, allocation.entries))
    .collect()
}

/// Run one task on the app's own runtime and wait for its result.
fn on_db<T: Send + 'static>(
    services: &Services,
    work: impl Future<Output = T> + Send + 'static,
) -> T {
    futures::executor::block_on(services.spawn(work)).expect("the task runs to the end")
}

#[gpui_kit::test]
fn the_title_bar_opens_the_preview_and_plans_the_last_week(cx: &mut TestAppContext) {
    let everhour = Arc::new(demo::everhour());
    let (handle, export, _app_view, preview) = open_preview(cx, everhour);
    let plan = plan_of(cx, export, &preview);

    // The window is the preview of spec 11 §3b, with its range control.
    assert!(shows(cx, export, EXPORT_WINDOW_ID));
    assert!(shows(cx, export, RANGE_ID));

    // Its default range is the one the export's presets start with: last week.
    let last_week = RangePreset::LastWeek.dates(demo::now(), tz());
    assert_eq!(plan.from, last_week.from);
    assert_eq!(
        plan.to, last_week.to,
        "today is Sunday: last week ends yesterday"
    );
    for date in last_week.days() {
        assert!(
            shows(cx, export, day_id(date)),
            "the plan lists every started day of the range: {date} is missing"
        );
    }
    assert!(
        !shows(cx, export, day_id(demo::date())),
        "a day that has not started is not in the plan"
    );

    // The export has its status row while an Everhour account is configured
    // (spec 12 §1), and the main window keeps its own page.
    wait_for_ui(cx, handle, "the Export to Everhour row", |window, _| {
        window
            .try_find(status_row_id(JobId::EverhourExport))
            .is_some()
    });
    assert!(shows(cx, handle, EXPORT_ID));
    assert!(
        !shows(cx, export, EXPORT_ID),
        "the preview is not the shell"
    );
}

/// Every day's status is a fact about Everhour and about the clock, never a
/// guess: the test derives what each day must say from the work intervals in
/// the database and from the dates the fake account already holds.
#[gpui_kit::test]
fn every_day_says_what_will_happen_to_it(cx: &mut TestAppContext) {
    let everhour = Arc::new(demo::everhour());
    let (_handle, export, app_view, preview) = open_preview(cx, everhour);
    let plan = plan_of(cx, export, &preview);

    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    let worked = worked_days(&services);
    assert!(!worked.is_empty(), "the demo work history covers last week");

    for day in &plan.days {
        let label = label_of(cx, export, day_id(day.date));
        let expected = if day.date >= demo::date() {
            DayStatus::Today
        } else if demo::everhour_filled().contains(&day.date) {
            DayStatus::AlreadyFilled
        } else if day
            .accounts
            .iter()
            .any(|account| account.status == DayStatus::WillExport)
        {
            DayStatus::WillExport
        } else {
            DayStatus::NothingHere
        };
        assert_eq!(
            day.accounts
                .iter()
                .map(|account| account.status)
                .collect::<Vec<_>>(),
            vec![expected],
            "the plan of {} is {expected:?}",
            day.date
        );
        assert!(
            label.contains(status_words(expected)),
            "the row of {} says {:?}: {label:?}",
            day.date,
            status_words(expected)
        );
        assert!(
            label.contains(&format_minutes(i64::from(day.wall_minutes))),
            "the row of {} shows its wall clock: {label:?}",
            day.date
        );
        let worked_here = worked.contains_key(&day.date);
        assert_eq!(
            day.wall_minutes > 0,
            worked_here,
            "the wall clock is the work the reports hold for {}",
            day.date
        );
    }

    // A day the work reports cover and Everhour does not hold: it will be
    // exported, and its entries add up to its wall clock (spec 11 §1 step 5).
    let exported = plan
        .days
        .iter()
        .find(|day| day.will_export())
        .expect("a day of last week is empty in Everhour and carries work");
    let minutes: u32 = exported
        .accounts
        .iter()
        .flat_map(|account| account.entries.iter())
        .map(|entry| entry.minutes)
        .sum();
    assert_eq!(minutes, exported.wall_minutes);
    assert!(
        !exported.accounts[0].entries.is_empty(),
        "a day that will be exported has entries"
    );

    // The demo dataset holds tickets the Everhour account does not have
    // (`demo::NOT_IN_EVERHOUR`), and last week's work covers one of them: the
    // preview says so instead of posting or hiding the time (spec 11 §3).
    assert!(
        plan.days.iter().any(|day| !day.dropped.is_empty()),
        "the demo work history reports a ticket that is not in Everhour"
    );

    // The tickets the demo's Everhour account does not hold are reported, never
    // posted, and their time is not given to another ticket (spec 11 §3).
    for day in &plan.days {
        for dropped in &day.dropped {
            assert_eq!(dropped.reason, DropReason::NotInEverhour);
            assert!(dropped.minutes > 0, "only time that exists is dropped");
            assert!(
                worked.get(&day.date).is_some_and(|tickets| tickets
                    .iter()
                    .any(|(ticket, _)| ticket == &dropped.ticket)),
                "{} was dropped on {} but carries no work there",
                dropped.ticket,
                day.date
            );
            assert!(
                day.accounts
                    .iter()
                    .flat_map(|account| account.entries.iter())
                    .all(|entry| entry.ticket != dropped.ticket),
                "{} is posted nowhere",
                dropped.ticket
            );
        }
    }
}

/// What a status says in the interface (spec 11 §3b).
fn status_words(status: DayStatus) -> &'static str {
    match status {
        DayStatus::WillExport => "Will export",
        DayStatus::AlreadyFilled => "Already in Everhour",
        DayStatus::Today => "Today — not exported",
        DayStatus::NothingHere => "Nothing in Everhour",
    }
}

/// The range control replans: another preset shows the days of that range.
#[gpui_kit::test]
fn changing_the_range_replans(cx: &mut TestAppContext) {
    let everhour = Arc::new(demo::everhour());
    let (_handle, export, _app_view, preview) = open_preview(cx, everhour);
    let first = plan_of(cx, export, &preview);

    // "This month" is the second preset of the export's control (spec 11 §3b).
    let this_month = RangePreset::ThisMonth.dates(demo::now(), tz());
    cx.update_window(export, |_, window, cx| {
        window.click(RANGE_ID, cx);
        window.click(("preset", 1usize), cx);
    })
    .expect("window update");

    wait_for_ui(cx, export, "the month", |window, cx| {
        window.render_frame(cx);
        preview.read(cx).is_loaded() && window.try_find(day_id(this_month.from)).is_some()
    });
    let plan = cx.read_entity(&preview, |view, _| {
        view.export_plan().cloned().expect("the plan is loaded")
    });
    assert_eq!(plan.from, this_month.from);
    assert_eq!(
        plan.to,
        demo::date(),
        "the plan stops at the current day, which is never exported"
    );
    assert_ne!(
        (first.from, first.to),
        (plan.from, plan.to),
        "the range really changed"
    );
    assert_eq!(
        plan.accounts.len(),
        1,
        "the demo has one Everhour account: the days are not grouped by name"
    );
    assert!(
        shows(cx, export, day_id(this_month.from)),
        "the first day of the month is listed"
    );
}

/// Scrolling to a day and selecting it shows its timeline: the continuous
/// segments as bars over the day window (spec 11 §3b).
#[gpui_kit::test]
fn selecting_a_day_shows_its_timeline(cx: &mut TestAppContext) {
    let everhour = Arc::new(demo::everhour());
    let (_handle, export, _app_view, preview) = open_preview(cx, everhour);
    let plan = plan_of(cx, export, &preview);

    // The list scrolls: the last day of the range is reached by scrolling
    // (spec 11 §3b).
    let last = plan.days.last().expect("the plan has days").date;
    cx.update_window(export, |_, window, cx| {
        window.scroll(
            DAYS_ID,
            gpui_kit::ScrollDelta::Lines(gpui_kit::point(0., 8.)),
            cx,
        );
    })
    .expect("window update");
    assert!(shows(cx, export, day_id(last)));

    let day = cx.read_entity(&preview, |view, _| {
        view.first_exported_day().expect("a day will be exported")
    });
    cx.update_window(export, |_, window, cx| {
        window.click(day_id(day), cx);
    })
    .expect("window update");

    wait_for_ui(cx, export, "the timeline of the day", |window, cx| {
        window.render_frame(cx);
        window.try_find(timeline_id(day)).is_some()
    });
    assert_eq!(
        cx.read_entity(&preview, |view, _| view.selected_day()),
        Some(day)
    );
    assert!(
        shows(cx, export, lane_id(day, 0)),
        "the timeline draws the first continuous segment of the day"
    );
    assert!(shows(cx, export, DETAIL_ID));

    // A day with no work has no segment to draw, and says so.
    let empty = plan
        .days
        .iter()
        .find(|day| day.wall_minutes == 0)
        .expect("the demo did not work every day of last week");
    cx.update_window(export, |_, window, cx| {
        window.click(day_id(empty.date), cx);
    })
    .expect("window update");
    assert!(
        shows(cx, export, DETAIL_ID) && !shows(cx, export, lane_id(empty.date, 0)),
        "a day without work has no segment"
    );
}

/// A day Everhour already holds says what was done on it: the detail pane reads
/// the day's own allocation, so a ticket never reads `0m` because the day will
/// not be posted (spec 11 §3b, AGENTS.md "No fake UI").
#[gpui_kit::test]
fn a_day_already_in_everhour_still_shows_what_was_done(cx: &mut TestAppContext) {
    let everhour = Arc::new(demo::everhour());
    let (_handle, export, app_view, preview) = open_preview(cx, everhour);
    let plan = plan_of(cx, export, &preview);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());

    let filled = plan
        .days
        .iter()
        .find(|day| {
            day.accounts
                .iter()
                .any(|account| account.status == DayStatus::AlreadyFilled)
        })
        .expect("the demo filled days of last week");
    assert!(
        filled
            .accounts
            .iter()
            .all(|account| account.entries.is_empty()),
        "a day that is not exported lists no entry to post"
    );

    let allocated = worked_days(&services);
    let expected = allocated
        .get(&filled.date)
        .expect("the day Everhour holds carries work");

    cx.update_window(export, |_, window, cx| {
        window.click(day_id(filled.date), cx);
    })
    .expect("window update");

    let mut total = 0;
    for (ticket, minutes) in expected {
        assert_eq!(
            label_of(cx, export, legend_id(filled.date, ticket)),
            format!("{ticket} {}", format_minutes(i64::from(*minutes))),
            "the day's timeline legend reads the ticket's real time"
        );
        total += minutes;
    }
    assert_eq!(
        total, filled.wall_minutes,
        "and the tickets add up to the day's wall clock (spec 11 §1 step 5)"
    );
}

/// The ticket the several-accounts test puts work on: any ticket both accounts
/// hold is flagged for it, and this one is on the plan's second day.
const TICKED_TICKET: &str = "LOG-41";

/// A ticket that several Everhour accounts hold is exported only to the account
/// the user ticked for it, and to none by default
/// (`docs/spec/13-multi-account.md`, spec 11 §3b) — the days are grouped by
/// account, the ticket is flagged, and ticking one posts it there.
#[gpui_kit::test]
fn a_ticket_of_several_accounts_is_exported_where_it_is_ticked(cx: &mut TestAppContext) {
    // A second Everhour account with a key of its own, staged before the preview
    // opens: the fake answers for both, so every ticket of the demo is held by
    // the two of them.
    let mut second = 0;
    let (_handle, export, _app_view, preview) =
        open_preview_with(cx, Arc::new(demo::everhour()), |services| {
            second = on_db(services, {
                let db = services.database().clone();
                async move {
                    let account = repo::accounts::create_everhour(
                        &db,
                        "Second Everhour",
                        autosched_db::settings::DEFAULT_EVERHOUR_BASE_URL,
                        demo::now(),
                    )
                    .await
                    .expect("a second Everhour account");
                    repo::accounts::set_everhour_user(
                        &db,
                        account.id,
                        demo::EVERHOUR_USER_ID,
                        "Rémy",
                    )
                    .await
                    .expect("its user is stored");
                    account.id
                }
            });
            futures::executor::block_on(services.secrets().set(
                &autosched_db::settings::secret::everhour(second),
                "demo-key",
            ))
            .expect("the in-memory store accepts a secret");
            // The account is part of the running app: the runner rebuilds its
            // job set on a settings change (spec 12 §2), which is also what the
            // title-bar action follows from.
            services.notify(DataChanged::Settings);
        });
    let plan = plan_of(cx, export, &preview);
    assert_eq!(plan.accounts.len(), 2, "both accounts are planned");

    // Work on the Tuesday of last week, which Everhour has not filled, written
    // once the app's own jobs have run: the ticket to tick is then on the
    // plan's second day, on screen in the window the preview opens — the list
    // is clipped to its pane and the headless harness cannot scroll it
    // (spec 11 §3b, spec 08 §Layout & balance).
    let tuesday = RangePreset::LastWeek.dates(demo::now(), tz()).from + chrono::Duration::days(1);
    let services = cx.read_entity(&_app_view, |view, _| view.services().clone());
    on_db(&services, {
        let db = services.database().clone();
        let now = services.now();
        async move {
            let mut intervals = repo::worklog::intervals(&db)
                .await
                .expect("the stored intervals");
            let (start, _) =
                day::window(tuesday, DayBoundary::default(), tz()).expect("the day has a window");
            intervals.push(WorkInterval {
                ticket: TICKED_TICKET.to_owned(),
                start: start + chrono::Duration::hours(9),
                end: start + chrono::Duration::hours(10),
                session_id: "ses_export_ticked".to_owned(),
                machine: "zbook".to_owned(),
            });
            repo::worklog::replace_intervals(&db, &intervals, now)
                .await
                .expect("the intervals are written");
        }
    });
    // The preview plans on its own task: a change it follows asks it again
    // (spec 11 §3b).
    services.notify(DataChanged::Issues);
    wait_for_ui(cx, export, "the plan of the staged day", |window, cx| {
        window.render_frame(cx);
        preview.read(cx).export_plan().is_some_and(|plan| {
            plan.days
                .iter()
                .any(|day| day.date == tuesday && !day.dropped.is_empty())
        })
    });

    // A day the two accounts hold and that will not be exported: its ticket is
    // flagged, not posted anywhere, and the accounts it could go to are there to
    // tick.
    let plan = cx
        .read_entity(&preview, |view, _| view.export_plan().cloned())
        .expect("the plan of the staged range is loaded");
    let (date, ticket) = plan
        .days
        .iter()
        .filter(|day| {
            day.accounts
                .iter()
                .all(|account| account.status == DayStatus::NothingHere)
        })
        .find_map(|day| {
            day.dropped
                .iter()
                .find(|dropped| dropped.reason == DropReason::SeveralAccounts)
                .map(|dropped| (day.date, dropped.ticket.clone()))
        })
        .expect("the demo works on tickets both accounts hold");
    assert_eq!(
        date, tuesday,
        "the ticket to tick is on the day the test staged it on"
    );
    assert!(
        shows(cx, export, account_toggle_id(date, &ticket, second)),
        "the account a ticket could go to is tickable"
    );

    // Ticking one account exports the ticket there, and nowhere else.
    cx.update_window(export, |_, window, cx| {
        window.click(account_toggle_id(date, &ticket, second), cx);
    })
    .expect("window update");
    wait_for_ui(
        cx,
        export,
        "the plan of the ticked account",
        |window, cx| {
            window.render_frame(cx);
            // The ticked ticket of that day is posted by the account the user
            // chose — another day of the plan already exports on its own, so the
            // wait has to name this day and this ticket (spec 11 §3b).
            preview.read(cx).export_plan().is_some_and(|plan| {
                plan.days.iter().any(|day| {
                    day.date == date
                        && day.accounts.iter().any(|account| {
                            account.account_id == second
                                && account.entries.iter().any(|entry| entry.ticket == ticket)
                        })
                })
            })
        },
    );

    let plan = cx
        .read_entity(&preview, |view, _| view.export_plan().cloned())
        .expect("the plan is loaded");
    let day = plan
        .days
        .iter()
        .find(|candidate| candidate.date == date)
        .expect("the day is still in the plan");
    let ticked = day
        .accounts
        .iter()
        .find(|account| account.account_id == second)
        .expect("the second account is planned");
    assert_eq!(ticked.status, DayStatus::WillExport);
    assert!(
        ticked.entries.iter().any(|entry| entry.ticket == ticket),
        "the ticked account posts the ticket: {:?}",
        ticked.entries
    );
    assert!(
        day.dropped.iter().all(|dropped| dropped.ticket != ticket),
        "the ticket that was ticked is posted, not flagged"
    );
    assert!(
        day.accounts
            .iter()
            .filter(|account| account.account_id != second)
            .all(|account| account.status == DayStatus::NothingHere),
        "the account that was not ticked exports nothing"
    );
}

/// Applying posts the days and they then read `Already in Everhour`
/// (spec 11 §3 step 4): the export goes through the job runner, so it is in
/// Activity too (spec 12 §1).
#[gpui_kit::test]
fn applying_posts_the_days_and_the_plan_refreshes(cx: &mut TestAppContext) {
    let everhour = Arc::new(demo::everhour());
    let (_handle, export, app_view, preview) = open_preview(cx, everhour.clone());
    let plan = plan_of(cx, export, &preview);

    let to_export: Vec<NaiveDate> = plan
        .days
        .iter()
        .filter(|day| day.will_export())
        .map(|day| day.date)
        .collect();
    assert!(
        !to_export.is_empty(),
        "the demo's last week has days Everhour does not hold"
    );
    let expected: Vec<(NaiveDate, u32)> = plan
        .entries()
        .iter()
        .map(|(date, _account, entry)| (*date, entry.minutes))
        .collect();

    cx.update_window(export, |_, window, cx| {
        window.click(APPLY_ID, cx);
    })
    .expect("window update");

    // The run posts through the port the composition root injected, and the
    // window reloads the plan on the run's own event (spec 11 §3b).
    wait_for_ui(cx, export, "the plan of the posted days", |window, cx| {
        window.render_frame(cx);
        let plan = preview.read(cx).export_plan();
        preview.read(cx).is_loaded()
            && to_export.iter().all(|date| {
                !plan
                    .and_then(|plan| plan.days.iter().find(|day| day.date == *date))
                    .is_some_and(|day| day.will_export())
            })
    });

    let posted: Vec<(NaiveDate, u32)> = everhour
        .records()
        .iter()
        .map(|record| (record.date, record.seconds / 60))
        .collect();
    for (date, minutes) in &expected {
        assert!(
            posted.contains(&(*date, *minutes)),
            "the export posted {minutes}m on {date}: {posted:?}"
        );
    }
    assert!(
        demo::everhour_filled().iter().all(|date| posted
            .iter()
            .any(|(posted, minutes)| posted == date && *minutes == 60)),
        "a day that already had time is never touched"
    );

    // The run is in Activity like every other manual job (spec 12 §1).
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    let runs = on_db(&services, {
        let db = services.database().clone();
        async move { repo::jobs::list(&db, &repo::jobs::RunFilter::new()).await }
    })
    .expect("the runs load");
    assert!(
        runs.iter().any(|run| run.job == JobId::EverhourExport.key()
            && run.trigger == "manual"
            && run.status == repo::jobs::OK
            && run
                .summary_json
                .as_deref()
                .is_some_and(|json| json.contains("exported"))),
        "the export is an Activity run with its summary: {runs:?}"
    );

    // And the days it posted read `Already in Everhour` now, with no entry of
    // theirs left to post.
    for date in &to_export {
        assert!(
            label_of(cx, export, day_id(*date)).contains("Already in Everhour"),
            "the posted day {date} is no longer empty"
        );
    }
}

/// The clock the preview plans with is the injected one: the plan says which
/// day is "today" from [`Services::now`], never from the wall clock.
#[gpui_kit::test]
fn the_current_day_follows_the_injected_clock(cx: &mut TestAppContext) {
    let everhour = Arc::new(demo::everhour());
    let (_handle, export, _app_view, preview) = open_preview(cx, everhour);
    let plan = plan_of(cx, export, &preview);

    let now: DateTime<chrono::Utc> = demo::now();
    let today = now.with_timezone(&tz()).date_naive();
    assert_eq!(today, demo::date());
    assert_eq!(
        plan.days
            .iter()
            .filter(|day| day.date >= today)
            .map(|day| day.date)
            .collect::<Vec<_>>(),
        Vec::<NaiveDate>::new(),
        "last week ends before the demo instant"
    );
}

/// A day of many tickets nothing posts is one line that counts them, not one
/// line each (T29, spec 11 §3b).
#[gpui_kit::test]
fn a_day_of_unposted_tickets_folds_into_one_line(cx: &mut TestAppContext) {
    let everhour = Arc::new(demo::everhour());
    let (_handle, export, app_view, preview) = open_preview(cx, everhour);
    plan_of(cx, export, &preview);

    // Six tickets no account holds, on the Tuesday of last week (a day the
    // demo's own history leaves empty), written once the app's jobs have run.
    let tuesday = RangePreset::LastWeek.dates(demo::now(), tz()).from + chrono::Duration::days(1);
    let services = cx.read_entity(&app_view, |view, _| view.services().clone());
    on_db(&services, {
        let db = services.database().clone();
        let now = services.now();
        async move {
            let mut intervals = repo::worklog::intervals(&db)
                .await
                .expect("the stored intervals");
            let (start, _) =
                day::window(tuesday, DayBoundary::default(), tz()).expect("the day has a window");
            for (index, minutes) in (0..6).map(|index| (index, 20 + index * 5)) {
                intervals.push(WorkInterval {
                    ticket: format!("REMY-45{}", index + 1),
                    start: start + chrono::Duration::hours(9 + index),
                    end: start
                        + chrono::Duration::hours(9 + index)
                        + chrono::Duration::minutes(minutes),
                    session_id: format!("ses_export_unposted_{index}"),
                    machine: "zbook".to_owned(),
                });
            }
            repo::worklog::replace_intervals(&db, &intervals, now)
                .await
                .expect("the intervals are written");
        }
    });
    services.notify(DataChanged::Issues);
    wait_for_ui(cx, export, "the plan of the unposted day", |window, cx| {
        window.render_frame(cx);
        preview.read(cx).export_plan().is_some_and(|plan| {
            plan.days.iter().any(|day| {
                day.date == tuesday
                    && day
                        .dropped
                        .iter()
                        .filter(|dropped| dropped.reason == DropReason::NotInEverhour)
                        .count()
                        == 6
            })
        })
    });

    let line = label_of(cx, export, dropped_id(tuesday, DropReason::NotInEverhour));
    // The line the pane holds is the shortened one (unit-tested in the page),
    // and its name carries every ticket: a reader who is not looking at the
    // ellipsis still hears what nothing posts.
    assert!(
        line.starts_with("not in Everhour:"),
        "the line names the reason: {line:?}"
    );
    for index in 1..=6 {
        assert!(
            line.contains(&format!("REMY-45{index}")),
            "every unposted ticket is named: {line:?}"
        );
    }
}
