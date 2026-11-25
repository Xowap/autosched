//! Headless GPU screenshots of the real shell (spec 09, "Screenshots for
//! visual review").
//!
//! The binary `src/bin/autosched_shots.rs` only parses arguments; everything
//! that decides *what* is rendered lives here, so the page tasks extend the
//! scenario list next to the shell they render.
//!
//! A screenshot uses the same `AppView` and the same window options as the live
//! binary, captured through GPUI's offscreen WGPU renderer. The headless test
//! platform fixes its window scale factor at 2.0 and exposes no way to change
//! it (spec 09 asks for scale 1 and 2; a scale-1 window would paint a 1280×800
//! scene into the corner of a 2560×1600 image), so each PNG covers the
//! 1280×800 window at 2560×1600 device pixels.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use autosched_core::sequence;
use autosched_core::worklog::{
    EventKind, IntervalTuning, MarkerSource, WORK_EVENT_VERSION, WorkEvent, WorkInterval,
};
use autosched_db::repo;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::{TestEventExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, HeadlessAppContext, MouseButton, Pixels,
    ScrollDelta, Window, point, px,
};

use crate::app_view::AppView;
use crate::data::{Dataset, RowId};
use crate::demo;
use crate::export::{EXPORT_WINDOW_ID, ExportWindow};
use crate::services::Services;
use crate::settings::window::AccountKind;
use crate::settings::{SETTINGS_WINDOW_ID, SettingsSection, SettingsWindow};
use crate::shell::panes::Screen;
use crate::shell::{Page, nav_id};
use crate::views::activity;
use crate::views::buckets::{TREE_ID, bucket_row_id, quarter_point, sequence_row_id};
use crate::views::range::RangePreset;
use crate::views::schedule::{HIDE_PICKS_ID, LOADING_ID, TUNE_ID, WORKING_NOW_ID, pick_id};
use crate::views::triage::{ASSIGN_BUCKET_ID, EMPTY_ID, row_id};
use crate::views::worklog;
use crate::window;

/// What a scenario waits for before it is driven: whether the page already
/// shows what `drive` acts on.
type Ready = fn(&mut Window, &mut App, &Entity<AppView>) -> bool;

/// Undoes the [`Scenario::setup`] it came from.
pub type Undo = Box<dyn FnOnce(&Services)>;

/// One screenshot: the page it shows, what it needs staged, and what it does to
/// that page before the capture.
#[derive(Clone, Copy, Debug)]
pub struct Scenario {
    name: &'static str,
    /// The page the shot is about. The run shows it before waiting for `ready`,
    /// so `drive` only acts on what is already on screen.
    page: Page,
    /// Writes the dataset the shot needs, and returns how to undo it: the
    /// scenarios of a run share one demo database, so a shot that stages data
    /// puts it back for the ones that follow.
    setup: Option<fn(&Services) -> Undo>,
    /// Whether the page already shows what `drive` acts on. Leaving this `None`
    /// means it is ready as soon as it is shown.
    ready: Option<Ready>,
    /// What the scenario does to the page, once it is ready.
    drive: fn(&mut Window, &mut App, &Entity<AppView>),
}

impl Scenario {
    /// The scenario's name, as used by `--scenario` and in file names.
    pub fn name(&self) -> &'static str {
        self.name
    }
}

/// A scenario whose shot is its page exactly as it opens needs no interaction.
fn nothing(_: &mut Window, _: &mut App, _: &Entity<AppView>) {}

/// Every scenario, in output order.
///
/// T01 rendered one scenario per page while the page views were empty shells;
/// the page tasks added the interaction scenarios of their own page beside them,
/// and T20 added the shell itself.
pub fn scenarios() -> &'static [Scenario] {
    static SCENARIOS: &[Scenario] = &[
        // The shell of spec 12 §1 around the page it opens on: the title bar,
        // the sidebar with the Triage count, and the page header. The pointer
        // rests on another destination, so the selected and the hovered item
        // are both visible in one frame.
        Scenario {
            name: "shell",
            page: Page::Triage,
            setup: None,
            ready: Some(triage_loaded),
            drive: |window, cx, _| {
                window.hover(nav_id(Page::Buckets), cx);
            },
        },
        Scenario {
            name: "triage",
            page: Page::Triage,
            setup: None,
            ready: Some(triage_loaded),
            drive: nothing,
        },
        Scenario {
            name: "triage-assign-open",
            page: Page::Triage,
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
            page: Page::Triage,
            setup: Some(unplace_food_home),
            ready: Some(triage_loaded),
            drive: |window, cx, _| {
                window.click(row_id(NESTED_TRIAGE), cx);
            },
        },
        // A snoozed ticket (spec 03 §Snoozed tickets): the row and details pane
        // carry the label until the next working morning, and the quick action
        // offers **Unsnooze**.
        Scenario {
            name: "triage-snoozed",
            page: Page::Triage,
            setup: Some(snoozed_triage),
            ready: Some(triage_loaded),
            drive: |window, cx, _| {
                window.click(row_id(WORKING_TRIAGE), cx);
            },
        },
        // The work in progress of spec 08 §Quick actions: the manual marker of
        // a ticket makes its row carry the tag, its details pane offer **Stop
        // working**, and the status panel say what is being worked on now.
        Scenario {
            name: "triage-working",
            page: Page::Triage,
            setup: Some(work_in_progress),
            ready: Some(triage_loaded),
            drive: |window, cx, _| {
                window.click(row_id(WORKING_TRIAGE), cx);
            },
        },
        // The work the user declared himself, seen from the Scheduling page
        // (spec 08 §Quick actions): the banner names the ticket and since when.
        Scenario {
            name: "schedule-declared-working",
            page: Page::Schedule,
            setup: Some(work_in_progress),
            ready: Some(|window, _, _| window.try_find(WORKING_NOW_ID).is_some()),
            drive: nothing,
        },
        // Two connected Linear workspaces (spec 13): the rows tag the account
        // each ticket comes from while more than one is configured.
        Scenario {
            name: "triage-accounts",
            page: Page::Triage,
            setup: Some(two_accounts),
            ready: Some(triage_loaded),
            drive: nothing,
        },
        // The Work buckets tree, its drag highlight and its two inspectors
        // (spec 09 §Screenshots).
        Scenario {
            name: "buckets",
            page: Page::Buckets,
            setup: None,
            ready: Some(buckets_loaded),
            drive: nothing,
        },
        Scenario {
            name: "buckets-drag-over",
            page: Page::Buckets,
            // Holding a drag for the capture ends with a drop when the run
            // releases the pointer; the placements go back afterwards.
            setup: Some(keep_placements),
            ready: Some(buckets_loaded),
            drive: show_buckets_drag_over,
        },
        // A drag on the lower quarter of a row: the insertion line that shows
        // where the row lands in the queue (spec 08 §Work buckets).
        Scenario {
            name: "buckets-reorder",
            page: Page::Buckets,
            setup: Some(keep_placements),
            ready: Some(buckets_loaded),
            drive: show_buckets_reorder,
        },
        Scenario {
            name: "buckets-inspector-bucket",
            page: Page::Buckets,
            setup: None,
            ready: Some(buckets_loaded),
            drive: |window, cx, app_view| select_bucket(window, cx, app_view, "Clients"),
        },
        Scenario {
            name: "buckets-inspector-sequence",
            page: Page::Buckets,
            setup: None,
            ready: Some(buckets_loaded),
            drive: |window, cx, app_view| select_sequence(window, cx, app_view, "KFF-300"),
        },
        // A live sequence whose members were closed days or months ago
        // (spec 08 §Work buckets): the recently done one is shown, the old one
        // and its subtree are not.
        Scenario {
            name: "buckets-inspector-closed",
            page: Page::Buckets,
            setup: None,
            ready: Some(buckets_loaded),
            drive: |window, cx, app_view| select_sequence(window, cx, app_view, "REMY-20"),
        },
        // The same two workspaces on the tree (spec 13): the tag on the
        // sequence rows, including the members of the selected sequence.
        Scenario {
            name: "buckets-accounts",
            page: Page::Buckets,
            setup: Some(two_accounts),
            ready: Some(buckets_loaded),
            drive: |window, cx, app_view| select_sequence(window, cx, app_view, "KFF-300"),
        },
        Scenario {
            name: "schedule",
            page: Page::Schedule,
            setup: None,
            ready: Some(schedule_loaded),
            drive: nothing,
        },
        // The top-picks column with two cards: the strategies that agree, and
        // the one that weighs the size of a head differently (spec 08).
        Scenario {
            name: "schedule-picks",
            page: Page::Schedule,
            setup: Some(heavy_queue_head),
            ready: Some(two_pick_cards),
            drive: nothing,
        },
        // The top picks collapsed to their rail, with the button that opens
        // them (spec 08 §Layout & balance: "a collapsed pane keeps a slim rail
        // to reopen it").
        Scenario {
            name: "schedule-picks-collapsed",
            page: Page::Schedule,
            setup: Some(heavy_queue_head),
            ready: Some(two_pick_cards),
            drive: |window, cx, _| {
                window.click(HIDE_PICKS_ID, cx);
                // The pane is a rail once its width is below the cards': the
                // next frame is the one that shows it.
                window.render_frame(cx);
            },
        },
        Scenario {
            name: "schedule-explain",
            page: Page::Schedule,
            setup: None,
            ready: Some(schedule_loaded),
            drive: |window, cx, _| {
                window.click(("suggestion", EXPLAINED_RANK), cx);
            },
        },
        Scenario {
            name: "schedule-tune",
            page: Page::Schedule,
            setup: None,
            ready: Some(schedule_loaded),
            drive: |window, cx, _| {
                window.click(TUNE_ID, cx);
            },
        },
        Scenario {
            name: "schedule-working-now",
            page: Page::Schedule,
            setup: Some(work_just_ended),
            ready: Some(|window, _, _| window.try_find(WORKING_NOW_ID).is_some()),
            drive: nothing,
        },
        // Everything placed: the page's empty state (spec 09).
        Scenario {
            name: "empty-triage",
            page: Page::Triage,
            setup: Some(place_every_sequence),
            ready: Some(|window, _, _| window.try_find(EMPTY_ID).is_some()),
            drive: nothing,
        },
        // The Activity page of spec 12 §3 over the runs the demo dataset
        // recorded: the health cards, the run list, and the log.
        Scenario {
            name: "activity",
            page: Page::Activity,
            setup: None,
            ready: Some(activity_loaded),
            drive: nothing,
        },
        // A failed run: its error chain, its hint and the log lines it
        // emitted (spec 12 §3, §4).
        Scenario {
            name: "activity-run",
            page: Page::Activity,
            setup: None,
            ready: Some(activity_loaded),
            drive: |window, cx, app_view| {
                let services = app_view.read(cx).services().clone();
                window.click(activity::run_id(failed_run_id(&services)), cx);
            },
        },
        // The Work log of spec 14 over the demo work history: the totals per
        // ISO week, the day list with one timeline per day, and the tickets of
        // each day with their intervals.
        Scenario {
            name: "worklog",
            page: Page::Worklog,
            setup: None,
            ready: Some(worklog_loaded),
            drive: nothing,
        },
        // Two tickets worked on at once, up to the demo instant: the day row
        // shows the clock of the day beside the sum of the shares, which is
        // larger (spec 11 §1, spec 14 §Day list).
        Scenario {
            name: "worklog-parallel",
            page: Page::Worklog,
            setup: Some(parallel_work),
            ready: Some(worklog_loaded),
            drive: nothing,
        },
        // A ticket selected: the report line of the range, the sessions its
        // time came from and the markers that started it (spec 14 §Ticket
        // detail).
        Scenario {
            name: "worklog-ticket",
            page: Page::Worklog,
            setup: None,
            ready: Some(worklog_loaded),
            drive: |window, cx, app_view| {
                let worklog = app_view.read(cx).worklog_view().clone();
                let Some((date, ticket)) = worklog.read(cx).first_ticket() else {
                    panic!("the demo work history has a day with a ticket");
                };
                window.click(worklog::ticket_id(date, &ticket), cx);
            },
        },
        // A signal the rules ignored, on the ticket it was seen for: the
        // directory of those sessions is excluded, so the detail says why the
        // markers are not work (spec 14 §Ticket detail, spec 05 §6 rule 0).
        Scenario {
            name: "worklog-ignored",
            page: Page::Worklog,
            setup: Some(exclude_gaz_directory),
            ready: Some(worklog_loaded),
            drive: |window, cx, app_view| {
                let worklog = app_view.read(cx).worklog_view().clone();
                let Some((date, ticket)) = worklog.read(cx).first_ticket() else {
                    panic!("the demo work history has a day with a ticket");
                };
                window.click(worklog::ticket_id(date, &ticket), cx);
            },
        },
        // A ticket two workspaces claim, and a confident marker naming it: the
        // identifier resolves to no issue, so the page must list the marker
        // under "Ignored signals" as ambiguous with its candidate accounts
        // (spec 13, spec 14 §Ticket detail).
        Scenario {
            name: "worklog-ambiguous",
            page: Page::Worklog,
            setup: Some(ambiguous_ticket),
            ready: Some(worklog_loaded),
            drive: nothing,
        },
        // A range the reports say nothing about: the ticket search matches no
        // ticket, so the empty state explains where work reports come from.
        Scenario {
            name: "worklog-empty",
            page: Page::Worklog,
            setup: None,
            ready: Some(worklog_loaded),
            drive: |window, cx, _| {
                window.click(worklog::SEARCH_ID, cx);
                window.input(NO_TICKET, cx);
            },
        },
        // A day of the shape a real history takes: a ticket of ten sessions
        // from a directory deeper than the pane, a ticket of many short
        // intervals, and forty ignored signals — closed, so the page stays a
        // page (T29, spec 14 §Day list).
        Scenario {
            name: "worklog-long",
            page: Page::Worklog,
            setup: Some(long_worklog),
            ready: Some(worklog_loaded),
            drive: nothing,
        },
        // The same day with its signals opened: one line each, the excerpt cut
        // by the pane and whole on hover (spec 14 §Day list).
        Scenario {
            name: "worklog-long-ignored",
            page: Page::Worklog,
            setup: Some(long_worklog),
            ready: Some(worklog_loaded),
            drive: |window, cx, app_view| {
                let (date, _) = first_ticket_of(window, cx, app_view);
                window.click(worklog::ignored_toggle_id(date), cx);
                window.render_frame(cx);
            },
        },
        // And its detail: ten sessions, one deep directory, the range read as
        // hours and minutes (spec 14 §Ticket detail).
        Scenario {
            name: "worklog-long-detail",
            page: Page::Worklog,
            setup: Some(long_worklog),
            ready: Some(worklog_loaded),
            drive: |window, cx, app_view| {
                let (date, ticket) = first_ticket_of(window, cx, app_view);
                window.click(worklog::ticket_id(date, &ticket), cx);
                window.render_frame(cx);
            },
        },
    ];
    SCENARIOS
}

/// The first day and ticket the Work log lists, as the `worklog` scenarios
/// select it to show a filled detail pane.
fn first_ticket_of(
    _window: &mut Window,
    cx: &mut App,
    app_view: &Entity<AppView>,
) -> (chrono::NaiveDate, String) {
    app_view
        .read(cx)
        .worklog_view()
        .read(cx)
        .first_ticket()
        .expect("the demo work history lists a day with a ticket")
}

/// One screenshot of the Settings window (`docs/spec/12-application.md` §2):
/// the section it shows, and what it does to that section before the capture.
#[derive(Clone, Copy)]
pub struct SettingsScenario {
    name: &'static str,
    /// The section the window opens on.
    section: SettingsSection,
    /// What the scenario does to the form, once it is loaded.
    drive: fn(&mut Window, &mut App, &Entity<SettingsWindow>),
}

impl SettingsScenario {
    /// The scenario's name, as used by `--scenario` and in file names.
    pub fn name(&self) -> &'static str {
        self.name
    }
}

/// A settings scenario whose shot is its section exactly as it opens.
fn settings_nothing(_: &mut Window, _: &mut App, _: &Entity<SettingsWindow>) {}

/// Scroll a settings scenario's form by `by` pixels, the way a user reaches a
/// control the section puts below the fold of the window it is rendered at.
fn settings_scroll(window: &mut Window, cx: &mut App, by: Pixels) {
    window.scroll(
        crate::settings::window::FORM_ID,
        ScrollDelta::Pixels(point(px(0.), by)),
        cx,
    );
    window.render_frame(cx);
}

/// One screenshot per section of the Settings window, plus the Test button of a
/// Linear account, the remote-machine table and the estimation form with an API
/// key typed into it.
pub fn settings_scenarios() -> &'static [SettingsScenario] {
    static SCENARIOS: &[SettingsScenario] = &[
        SettingsScenario {
            name: "settings-linear",
            section: SettingsSection::Linear,
            drive: settings_nothing,
        },
        // A Test connection that reported what the fake service said
        // (spec 12 §2: "runs `viewer`, shows workspace/user or the error").
        SettingsScenario {
            name: "settings-linear-connected",
            section: SettingsSection::Linear,
            drive: |window, cx, view| {
                let account = view.read(cx).accounts().of_kind(AccountKind::Linear)[0];
                window.click(
                    crate::settings::window::account_button_id(account, "test"),
                    cx,
                );
            },
        },
        SettingsScenario {
            name: "settings-general",
            section: SettingsSection::General,
            drive: settings_nothing,
        },
        // The working week with its live preview of the focus hours left.
        SettingsScenario {
            name: "settings-work-hours",
            section: SettingsSection::WorkHours,
            drive: settings_nothing,
        },
        SettingsScenario {
            name: "settings-work-reports",
            section: SettingsSection::WorkReports,
            drive: |window, cx, _| {
                // The remote table is the end of a long section: scroll to the
                // bottom, where a remote card shows its actions and plugin state.
                window.click(crate::settings::window::ADD_REMOTE_ID, cx);
                window.render_frame(cx);
                settings_scroll(window, cx, px(-2000.));
            },
        },
        SettingsScenario {
            name: "settings-estimation",
            section: SettingsSection::Estimation,
            drive: settings_nothing,
        },
        SettingsScenario {
            name: "settings-scheduling",
            section: SettingsSection::Scheduling,
            drive: settings_nothing,
        },
        SettingsScenario {
            name: "settings-backup",
            section: SettingsSection::Backup,
            drive: settings_nothing,
        },
        SettingsScenario {
            name: "settings-everhour",
            section: SettingsSection::Everhour,
            drive: settings_nothing,
        },
        SettingsScenario {
            name: "settings-about",
            section: SettingsSection::About,
            drive: settings_nothing,
        },
    ];
    SCENARIOS
}

/// One screenshot of the Export to Everhour preview
/// (`docs/spec/11-everhour-export.md` §3b): what the scenario does to the
/// window before the capture.
#[derive(Clone, Copy)]
pub struct ExportScenario {
    name: &'static str,
    /// Writes the work history the shot needs, and returns how to undo it —
    /// the export scenarios share one demo database, as the page ones do.
    setup: Option<fn(&Services) -> Undo>,
    /// What the scenario does to the plan, once it is loaded.
    drive: fn(&mut Window, &mut App, &Entity<ExportWindow>),
}

impl ExportScenario {
    /// The scenario's name, as used by `--scenario` and in file names.
    pub fn name(&self) -> &'static str {
        self.name
    }
}

/// A preview scenario whose shot is the plan exactly as it opens needs no
/// interaction.
fn export_nothing(_: &mut Window, _: &mut App, _: &Entity<ExportWindow>) {}

/// The screenshots of the preview window: the plan of the range (spec 11 §3b)
/// and one day of it with its timeline.
pub fn export_scenarios() -> &'static [ExportScenario] {
    static SCENARIOS: &[ExportScenario] = &[
        ExportScenario {
            name: "everhour-preview",
            setup: None,
            drive: export_nothing,
        },
        // The day of the plan that will be exported, with the timeline of its
        // continuous segments (spec 11 §3b).
        ExportScenario {
            name: "everhour-preview-day",
            setup: None,
            drive: |window, cx, view| {
                let Some(date) = view.read(cx).first_exported_day() else {
                    panic!("the demo work history has a day to export");
                };
                window.click(crate::export::day_id(date), cx);
                window.render_frame(cx);
            },
        },
        // A day of last week with one posted ticket whose title is longer than
        // its column and seven nothing posts: the card folds them into one line
        // (T29, spec 11 §3b).
        ExportScenario {
            name: "everhour-preview-long",
            setup: Some(long_export),
            drive: |window, cx, view| {
                let Some(date) = view.read(cx).first_exported_day() else {
                    panic!("the long export shot stages a day to export");
                };
                window.click(crate::export::day_id(date), cx);
                window.render_frame(cx);
            },
        },
    ];
    SCENARIOS
}

// ----- the pages ----------------------------------------------------------

/// Show `page` and settle the layout.
///
/// The second frame draws a layout the first frame only produced, so the
/// capture never contains a half-measured bar.
fn show_page(page: Page, window: &mut Window, cx: &mut App, app_view: &Entity<AppView>) {
    app_view.update(cx, |view, cx| view.select_page(page, cx));
    window.render_frame(cx);
    window.render_frame(cx);
}

/// The first row of the demo triage set (`docs/spec/09` §Demo dataset), which
/// the `triage` scenarios select to show a filled details pane.
const FIRST_TRIAGE: &str = "FAH-60";

/// The sequence `triage-nested` puts back in triage: three levels deep, with a
/// hard deadline (`docs/spec/09` §Demo dataset).
const NESTED_TRIAGE: &str = "FAH-50";

/// Exclude the directory the demo's `GAZ` sessions ran in, so the rules
/// ignore their markers: the shot shows the ignored-signal list of spec 14
/// §Ticket detail with a reason the user can act on.
fn exclude_gaz_directory(services: &Services) -> Undo {
    let previous = services.settings();
    let mut settings = (*previous).clone();
    settings.work_reports.exclude_directories = vec![GAZ_DIRECTORY.to_owned()];
    services.settings_store().replace(settings);

    Box::new(move |services: &Services| {
        services.settings_store().replace((*previous).clone());
    })
}

/// The directory of the demo sessions that worked on the `GAZ` tickets.
const GAZ_DIRECTORY: &str = "/home/remys/dev/gaz";

/// The second Linear workspace the `worklog-ambiguous` shot connects
/// (`docs/spec/13-multi-account.md`).
const AMBIGUOUS_ACCOUNT: &str = "Personal workspace";

/// A ticket two workspaces claim, and a confident marker naming it, so the
/// identifier resolves to no issue and the rules derive no interval for it
/// (spec 13): the Work log must list the marker under "Ignored signals" as
/// ambiguous with its candidate accounts (spec 14 §Ticket detail).
///
/// The `worklog-ambiguous` scenario shows it; the page's UI test drives the
/// same staging.
pub fn ambiguous_ticket(services: &Services) -> Undo {
    let db = services.database().clone();
    let now = services.now();
    let (session, account_id) = blocking(services, async move {
        let account = repo::accounts::create_linear(
            &db,
            AMBIGUOUS_ACCOUNT,
            autosched_db::settings::DEFAULT_LINEAR_BASE_URL,
            now,
        )
        .await?;

        // A demo ticket no session worked on: it can never be one of a day's
        // tickets, so the signal is drawn on the day rather than hidden in a
        // ticket detail.
        let worked: HashSet<String> = repo::worklog::intervals(&db)
            .await?
            .into_iter()
            .map(|interval| interval.ticket)
            .collect();
        let mut claimed = repo::issues::list(&db)
            .await?
            .into_iter()
            .find(|issue| !worked.contains(&issue.identifier))
            .context("the demo dataset has a ticket no session worked on")?;
        // Linear UUIDs stay globally unique (spec 13).
        claimed.id = format!("{}~{AMBIGUOUS_ACCOUNT}", claimed.id);
        claimed.account_id = Some(account.id);
        repo::issues::upsert(&db, &claimed).await?;

        // Five minutes before the demo instant: the newest day of the page's
        // default range, on its own, so the signal is in the first frame.
        let session = format!("ses-shots-ambiguous-{}", claimed.identifier);
        repo::worklog::insert_events(
            &db,
            &[WorkEvent {
                v: WORK_EVENT_VERSION,
                id: format!("{session}-marker"),
                kind: EventKind::Marker,
                ts: now - chrono::Duration::minutes(5),
                machine: "zbook".to_owned(),
                session_id: session.clone(),
                parent_session_id: None,
                directory: Some("/home/remys/dev/ambiguous".to_owned()),
                role: None,
                message_id: Some(format!("{session}-m1")),
                ticket: Some(claimed.identifier.clone()),
                source: Some(MarkerSource::UserIntent),
                confidence: Some(0.85),
                evidence: Some(format!("“implement {}”", claimed.identifier)),
            }],
        )
        .await?;

        Ok::<_, anyhow::Error>((session, account.id))
    })
    .expect("the shot stages a ticket two workspaces claim");

    Box::new(move |services: &Services| {
        let db = services.database().clone();
        blocking(services, async move {
            repo::worklog::delete_session_events(&db, &session).await?;
            // The second workspace's copy goes with the account: deleting a
            // Linear account cascades into its issues (spec 13).
            repo::accounts::delete_linear(&db, account_id).await?;
            Ok::<_, anyhow::Error>(())
        })
        .expect("the shot restores the single-account dataset");
    })
}

/// Whether the Work log page shows its day list (spec 14).
fn worklog_loaded(window: &mut Window, _: &mut App, _: &Entity<AppView>) -> bool {
    window.try_find(worklog::DAYS_ID).is_some()
}

/// The ticket of the long day whose detail the `worklog-long-detail` shot
/// opens: ten sessions, one deep directory.
const LONG_TICKET: &str = "KFF-300";

/// The second ticket of the long day: many short intervals, so its row has to
/// count the rest rather than grow.
const LONG_SHORT_TICKET: &str = "FAH-51";

/// The titles the long shot gives those two tickets: the demo dataset's are
/// short, and the layout has to hold the ones a real workspace carries (T29:
/// "long titles").
const LONG_TITLES: [(&str, &str); 2] = [
    (
        LONG_TICKET,
        "Kerfufoo : moteur de recherche interne — remplacer l'instance Elasticsearch de 2019, \
         indexer les documents partagés et la recherche par facettes",
    ),
    (
        LONG_SHORT_TICKET,
        "Abonnement hebdomadaire : gérer les paiements refusés et notifier le client avant la \
         coupure du service",
    ),
];

/// The directory those ten sessions ran in: deep enough that the pane must cut
/// it (T29).
const LONG_DIRECTORY: &str =
    "/home/remys/dev/prima-gaz-monorepo/apps/frontend/src/features/facturation/components";

/// One ignored signal of the long day, as the detector writes it: the excerpt
/// is as long as the prompt it was read from (T29).
const LONG_EXCERPT: &str = "the report says the interval is cut at the day boundary, see \
     /home/remys/offworld-nexus/autosched/docs/spec/05-work-reports.md §6 for the rule that \
     decides it and the tuning that feeds it";

/// How many signals the long day ignores, and how many short sessions its
/// second ticket holds: a real history has pages of both (T29).
const LONG_IGNORED: usize = 40;
const LONG_SHORT_SESSIONS: usize = 8;

/// Stage the long history the `worklog-long*` shots show: one day of work with
/// a ticket of ten short sessions from a deep directory, a second ticket of
/// many short intervals, two titles long enough to be cut, and forty signals
/// the rules ignored with their excerpts (T29: "realistic long content").
fn long_worklog(services: &Services) -> Undo {
    let previous = stored_intervals(services).expect("the shot cannot read the work history");
    let db = services.database().clone();
    let settings = services.settings();
    let tz = settings.timezone().expect("the settings name a time zone");
    let boundary = settings
        .day_boundary()
        .expect("the settings name a day boundary");
    let date = autosched_core::day::day_of(services.now(), boundary, tz);
    let (start, _) = autosched_core::day::window(date, boundary, tz)
        .expect("the day of the demo instant has a window");

    let mut events: Vec<WorkEvent> = Vec::new();
    let mut staged: Vec<WorkInterval> = Vec::new();

    // A ticket worked on in ten short sessions, all from the same deep
    // directory: the detail pane lists every session it came from.
    for piece in 0..10 {
        let from = start + chrono::Duration::minutes(25 + piece * 11);
        let session = format!("ses-long-{piece:02}");
        staged.push(WorkInterval {
            ticket: LONG_TICKET.to_owned(),
            start: from,
            end: from + chrono::Duration::minutes(7),
            session_id: session.clone(),
            machine: "zbook".to_owned(),
        });
        events.push(activity_event(&session, from, LONG_DIRECTORY));
    }

    // A second ticket of many short intervals: its row must count the rest
    // rather than grow (spec 08 §Layout & balance).
    for piece in 0..LONG_SHORT_SESSIONS {
        let from = start + chrono::Duration::minutes(150 + piece as i64 * 9);
        let session = format!("ses-long-short-{piece:02}");
        staged.push(WorkInterval {
            ticket: LONG_SHORT_TICKET.to_owned(),
            start: from,
            end: from + chrono::Duration::minutes(5),
            session_id: session.clone(),
            machine: "zbook".to_owned(),
        });
        events.push(activity_event(&session, from, LONG_DIRECTORY));
    }

    // The signals the rules ignored: one per session, so the day's list has the
    // page the user complained about — closed, it is one line that counts them.
    for index in 0..LONG_IGNORED {
        let at = start + chrono::Duration::minutes(20 + index as i64 * 8);
        let session = format!("ses-long-ignored-{index:02}");
        events.push(marker(&format!("GAZ-9{index:02}"), &session, at, 0.4));
    }

    let sessions: Vec<String> = events
        .iter()
        .map(|event| event.session_id.clone())
        .collect();
    let mut intervals = previous.clone();
    intervals.extend(staged);
    let written = services.now();
    let titles = long_titles(services).expect("the shot stages the long titles");
    blocking(services, async move {
        repo::worklog::insert_events(&db, &events).await?;
        repo::worklog::replace_intervals(&db, &intervals, written).await?;
        Ok::<_, anyhow::Error>(())
    })
    .expect("the shot stages the long history");

    Box::new(move |services: &Services| {
        store_intervals(services, previous).expect("the shot cannot restore the work history");
        restore_titles(services, titles);
        let db = services.database().clone();
        blocking(services, async move {
            for session in &sessions {
                repo::worklog::delete_session_events(&db, session).await?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .expect("the shot cannot remove the staged events");
    })
}

/// Give the long shot's tickets their long titles, returning what they held.
fn long_titles(services: &Services) -> Result<Vec<(String, String)>> {
    let db = services.database().clone();
    blocking(services, async move {
        let mut previous = Vec::new();
        for (identifier, title) in LONG_TITLES {
            let mut issue = repo::issues::get_by_identifier(&db, identifier)
                .await?
                .with_context(|| format!("{identifier} is not cached"))?;
            previous.push((identifier.to_owned(), issue.title.clone()));
            issue.title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            repo::issues::upsert(&db, &issue).await?;
        }
        Ok::<_, anyhow::Error>(previous)
    })
}

/// Put the titles back, so the next scenario sees the demo dataset.
fn restore_titles(services: &Services, titles: Vec<(String, String)>) {
    let db = services.database().clone();
    blocking(services, async move {
        for (identifier, title) in titles {
            let mut issue = repo::issues::get_by_identifier(&db, &identifier)
                .await?
                .with_context(|| format!("{identifier} is not cached any more"))?;
            issue.title = title;
            repo::issues::upsert(&db, &issue).await?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .expect("the shot restores the demo titles");
}

/// How many tickets the long export shot's day works on that nothing posts: a
/// real day lists more unposted tickets than posted ones (T29).
const EXPORT_DROPPED: usize = 6;

/// Stage the long plan the `everhour-preview-long` shot shows: one day of last
/// week with a ticket whose long title the plan posts, one the workspace holds
/// and Everhour does not, and six the Linear cache never saw — the "not in
/// Everhour" list the day's card has to fold into one line (T29, spec 11 §3b).
fn long_export(services: &Services) -> Undo {
    let previous = stored_intervals(services).expect("the shot cannot read the work history");
    let settings = services.settings();
    let tz = settings.timezone().expect("the settings name a time zone");
    let boundary = settings
        .day_boundary()
        .expect("the settings name a day boundary");
    // The window opens on last week (spec 11 §3b: the first preset).
    let range = RangePreset::LastWeek.dates(services.now(), tz);
    let date = range.from + chrono::Duration::days(3);
    let (start, _) =
        autosched_core::day::window(date, boundary, tz).expect("the day of that week has a window");

    let mut staged = previous.clone();
    staged.push(interval("KFF-300", start, 9, 50, "ses-export-long"));
    staged.push(interval("GAZ-120", start, 11, 120, "ses-export-dropped"));
    for index in 0..EXPORT_DROPPED {
        staged.push(interval(
            &format!("REMY-45{}", index + 1),
            start,
            13 + index as i64,
            20 + index as i64 * 5,
            &format!("ses-export-unposted-{index:02}"),
        ));
    }
    store_intervals(services, staged).expect("the shot cannot stage the work history");
    let titles = long_titles(services).expect("the shot stages the long title");

    Box::new(move |services: &Services| {
        store_intervals(services, previous).expect("the shot cannot restore the work history");
        restore_titles(services, titles);
    })
}

/// A work interval of one session, `hours` after `start` and `minutes` long.
fn interval(
    ticket: &str,
    start: chrono::DateTime<chrono::Utc>,
    hours: i64,
    minutes: i64,
    session: &str,
) -> WorkInterval {
    WorkInterval {
        ticket: ticket.to_owned(),
        start: start + chrono::Duration::hours(hours),
        end: start + chrono::Duration::hours(hours) + chrono::Duration::minutes(minutes),
        session_id: session.to_owned(),
        machine: "zbook".to_owned(),
    }
}

/// An activity event of a session, as the ingestion records them: it is what
/// carries the session's working directory (spec 01, §Work reports).
fn activity_event(session: &str, ts: chrono::DateTime<chrono::Utc>, directory: &str) -> WorkEvent {
    WorkEvent {
        v: WORK_EVENT_VERSION,
        id: format!("{session}-activity"),
        kind: EventKind::Activity,
        ts,
        machine: "zbook".to_owned(),
        session_id: session.to_owned(),
        parent_session_id: None,
        directory: Some(directory.to_owned()),
        role: Some(autosched_core::worklog::Role::User),
        message_id: Some(format!("{session}-m1")),
        ticket: None,
        source: None,
        confidence: None,
        evidence: None,
    }
}

/// A marker the tuning's threshold will ignore, with the excerpt it was read
/// from: what the day's "Ignored signals" list is made of (spec 05 §6).
fn marker(
    ticket: &str,
    session: &str,
    ts: chrono::DateTime<chrono::Utc>,
    confidence: f64,
) -> WorkEvent {
    WorkEvent {
        v: WORK_EVENT_VERSION,
        id: format!("{session}-marker"),
        kind: EventKind::Marker,
        ts,
        machine: "zbook".to_owned(),
        session_id: session.to_owned(),
        parent_session_id: None,
        directory: Some(LONG_DIRECTORY.to_owned()),
        role: None,
        message_id: Some(format!("{session}-m1")),
        ticket: Some(ticket.to_owned()),
        source: Some(MarkerSource::UserIntent),
        confidence: Some(confidence),
        evidence: Some(LONG_EXCERPT.to_owned()),
    }
}
/// The ticket the `worklog-empty` scenario searches for: it matches nothing,
/// which is how a user reaches the empty state.
const NO_TICKET: &str = "ZZZ-9";

/// Whether the Activity page has loaded: the demo dataset's first run is one of
/// the rows it draws, so its presence means the list is there.
fn activity_loaded(window: &mut Window, _: &mut App, _: &Entity<AppView>) -> bool {
    window.try_find(activity::run_id(FIRST_RUN)).is_some()
}

/// The oldest run of the demo dataset (`demo::seed_activity` writes them in
/// order, into a fresh database).
const FIRST_RUN: i32 = 1;

/// The failed run of the demo dataset (`demo::seed_activity`): the one run a
/// scenario selects to show an error chain and its hint.
fn failed_run_id(services: &Services) -> i32 {
    let db = services.database().clone();
    blocking(services, async move {
        let runs =
            repo::jobs::list(&db, &repo::jobs::RunFilter::new().status(repo::jobs::ERROR)).await?;
        runs.first()
            .map(|run| run.id)
            .context("the demo dataset has a failed run")
    })
    .expect("the failed run of the demo dataset")
}

/// Whether the Triage page shows its rows. Every scenario's window opens after
/// its setup ran, so the first load already carries the rows it drives.
fn triage_loaded(window: &mut Window, _: &mut App, _: &Entity<AppView>) -> bool {
    window.try_find(row_id(FIRST_TRIAGE)).is_some()
}

/// Whether the Work buckets tree has its rows: a scenario must never drag or
/// select a row that is not there yet.
fn buckets_loaded(window: &mut Window, _: &mut App, _: &Entity<AppView>) -> bool {
    window.try_find(TREE_ID).is_some()
}

/// Select a bucket row, by name.
fn select_bucket(window: &mut Window, cx: &mut App, app_view: &Entity<AppView>, name: &str) {
    let buckets = app_view.read(cx).buckets_view().clone();
    let id = buckets.read(cx).model().and_then(|model| {
        model
            .buckets()
            .iter()
            .find(|bucket| bucket.name == name)
            .map(|bucket| bucket.id)
    });
    let Some(id) = id else {
        panic!("the demo tree has no bucket called {name}");
    };
    buckets.update(cx, |view, cx| {
        view.select(Some(RowId::Bucket(id)), window, cx)
    });
    window.render_frame(cx);
}

/// Select a sequence row, by the identifier of its root.
fn select_sequence(
    window: &mut Window,
    cx: &mut App,
    app_view: &Entity<AppView>,
    identifier: &str,
) {
    let buckets = app_view.read(cx).buckets_view().clone();
    let root_id = buckets.read(cx).model().and_then(|model| {
        model
            .sequences()
            .find(|sequence| sequence.identifier == identifier)
            .map(|sequence| sequence.root_id.clone())
    });
    let Some(root_id) = root_id else {
        panic!("the demo tree has no sequence rooted at {identifier}");
    };
    buckets.update(cx, |view, cx| {
        view.select(Some(RowId::Sequence(root_id)), window, cx)
    });
    window.render_frame(cx);
}

/// Hold a drag of the first Kerfufoo sequence over the `Clients` bucket, so the
/// capture shows the drop highlight (spec 08 §Work buckets).
fn show_buckets_drag_over(window: &mut Window, cx: &mut App, app_view: &Entity<AppView>) {
    let from = window.find(sequence_row_id("KFF-300")).bounds().center();
    let to = window
        .find(bucket_row_id(bucket_id(cx, app_view, "Clients")))
        .bounds()
        .center();

    // The pointer walks to the target in steps, as a real drag does: the drop
    // target is recomputed on every move, and the drag only starts once it has
    // moved far enough.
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
    window.render_frame(cx);
}

/// Drag the first Kerfufoo sequence onto the *lower quarter* of the `Primagaz`
/// row: the capture shows the insertion line that says where it lands in the
/// queue (`Alt+↑`/`Alt+↓` move it without a pointer).
fn show_buckets_reorder(window: &mut Window, cx: &mut App, app_view: &Entity<AppView>) {
    let from = window.find(sequence_row_id("KFF-300")).bounds().center();
    let row = window
        .find(bucket_row_id(bucket_id(cx, app_view, "Primagaz")))
        .bounds();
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
    window.render_frame(cx);
}

/// The demo bucket called `name`.
fn bucket_id(cx: &mut App, app_view: &Entity<AppView>, name: &str) -> i32 {
    app_view
        .read(cx)
        .buckets_view()
        .read(cx)
        .model()
        .and_then(|model| {
            model
                .buckets()
                .iter()
                .find(|bucket| bucket.name == name)
                .map(|bucket| bucket.id)
        })
        .unwrap_or_else(|| panic!("the demo tree has a {name} bucket"))
}

/// The rank of the suggestion `schedule-explain` opens.
///
/// On the demo dataset this is the ticket the *Hard deadlines* super bucket
/// serves first (spec 04 §Hard deadlines are guarantees), so the explanation
/// shows the deadline math of a hard deadline — weighed and promised at its
/// `p90` — next to the weight breakdown and the reason it is first.
const EXPLAINED_RANK: usize = 1;

/// Whether the Scheduling page shows its suggestion list.
fn schedule_loaded(window: &mut Window, _: &mut App, _: &Entity<AppView>) -> bool {
    window.try_find(LOADING_ID).is_none() && window.try_find(("suggestion", 1usize)).is_some()
}

/// Whether the top-picks column holds two cards: the ticket the queue leads
/// with, and the one the size-favouring preset picks instead
/// (spec 08 §Top pick per strategy).
///
/// Since T37 a hard deadline is its own promise, served first when the plan
/// would miss it (spec 04 §Hard deadlines are guarantees), so [`heavy_queue_head`]
/// pushes the demo's deadline out of reach and the disagreement is on the
/// queue again.
fn two_pick_cards(window: &mut Window, _: &mut App, _: &Entity<AppView>) -> bool {
    window.try_find(pick_id(HEAVY_QUEUE_HEAD)).is_some()
        && window.try_find(pick_id(QUICK_WINS_PICK)).is_some()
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

/// Keep the placements as they are: a scenario that moves a sequence as a side
/// effect of its capture (the drag of spec 08 §Work buckets) puts the demo
/// dataset back for the scenarios that follow.
fn keep_placements(services: &Services) -> Undo {
    let previous = placements_snapshot(services).expect("the shot cannot read the placements");
    restore_placements(previous)
}

/// Put every triage sequence in the root of the tree, so triage is empty.
fn place_every_sequence(services: &Services) -> Undo {
    let previous = placements_snapshot(services).expect("the shot cannot read the placements");
    let db = services.database().clone();
    let settings = services.settings();
    let now = services.now();
    blocking(services, async move {
        let dataset = Dataset::load(&db, &settings, now).await?;
        for sequence in sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded) {
            repo::placements::append(&db, &sequence.root_id, None, now).await?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .expect("every sequence is placed");

    restore_placements(previous)
}

/// The ticket the demo queue leads with.
const HEAVY_QUEUE_HEAD: &str = "LOG-22";

/// What that ticket needs for the strategies to stop agreeing (spec 08: the
/// presets weigh the size of a head and its history differently, so a head that
/// fills the horizon is not every strategy's rank 1).
const HEAVY_QUEUE_HEAD_HOURS: f64 = 40.0;

/// The demo's own hard deadline (Friday, `FAH-52`).
const DEMO_DEADLINE: &str = "FAH-52";

/// The ticket the size-favouring preset ("Quick wins") picks while the others
/// lead with [`HEAVY_QUEUE_HEAD`]: the second top-pick card.
const QUICK_WINS_PICK: &str = "GAZ-103";

/// Make the ticket the queue leads with need most of the suggestion horizon, so
/// the top-picks column shows a card per group of strategies that agree.
///
/// The demo's hard deadline is pushed out of reach in the same staging: T37
/// makes a hard deadline its own sequence, served strictly first when the plan
/// would miss it (spec 04 §Hard deadlines are guarantees), so every strategy
/// would lead with it instead of disagreeing on the queue's order.
fn heavy_queue_head(services: &Services) -> Undo {
    let previous = set_estimate_hours(services, HEAVY_QUEUE_HEAD, HEAVY_QUEUE_HEAD_HOURS)
        .expect("the shot stages the estimate");
    let deadline_due = push_due_date(services, DEMO_DEADLINE, 40)
        .expect("the shot stages the demo's hard deadline");

    Box::new(move |services: &Services| {
        set_estimate_hours(services, HEAVY_QUEUE_HEAD, previous)
            .expect("the shot restores the estimate");
        set_due_date(services, DEMO_DEADLINE, deadline_due)
            .expect("the shot restores the demo's hard deadline");
    })
}

/// Replace the mean hours of `identifier`'s estimate, returning what it held.
fn set_estimate_hours(services: &Services, identifier: &str, hours: f64) -> Result<f64> {
    let db = services.database().clone();
    let identifier = identifier.to_owned();
    blocking(services, async move {
        let issue = repo::issues::get_by_identifier(&db, &identifier)
            .await?
            .with_context(|| format!("{identifier} is not cached"))?;
        let mut estimate = repo::estimates::get_estimate(&db, &issue.id)
            .await?
            .with_context(|| format!("{identifier} has no estimate"))?;
        let previous = estimate.hours;
        estimate.hours = hours;
        repo::estimates::upsert_estimate(&db, &estimate).await?;
        Ok(previous)
    })
}

/// Set `identifier`'s due date, returning the one it held.
fn set_due_date(
    services: &Services,
    identifier: &str,
    date: Option<chrono::NaiveDate>,
) -> Result<Option<chrono::NaiveDate>> {
    let db = services.database().clone();
    let identifier = identifier.to_owned();
    blocking(services, async move {
        let mut issue = repo::issues::get_by_identifier(&db, &identifier)
            .await?
            .with_context(|| format!("{identifier} is not cached"))?;
        let previous = issue.due_date;
        issue.due_date = date;
        repo::issues::upsert(&db, &issue).await?;
        Ok(previous)
    })
}

/// Move `identifier`'s due date `days` after the demo "today", returning the
/// one it held.
fn push_due_date(
    services: &Services,
    identifier: &str,
    days: i64,
) -> Result<Option<chrono::NaiveDate>> {
    set_due_date(
        services,
        identifier,
        Some(demo::date() + chrono::Duration::days(days)),
    )
}

/// Add two work intervals that overlap and end at the demo "now", on two
/// machines and two tickets: the day then holds more attributed time than the
/// clock, which is what the day row shows (spec 11 §1).
fn parallel_work(services: &Services) -> Undo {
    let previous = stored_intervals(services).expect("the shot cannot read the work history");
    let now = services.now();
    let mut staged = previous.clone();
    staged.extend([
        WorkInterval {
            ticket: "GAZ-103".to_owned(),
            start: now - chrono::Duration::hours(3),
            end: now,
            session_id: "ses-shots-parallel-a".to_owned(),
            machine: "desktop".to_owned(),
        },
        WorkInterval {
            ticket: "LOG-22".to_owned(),
            start: now - chrono::Duration::hours(2),
            end: now - Duration::from_secs(30 * 60),
            session_id: "ses-shots-parallel-b".to_owned(),
            machine: "zbook".to_owned(),
        },
    ]);
    store_intervals(services, staged).expect("the shot cannot stage the work history");

    Box::new(move |services: &Services| {
        store_intervals(services, previous).expect("the shot cannot restore the work history");
    })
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

/// The ticket the work-in-progress shot is working on: a triage row of the
/// details pane, so the shot shows the row tag, the toggle and the panel row.
const WORKING_TRIAGE: &str = "KFF-310";

/// Snooze [`WORKING_TRIAGE`] until the next working morning, so the shot shows
/// the label and the **Unsnooze** control (spec 03 §Snoozed tickets).
fn snoozed_triage(services: &Services) -> Undo {
    let db = services.database().clone();
    let now = services.now();
    let schedule = services
        .settings()
        .work_schedule()
        .expect("the demo settings have a working week");
    let until = autosched_core::next_workday_start(now, &schedule)
        .expect("the demo working week has a morning");
    let issue = demo::issue_id(WORKING_TRIAGE);
    blocking(services, async move {
        repo::snoozes::snooze(&db, &issue, until, now).await?;
        Ok::<_, anyhow::Error>(())
    })
    .expect("the shot cannot stage the snooze");

    Box::new(move |services: &Services| {
        let db = services.database().clone();
        blocking(services, async move {
            repo::snoozes::unsnooze(&db, &demo::issue_id(WORKING_TRIAGE)).await?;
            Ok::<_, anyhow::Error>(())
        })
        .expect("the shot cannot remove the snooze");
    })
}

/// Stage the work in progress of spec 08 §Quick actions: a manual marker
/// twelve minutes old on [`WORKING_TRIAGE`], exactly what **Start working**
/// writes (spec 05 §1).
fn work_in_progress(services: &Services) -> Undo {
    let db = services.database().clone();
    let now = services.now();
    let machine = services
        .settings()
        .work_reports
        .machine_name
        .trim()
        .to_owned();

    blocking(services, async move {
        let event = autosched_worklog::ManualEvent::start(
            &machine,
            WORKING_TRIAGE,
            now - chrono::Duration::minutes(12),
        );
        repo::worklog::insert_events(&db, std::slice::from_ref(event.event())).await?;
        autosched_worklog::recompute_intervals(&db, IntervalTuning::default(), now).await?;
        Ok::<_, anyhow::Error>(())
    })
    .expect("the shot cannot stage the work in progress");

    Box::new(move |services: &Services| {
        let db = services.database().clone();
        let now = services.now();
        blocking(services, async move {
            repo::worklog::delete_session_events(&db, autosched_core::worklog::MANUAL_SESSION)
                .await?;
            autosched_worklog::recompute_intervals(&db, IntervalTuning::default(), now).await?;
            Ok::<_, anyhow::Error>(())
        })
        .expect("the shot cannot restore the work history");
    })
}

/// The second Linear account a two-account shot connects (`docs/spec/13`).
const SECOND_ACCOUNT: &str = "Personal workspace";

/// Connect a second Linear account and move every other ticket to it, so the
/// issue rows show which workspace they come from (spec 13: the account name as
/// a small tag while more than one account is configured).
fn two_accounts(services: &Services) -> Undo {
    let db = services.database().clone();
    let settings = services.settings();
    let now = services.now();
    let (account_id, moved) = blocking(services, async move {
        let account = repo::accounts::create_linear(
            &db,
            SECOND_ACCOUNT,
            autosched_db::settings::DEFAULT_LINEAR_BASE_URL,
            now,
        )
        .await?;

        // The rows of both pages: the triage list and the tree of the placed
        // sequences. Half of them change workspace, so the tag reads as "one of
        // two accounts" rather than as a property of every row.
        let dataset = Dataset::load(&db, &settings, now).await?;
        let mut roots: Vec<String> =
            sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded)
                .iter()
                .map(|workspace| workspace.root_id.clone())
                .collect();
        for placement in repo::placements::list(&db).await? {
            if !roots.contains(&placement.issue_id) {
                roots.push(placement.issue_id);
            }
        }

        let mut moved = Vec::new();
        for (index, root_id) in roots.iter().enumerate() {
            if index % 2 == 0 {
                continue;
            }
            // A placement of a sequence Linear canceled has no cached row left;
            // it is not on screen either.
            let Some(mut issue) = repo::issues::get(&db, root_id).await? else {
                continue;
            };
            moved.push((issue.id.clone(), issue.account_id));
            issue.account_id = Some(account.id);
            repo::issues::upsert(&db, &issue).await?;
        }
        Ok::<_, anyhow::Error>((account.id, moved))
    })
    .expect("the shot stages the second account");

    Box::new(move |services: &Services| {
        let db = services.database().clone();
        blocking(services, async move {
            // The tickets go back to their workspace *before* the account is
            // removed: deleting a Linear account cascades into its issues
            // (spec 13).
            for (issue_id, previous) in moved {
                let Some(mut issue) = repo::issues::get(&db, &issue_id).await? else {
                    continue;
                };
                issue.account_id = previous;
                repo::issues::upsert(&db, &issue).await?;
            }
            repo::accounts::delete_linear(&db, account_id).await?;
            Ok::<_, anyhow::Error>(())
        })
        .expect("the shot restores the single-account dataset");
    })
}

/// The undo of a [`placements_snapshot`], putting every placement back where
/// it was — position included, so the next scenario sees the demo dataset.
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

/// Forget the pane widths an earlier scenario left behind.
///
/// A pane width is a preference the scenarios themselves change — the collapsed
/// top picks write their rail — and a preference is not data: every scenario
/// opens its window on the widths the pages declare, so a screenshot never
/// photographs the scenario before it.
fn declared_panes(services: &Services) -> Result<()> {
    let database = services.database().clone();
    blocking(services, async move {
        for screen in [
            Screen::Triage,
            Screen::Buckets,
            Screen::Schedule,
            Screen::Worklog,
            Screen::Settings,
            Screen::Export,
        ] {
            repo::settings::set(
                &database,
                &crate::shell::panes::setting_key(screen),
                &BTreeMap::<String, f32>::new(),
            )
            .await?;
        }
        Ok(())
    })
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
    /// The window sizes to render, in logical pixels, in output order
    /// (spec 08 §Layout & balance: 1280×800 and 1600×1000).
    pub sizes: Vec<(f32, f32)>,
}

impl Options {
    /// The name of one file: the size is part of it only when the run renders
    /// more than one, so the production window keeps the plain name.
    fn file_name(&self, scenario: &str, theme: ThemeMode, size: (f32, f32)) -> String {
        let (width, height) = size;
        match self.sizes.len() {
            1 => format!("{scenario}-{}.png", theme_name(theme)),
            _ => format!("{scenario}-{width}x{height}-{}.png", theme_name(theme)),
        }
    }
}

/// Render every selected scenario at every selected size in every selected
/// theme, printing one line per file.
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
    let settings = select_settings_scenarios(&options.scenarios)?;
    let export = select_export_scenarios(&options.scenarios)?;

    std::fs::create_dir_all(&options.out)
        .with_context(|| format!("cannot create {}", options.out.display()))?;

    let mut cx = headless_context();

    for size in &options.sizes {
        for scenario in &settings {
            run_settings(&mut cx, &services, scenario, *size, options)?;
        }

        for scenario in &export {
            run_export(&mut cx, &services, scenario, *size, options)?;
        }

        for scenario in &selected {
            run_scenario(&mut cx, &services, scenario, *size, options)?;
        }
    }

    Ok(())
}

/// Render one page scenario at one window size, in every selected theme.
fn run_scenario(
    cx: &mut HeadlessAppContext,
    services: &Services,
    scenario: &Scenario,
    size: (f32, f32),
    options: &Options,
) -> Result<()> {
    let undo = scenario.setup.map(|setup| setup(services));
    declared_panes(services)?;

    let (handle, app_view) = cx
        .update(|cx| {
            gpui_kit::open_window(window::options_at(size), cx, |window, cx| {
                window.set_window_title(window::TITLE);
                cx.new(|cx| AppView::new(services.clone(), window, cx))
            })
        })
        .with_context(|| format!("cannot open the window of {}", scenario.name()))?;

    // The shell renders only the active page, so the run shows the
    // scenario's page before waiting for what it drives.
    cx.update_window(handle, |_, window, cx| {
        show_page(scenario.page, window, cx, &app_view);
    })
    .with_context(|| format!("cannot show the page of {}", scenario.name()))?;

    // The views load from the database on their own task and this context
    // runs a task only when it is pumped, so the scenario waits for its
    // page to show what it drives before driving it.
    if let Some(ready) = scenario.ready {
        pump_until(
            cx,
            handle,
            |window, cx| ready(window, cx, &app_view),
            scenario.name(),
        )?;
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

        capture(
            cx,
            handle,
            &options.file_name(scenario.name(), *theme, size),
            &options.out,
        )?;
    }

    // A scenario may hold a drag for its capture (the drop highlight of the
    // Work buckets): releasing it here keeps the next scenario's clicks
    // real clicks instead of the end of a drag — and any drop it performs
    // is undone by the scenario's own setup below.
    cx.update_window(handle, |_, window, cx| {
        let position = window.mouse_position();
        window.pointer_up(position, MouseButton::Left, cx);
    })
    .context("cannot release the scenario's pointer")?;

    if let Some(undo) = undo {
        undo(services);
    }
    Ok(())
}

/// Render one Settings-window scenario at one window size in every selected
/// theme.
fn run_settings(
    cx: &mut HeadlessAppContext,
    services: &Services,
    scenario: &SettingsScenario,
    size: (f32, f32),
    options: &Options,
) -> Result<()> {
    declared_panes(services)?;
    let (handle, view) = cx
        .update(|cx| {
            gpui_kit::open_window(crate::settings::options_at(size), cx, |window, cx| {
                window.set_window_title(crate::settings::window::TITLE);
                cx.new(|cx| SettingsWindow::new(services.clone(), scenario.section, window, cx))
            })
        })
        .with_context(|| format!("cannot open the window of {}", scenario.name()))?;

    // The window loads the settings and the accounts on its own task, so the
    // scenario waits until the form holds them.
    pump_until(
        cx,
        handle,
        |window, cx| view.read(cx).is_loaded() && window.try_find(SETTINGS_WINDOW_ID).is_some(),
        scenario.name(),
    )?;

    cx.update_window(handle, |_, window, cx| {
        (scenario.drive)(window, cx, &view);
    })
    .with_context(|| format!("cannot drive scenario {}", scenario.name()))?;

    std::thread::sleep(SETTLE_MOTION);
    cx.run_until_parked();

    for theme in &options.themes {
        cx.update(|cx| Theme::change(*theme, None, cx));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .context("cannot repaint the scenario's window")?;
        capture(
            cx,
            handle,
            &options.file_name(scenario.name(), *theme, size),
            &options.out,
        )?;
    }

    Ok(())
}

/// Render one Export to Everhour scenario at one window size in every selected
/// theme.
fn run_export(
    cx: &mut HeadlessAppContext,
    services: &Services,
    scenario: &ExportScenario,
    size: (f32, f32),
    options: &Options,
) -> Result<()> {
    let undo = scenario.setup.map(|setup| setup(services));
    declared_panes(services)?;
    let (handle, view) = cx
        .update(|cx| {
            gpui_kit::open_window(crate::export::options_at(size), cx, |window, cx| {
                window.set_window_title(crate::export::TITLE);
                cx.new(|cx| ExportWindow::new(services.clone(), window, cx))
            })
        })
        .with_context(|| format!("cannot open the window of {}", scenario.name()))?;

    // The preview plans the range on its own task, so the scenario waits until
    // the plan is on screen.
    pump_until(
        cx,
        handle,
        |window, cx| view.read(cx).is_loaded() && window.try_find(EXPORT_WINDOW_ID).is_some(),
        scenario.name(),
    )?;

    cx.update_window(handle, |_, window, cx| {
        (scenario.drive)(window, cx, &view);
    })
    .with_context(|| format!("cannot drive scenario {}", scenario.name()))?;

    std::thread::sleep(SETTLE_MOTION);
    cx.run_until_parked();

    for theme in &options.themes {
        cx.update(|cx| Theme::change(*theme, None, cx));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .context("cannot repaint the scenario's window")?;
        capture(
            cx,
            handle,
            &options.file_name(scenario.name(), *theme, size),
            &options.out,
        )?;
    }

    if let Some(undo) = undo {
        undo(services);
    }
    Ok(())
}

/// Capture the window of `handle` and write it to `file_name` in `out`.
fn capture(
    cx: &mut HeadlessAppContext,
    handle: AnyWindowHandle,
    file_name: &str,
    out: &Path,
) -> Result<()> {
    let image = cx
        .capture_screenshot(handle)
        .context("the headless renderer produced no image")?;
    let (width, height) = image.dimensions();
    let path = out.join(file_name);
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
    let settings = settings_scenarios();
    if requested.is_empty() {
        return Ok(all.iter().collect());
    }

    let export = export_scenarios();
    let mut selected = Vec::with_capacity(requested.len());
    for name in requested {
        match all.iter().find(|scenario| scenario.name == name) {
            Some(scenario) => selected.push(scenario),
            // The Settings window and the preview have their own lists of
            // scenarios; a name from those only needs the page scenarios to
            // stay unselected.
            None if settings.iter().any(|scenario| scenario.name == name) => {}
            None if export.iter().any(|scenario| scenario.name == name) => {}
            None => bail!(
                "unknown scenario {name:?}; available: {}",
                all.iter()
                    .map(Scenario::name)
                    .chain(settings.iter().map(SettingsScenario::name))
                    .chain(export.iter().map(ExportScenario::name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
    Ok(selected)
}

/// The requested settings scenarios.
fn select_settings_scenarios(requested: &[String]) -> Result<Vec<&'static SettingsScenario>> {
    let all = settings_scenarios();
    if requested.is_empty() {
        return Ok(all.iter().collect());
    }

    let mut selected = Vec::with_capacity(requested.len());
    for name in requested {
        match all.iter().find(|scenario| scenario.name == name) {
            Some(scenario) => selected.push(scenario),
            // A page or preview scenario's name: it is rendered by its own
            // list.
            None if scenarios().iter().any(|scenario| scenario.name == name) => {}
            None if export_scenarios()
                .iter()
                .any(|scenario| scenario.name == name) => {}
            None => bail!("unknown scenario {name:?}"),
        }
    }
    Ok(selected)
}

/// The requested preview scenarios.
fn select_export_scenarios(requested: &[String]) -> Result<Vec<&'static ExportScenario>> {
    let all = export_scenarios();
    if requested.is_empty() {
        return Ok(all.iter().collect());
    }

    let mut selected = Vec::with_capacity(requested.len());
    for name in requested {
        match all.iter().find(|scenario| scenario.name == name) {
            Some(scenario) => selected.push(scenario),
            // A page or Settings scenario's name: it is rendered by its own
            // list.
            None if scenarios().iter().any(|scenario| scenario.name == name) => {}
            None if settings_scenarios()
                .iter()
                .any(|scenario| scenario.name == name) => {}
            None => bail!("unknown scenario {name:?}"),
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
    use crate::settings::Field;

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
        assert_eq!(
            select_settings_scenarios(&[]).expect("all scenarios").len(),
            settings_scenarios().len()
        );
    }

    #[test]
    fn the_preview_scenarios_are_selected_by_their_names() {
        let selected = select_export_scenarios(&["everhour-preview-day".to_owned()])
            .expect("a known scenario");
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name(), "everhour-preview-day");
        assert!(
            select_export_scenarios(&["everhour-nope".to_owned()]).is_err(),
            "a typo is an error"
        );
        assert_eq!(
            select_export_scenarios(&[]).expect("every scenario").len(),
            export_scenarios().len()
        );
    }

    #[test]
    fn every_section_of_the_settings_window_has_a_scenario() {
        for section in SettingsSection::ALL {
            assert!(
                settings_scenarios()
                    .iter()
                    .any(|scenario| { scenario.section == section }),
                "the {} section has no screenshot",
                section.label()
            );
        }
    }

    #[test]
    fn a_settings_scenario_is_selected_by_its_name() {
        let selected =
            select_settings_scenarios(&["settings-linear".to_owned()]).expect("a known scenario");
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name(), "settings-linear");
        assert!(
            select_settings_scenarios(&["settings-nope".to_owned()]).is_err(),
            "a typo is an error"
        );
    }

    #[test]
    fn the_settings_form_ids_are_the_ones_the_scenarios_wait_for() {
        assert_eq!(
            Field::Timezone.input_id().to_string(),
            "settings-field-general.timezone"
        );
    }
}
