//! The application shell of `docs/spec/12-application.md` §1: the window's
//! title bar, the sidebar that navigates between the pages of spec 08, and the
//! current page.
//!
//! The shell owns only navigation and chrome ([`crate::shell`] holds the pieces
//! and the extension points). Each page's content is an `Entity` created here
//! once and kept alive across navigation, so a page keeps its selection, scroll
//! position and component state while the user moves between pages.
//!
//! It also draws what the background jobs report: the status panel of
//! spec 12 §1 in the sidebar footer, **Sync now** in the title bar (disabled
//! while the jobs it starts are running), **Export to Everhour…** (the preview
//! window of spec 11 §3b, there only while an Everhour account is configured),
//! and a notification for every failed run — whose **Details** opens that run
//! in the Activity page.

use gpui_kit::base::{Disableable as _, TestSupportExt as _};
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, TitleBar, WindowExt as _,
    button::{Button, ButtonVariants as _},
    notification::Notification,
    sidebar::{Sidebar, SidebarCollapsible},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};

use crate::views::activity::ActivityView;
use crate::views::buckets::Reveal;
use crate::views::schedule::ScheduleEvent;
use crate::views::triage::TriageEvent;
use crate::views::worklog::{WorklogEvent, WorklogView};
use crate::views::{BucketsView, ScheduleView, TriageView};

use autosched_db::repo;

use crate::export::{ExportWindow, TITLE as EXPORT_TITLE};
use crate::jobs::{JobId, JobState, Outcome, StatusSnapshot};
use crate::services::{DataChanged, Services};
use crate::settings::{LAST_SECTION_KEY, SettingsSection, SettingsWindow, section_from_key};
use crate::shell::{
    KEY_CONTEXT, LAST_PAGE_KEY, NavItem, OpenSettings, Page, ShowActivity, ShowBuckets,
    ShowSchedule, ShowTriage, ShowWorklog, StatusAction, status_panel,
};

/// Element id of the shell root.
pub const APP_VIEW_ID: &str = "app-view";

/// Element id of the sidebar that navigates between the pages.
const SIDEBAR_ID: &str = "sidebar";

/// Element id of the title-bar button that opens the Settings window
/// (`docs/spec/12-application.md` §1).
pub const OPEN_SETTINGS_ID: &str = "open-settings";

/// Element id of the title-bar action that runs Linear sync and the
/// work-report ingestion now (`docs/spec/12-application.md` §1).
pub const SYNC_NOW_ID: &str = "sync-now";

/// Element id of the title-bar action that opens the Export to Everhour
/// preview (`docs/spec/12-application.md` §1, `docs/spec/11-everhour-export.md`
/// §3b).
pub const EXPORT_ID: &str = "everhour-export";

/// Marker type of the notifications a failed background job raises, so the
/// **Details** action can withdraw the one it belongs to.
struct JobFailure;

/// Bind the pages' shortcuts. Call once during startup, after `gpui_kit::init`.
pub fn bind_keys(cx: &mut App) {
    Page::bind_keys(cx);

    // A page binds the shortcuts of the commands it owns; the shell only calls
    // them, so one place still owns the key map.
    crate::views::triage::bind_keys(cx);
    crate::views::buckets::bind_keys(cx);
    crate::views::schedule::bind_keys(cx);

    // "Settings…" opens a window, so it takes the desktop shortcut for it
    // (⌘, / Ctrl+,). The alias resolves against the host platform, which is why
    // this goes through `KeyBinding::load` like the pages' shortcuts do.
    let context = Some(std::rc::Rc::new(
        gpui_kit::KeyBindingContextPredicate::parse(KEY_CONTEXT)
            .expect("the shell's key context is a valid predicate"),
    ));
    cx.bind_keys([KeyBinding::load(
        "secondary-,",
        Box::new(OpenSettings),
        context,
        false,
        None,
        cx,
    )
    .expect("secondary-, is a valid keystroke")]);
}

/// The application root view rendered inside the window's `Root`.
pub struct AppView {
    focus_handle: FocusHandle,
    /// The page the sidebar shows.
    page: Page,
    /// Whether the page the settings remember may still replace the one on
    /// screen: it is read while the first frames are drawn, and a page the user
    /// picks before the answer arrives wins over it.
    page_settled: bool,
    /// The services injected by the composition root (spec 00, "Runtime
    /// model"): the shell keeps them and hands a clone to every page view.
    services: Services,
    triage_view: Entity<TriageView>,
    buckets_view: Entity<BucketsView>,
    schedule_view: Entity<ScheduleView>,
    worklog_view: Entity<WorklogView>,
    activity_view: Entity<ActivityView>,
    /// What every background job is doing (spec 12 §1: the status panel).
    status: tokio::sync::watch::Receiver<StatusSnapshot>,
    /// What this machine declared it is working on now, drawn as the status
    /// panel's first row (`docs/spec/08-ui.md` §Quick actions).
    working: Option<crate::quick_actions::Working>,
    /// Failures the user has not looked at yet: the Activity badge
    /// (spec 12 §1: "unacknowledged errors"). Cleared when Activity is shown.
    unacknowledged: usize,
    /// The Settings window, once it is open. The shell owns it so the title
    /// bar, the shortcut and a page's "Connect Linear" button all reach the one
    /// window (`docs/spec/12-application.md` §2: a separate window).
    settings_window: Option<(AnyWindowHandle, WeakEntity<SettingsWindow>)>,
    /// The Export to Everhour preview, once it is open (spec 11 §3b). The shell
    /// owns it for the same reason as the Settings window: the title-bar action
    /// brings the one window forward instead of opening a second one.
    export_window: Option<(AnyWindowHandle, WeakEntity<ExportWindow>)>,
    /// Keeps the shell's subscriptions alive for as long as it lives: the
    /// Triage count is drawn in the sidebar (spec 12 §1), the Scheduling page
    /// asks the shell to reveal a sequence in the bucket tree, and the Triage
    /// page asks for the Settings window.
    _subscriptions: Vec<Subscription>,
}

impl AppView {
    /// Build the shell and its page views on the given services.
    ///
    /// The app body takes focus so the pages' shortcuts work immediately; views
    /// move focus inside themselves when they need it.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let triage_view = cx.new(|cx| TriageView::new(services.clone(), window, cx));
        // Both other views build component states of their own, so they need
        // the window the shell is opening in.
        let buckets_view = cx.new(|cx| BucketsView::new(services.clone(), window, cx));
        let schedule_view = cx.new(|cx| ScheduleView::new(services.clone(), window, cx));
        let worklog_view = cx.new(|cx| WorklogView::new(services.clone(), window, cx));
        let activity_view = cx.new(|cx| ActivityView::new(services.clone(), window, cx));
        let status = services.jobs().status();

        let subscriptions = vec![
            // The Triage count is drawn in the sidebar (spec 12 §1), so the
            // shell re-renders when the page changes what it shows.
            cx.observe(&triage_view, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &schedule_view,
                window,
                |this, _, event: &ScheduleEvent, window, cx| match event {
                    ScheduleEvent::ShowInBuckets { identifier } => {
                        this.show_in_buckets(identifier, window, cx);
                    }
                },
            ),
            // The Triage empty state's "Open Settings › Linear" button: only
            // the shell can open a window.
            cx.subscribe_in(
                &triage_view,
                window,
                |this, _, event: &TriageEvent, window, cx| match event {
                    TriageEvent::ConnectLinear => {
                        this.open_settings(SettingsSection::Linear, window, cx);
                    }
                    TriageEvent::ShowInBuckets { identifier } => {
                        this.show_in_buckets(identifier, window, cx);
                    }
                },
            ),
            // The Work log's "Locate in buckets": the same shell command as the
            // other pages' (spec 08).
            cx.subscribe_in(
                &worklog_view,
                window,
                |this, _, event: &WorklogEvent, window, cx| match event {
                    WorklogEvent::ShowInBuckets { identifier } => {
                        this.show_in_buckets(identifier, window, cx);
                    }
                },
            ),
        ];

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let mut view = Self {
            focus_handle,
            page: Page::Triage,
            page_settled: false,
            services,
            triage_view,
            buckets_view,
            schedule_view,
            worklog_view,
            activity_view,
            status,
            working: None,
            unacknowledged: 0,
            settings_window: None,
            export_window: None,
            _subscriptions: subscriptions,
        };
        view.watch_jobs(window, cx);
        view.watch_work(cx);
        view.tell_triage_the_page(cx);
        view.restore_page(cx);
        view.open_first_start_settings(window, cx);
        view
    }

    /// Tell the Triage page whether the shell draws it.
    ///
    /// Its list owns the keyboard of its page: it takes it when its rows are
    /// there and its page is the one on screen (spec 12 §1 — the shell owns the
    /// navigation, so it is the one that knows which page is drawn). Told once
    /// per change of page, and once at start-up.
    fn tell_triage_the_page(&self, cx: &mut Context<Self>) {
        let shown = self.page == Page::Triage;
        self.triage_view.update(cx, |view, _| view.set_shown(shown));
    }

    /// Follow the background jobs: a failure raises the notification of
    /// spec 12 §1 (one line, the hint of §4, and a **Details** action that
    /// opens the run in Activity), and every change of status redraws the
    /// panel.
    fn watch_jobs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut events = self.services.jobs().subscribe();
        let this = cx.entity().downgrade();
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(event) = events.recv().await {
                let Outcome::Failed { message, hint } = event.outcome() else {
                    continue;
                };
                let job = event.job();
                let run = event.run_id();
                let text = match hint {
                    Some(hint) => format!("{message} — {hint}"),
                    None => message.clone(),
                };
                if view
                    .update(cx, |view, cx| {
                        // A failure the user is looking at, on Activity, is
                        // acknowledged by that: the badge counts the ones that
                        // are not (spec 12 §1).
                        if view.page != Page::Activity {
                            view.unacknowledged += 1;
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                let failures = this.clone();
                let _ = cx.update(|window, cx| {
                    window.push_notification(
                        Notification::error(text)
                            .id::<JobFailure>()
                            .action(move |_, _, _| {
                                let failures = failures.clone();
                                Button::new("notification-details")
                                    .small()
                                    .label("Details")
                                    .on_click(move |_, window, cx| {
                                        let view = failures.clone();
                                        let _ = view.update(cx, |view, cx| {
                                            view.show_run(job, run, cx);
                                        });
                                        window.remove_notification::<JobFailure>(cx);
                                    })
                            }),
                        cx,
                    );
                });
            }
        })
        .detach();

        let mut status = self.status.clone();
        cx.spawn(async move |this, cx| {
            while status.changed().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Keep the status panel's work row on what this machine is working on
    /// (`docs/spec/08-ui.md` §Quick actions).
    ///
    /// The marker is written by a page and read here, so the panel says the
    /// same thing the row tags do. Nothing is polled: the row follows the work
    /// events the pages announce.
    fn watch_work(&self, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let mut events = services.subscribe();

        cx.spawn(async move |this, cx| {
            let mut working = load_working(&services).await;
            if this
                .update(cx, |view, cx| {
                    view.working = working.clone();
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            while let Ok(kind) = events.recv().await {
                if kind != DataChanged::Work {
                    continue;
                }
                working = load_working(&services).await;
                if this
                    .update(cx, |view, cx| {
                        view.working = working.clone();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Open the Settings window on `section`, or bring its window forward when
    /// it is already open and show `section` there.
    pub fn open_settings(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((handle, view)) = self.settings_window.clone() {
            let shown = view.update(cx, |view, cx| {
                view.select_section(section, cx);
                true
            });
            if shown.is_ok() {
                let _ = handle.update(cx, |_, window: &mut Window, _| window.activate_window());
                return;
            }
            // The window was closed: open a new one.
            self.settings_window = None;
        }

        let services = self.services.clone();
        let opened = gpui_kit::open_window(crate::settings::options(), cx, |window, cx| {
            window.set_window_title(crate::settings::window::TITLE);
            cx.new(|cx| SettingsWindow::new(services, section, window, cx))
        });
        match opened {
            Ok((handle, view)) => {
                self.settings_window = Some((handle, view.downgrade()));
            }
            Err(error) => {
                tracing::error!(%error, "cannot open the Settings window");
                window.push_notification(
                    "Could not open the Settings window; see the log for the reason.",
                    cx,
                );
            }
        }
    }

    /// Open the Export to Everhour preview (`docs/spec/11-everhour-export.md`
    /// §3b), or bring its window forward when it is already open.
    ///
    /// The window only exists while an Everhour account is configured: the
    /// title-bar action that reaches it is drawn from the same fact.
    pub fn open_export(&mut self, cx: &mut Context<Self>) {
        if let Some((handle, view)) = self.export_window.clone()
            && view.read_with(cx, |_, _| ()).is_ok()
        {
            let _ = handle.update(cx, |_, window: &mut Window, _| window.activate_window());
            return;
        }

        let services = self.services.clone();
        let opened = gpui_kit::open_window(crate::export::options(), cx, |window, cx| {
            window.set_window_title(EXPORT_TITLE);
            cx.new(|cx| ExportWindow::new(services, window, cx))
        });
        match opened {
            Ok((handle, view)) => {
                self.export_window = Some((handle, view.downgrade()));
            }
            Err(error) => {
                tracing::error!(%error, "cannot open the Export to Everhour window");
            }
        }
    }

    /// The Export to Everhour preview, once it is open. The UI tests and the
    /// screenshot driver reach into it; the shell itself does not.
    pub fn export_window(&self) -> Option<(AnyWindowHandle, WeakEntity<ExportWindow>)> {
        self.export_window.clone()
    }

    /// Whether an Everhour account is configured: the status row of the export
    /// job exists and is not the "not configured" one
    /// (`docs/spec/12-application.md` §1, "Everhour only if configured").
    fn export_configured(&self) -> bool {
        self.status
            .borrow()
            .get(JobId::EverhourExport)
            .is_some_and(|row| !matches!(row.state(), JobState::NotConfigured { .. }))
    }

    /// First start with an empty database shows the Settings window on Linear
    /// (`docs/spec/12-application.md` §2).
    ///
    /// "Empty" is a fact about the database, not a guess: no Linear account is
    /// connected and no issue is cached.
    fn open_first_start_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let db = self.services.database().clone();
        let receiver = self.services.spawn(async move {
            let accounts = repo::accounts::linear(&db).await?;
            let issues = repo::issues::list(&db).await?;
            Ok::<_, anyhow::Error>(accounts.is_empty() && issues.is_empty())
        });

        cx.spawn_in(window, async move |this, cx| {
            let first_start = match receiver.await {
                Ok(Ok(first_start)) => first_start,
                Ok(Err(error)) => {
                    tracing::error!(%error, "cannot tell whether this is a first start");
                    false
                }
                Err(_) => {
                    tracing::error!("the task that reads the accounts stopped");
                    false
                }
            };
            if !first_start {
                return;
            }
            let _ = this.update_in(cx, |view, window, cx| {
                view.open_settings(SettingsSection::Linear, window, cx);
            });
        })
        .detach();
    }

    /// Show the Work buckets page with the row of `identifier` revealed: its
    /// buckets expanded, the row selected and scrolled into view (spec 08:
    /// "Locate in buckets", from Triage, Scheduling and the Work log).
    ///
    /// The pages are separate views that never talk to each other; the shell
    /// owns both, so it is the one that can answer the request — and the only
    /// one that can say so when the answer is that the ticket is in no bucket.
    fn show_in_buckets(&mut self, identifier: &str, window: &mut Window, cx: &mut Context<Self>) {
        let revealed = self
            .buckets_view
            .update(cx, |view, cx| view.reveal(identifier, window, cx));
        if revealed == Reveal::Nowhere {
            // The command promises a row in the tree: a ticket that is in no
            // bucket has none, and saying so beats switching to a tree that
            // selected nothing (spec 08: "Locate in buckets").
            window.push_notification(
                Notification::info(format!("{identifier} is in no bucket.")),
                cx,
            );
            return;
        }
        self.select_page(Page::Buckets, cx);
    }

    /// The services this shell and its views run on.
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// The Work buckets page. The screenshot driver reaches into it to set a
    /// scenario up; the page itself does not.
    pub fn buckets_view(&self) -> &Entity<BucketsView> {
        &self.buckets_view
    }

    /// The Triage page. The UI tests reach into it to read what the tab keeps
    /// (the picker's filter); the shell itself only reads its count.
    #[cfg(any(test, feature = "test-support"))]
    pub fn triage_view(&self) -> &Entity<TriageView> {
        &self.triage_view
    }

    /// The Work log page. The screenshot driver asks it which ticket to select
    /// so its capture shows a filled detail pane; nothing else reaches into it.
    pub fn worklog_view(&self) -> &Entity<WorklogView> {
        &self.worklog_view
    }

    /// Show `page`, keeping the rest of the shell as it is, and remember the
    /// choice for the next start (spec 12 §1: `setting["ui.last_page"]`).
    pub fn select_page(&mut self, page: Page, cx: &mut Context<Self>) {
        // The choice settles the page: an answer that arrives late must not
        // navigate away from what the user asked for.
        self.page_settled = true;
        // Activity is where the failures are read: opening it acknowledges
        // them (spec 12 §1: the badge counts *unacknowledged* errors).
        if page == Page::Activity {
            self.unacknowledged = 0;
        }
        if self.page == page {
            cx.notify();
            return;
        }
        self.page = page;
        self.persist_page(page);
        self.tell_triage_the_page(cx);
        cx.notify();
    }

    /// Show Activity filtered on `job` (a click on the status panel).
    pub fn open_activity(&mut self, job: Option<String>, cx: &mut Context<Self>) {
        self.activity_view
            .update(cx, |view, cx| view.filter_job(job, cx));
        self.select_page(Page::Activity, cx);
    }

    /// Show one run in Activity — the **Details** action of a failure
    /// notification (spec 12 §1).
    pub fn show_run(&mut self, job: JobId, run: i32, cx: &mut Context<Self>) {
        self.activity_view
            .update(cx, |view, cx| view.show_run_of(job.key(), run, cx));
        self.select_page(Page::Activity, cx);
    }

    /// Open on the page the settings remember (spec 12 §1).
    ///
    /// The setting lives in the database, which is read on the runtime, so the
    /// first frames show the default page and this replaces it when the answer
    /// arrives.
    fn restore_page(&mut self, cx: &mut Context<Self>) {
        let db = self.services.database().clone();
        let receiver = self.services.spawn(async move {
            match repo::settings::get::<String>(&db, LAST_PAGE_KEY).await? {
                Some(key) => match Page::from_key(&key) {
                    Some(page) => Ok(Some(page)),
                    // A key that names no page is a corrupted setting, not a
                    // page to guess at.
                    None => Err(anyhow::anyhow!("{LAST_PAGE_KEY} names no page: {key:?}")),
                },
                None => Ok(None),
            }
        });

        cx.spawn(async move |this, cx| {
            let restored = match receiver.await {
                Ok(Ok(page)) => page,
                Ok(Err(error)) => {
                    tracing::error!(%error, "cannot open the last page");
                    None
                }
                Err(_) => {
                    tracing::error!("the task that reads {LAST_PAGE_KEY} stopped");
                    None
                }
            };
            let _ = this.update(cx, |view, cx| view.apply_restored_page(restored, cx));
        })
        .detach();
    }

    /// Show the page the settings named, unless the user already chose one.
    fn apply_restored_page(&mut self, page: Option<Page>, cx: &mut Context<Self>) {
        if self.page_settled {
            return;
        }
        self.page_settled = true;
        let Some(page) = page else {
            return;
        };
        self.page = page;
        self.tell_triage_the_page(cx);
        cx.notify();
    }

    /// Write the shown page to the settings.
    ///
    /// Best effort: the shell already shows the page, and a failed settings
    /// write only costs the remembered one.
    fn persist_page(&self, page: Page) {
        let db = self.services.database().clone();
        let key = page.key().to_owned();
        // Nothing waits for the settings write.
        drop(self.services.spawn(async move {
            if let Err(error) = repo::settings::set(&db, LAST_PAGE_KEY, &key).await {
                tracing::error!(%error, "cannot save {LAST_PAGE_KEY}");
            }
        }));
    }

    /// The window's title bar (spec 12 §1).
    ///
    /// *Sync now* runs what **Sync now** covers and is disabled, with a
    /// spinner, while those jobs run. The remaining action — *Export to
    /// Everhour…* — belongs to the export (T18). The bar lays its children out
    /// with `justify_between`, so each one is another child on the right.
    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let syncing = self.status.borrow().any_running(JobId::covered_by_sync_now);

        TitleBar::new()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .font_medium()
                    .child(SharedString::from(crate::window::TITLE)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(SYNC_NOW_ID)
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::RefreshCw))
                            .label("Sync now")
                            .loading(syncing)
                            .disabled(syncing)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let _ = cx;
                                this.services.jobs().sync_now();
                            })),
                    )
                    .when(self.export_configured(), |bar| {
                        bar.child(
                            Button::new(EXPORT_ID)
                                .ghost()
                                .small()
                                .label("Export to Everhour…")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_export(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new(OPEN_SETTINGS_ID)
                            .ghost()
                            .small()
                            .label("Settings…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings_from_setting(window, cx);
                            })),
                    ),
            )
    }

    /// Open the Settings window on the section it was last left on
    /// (`setting["ui.settings_section"]`), Linear when there is none.
    fn open_settings_from_setting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let db = self.services.database().clone();
        let receiver = self
            .services
            .spawn(async move { repo::settings::get::<String>(&db, LAST_SECTION_KEY).await });

        cx.spawn_in(window, async move |this, cx| {
            let section = match receiver.await {
                Ok(Ok(Some(key))) => section_from_key(&key),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    tracing::error!(%error, "cannot read {LAST_SECTION_KEY}");
                    None
                }
                Err(_) => {
                    tracing::error!("the task that reads {LAST_SECTION_KEY} stopped");
                    None
                }
            }
            // A setting that names no section (a corrupted value, or a store
            // that cannot be read) is not a section to guess at: Linear is
            // where a first start begins (spec 12 §2).
            .unwrap_or(SettingsSection::Linear);
            let _ = this.update_in(cx, |view, window, cx| {
                view.open_settings(section, window, cx);
            });
        })
        .detach();
    }

    /// The sidebar: the navigation block and the status panel of spec 12 §1.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        let snapshot = self.status.borrow().clone();
        let panel = status_panel(
            &snapshot,
            self.working.as_ref(),
            self.services.now(),
            cx,
            move |action, window, cx| {
                let _ = this.update(cx, |view, cx| match action {
                    StatusAction::OpenActivity(job) => view.open_activity(Some(job.key()), cx),
                    StatusAction::OpenSettings(job) => {
                        view.open_settings(job.section(), window, cx);
                    }
                });
            },
        );

        Sidebar::new(SIDEBAR_ID)
            // Nothing collapses the sidebar yet: it carries labelled
            // destinations and no icons to fall back on.
            .collapsible(SidebarCollapsible::None)
            .children(
                Page::ALL
                    .map(|page| NavItem::new(page, page == self.page, self.page_badge(page, cx))),
            )
            .footer(panel)
    }

    /// The count a page carries in the sidebar, once it has one loaded.
    ///
    /// Nothing is drawn while the rows load — a count is a claim about data —
    /// and an empty page carries no badge, where a permanent "0" would only be
    /// noise (spec 08 §Shell).
    fn page_badge(&self, page: Page, cx: &App) -> Option<usize> {
        match page {
            Page::Triage => self.triage_view.read(cx).count().filter(|count| *count > 0),
            // The unacknowledged errors of spec 12 §1.
            Page::Activity => (self.unacknowledged > 0).then_some(self.unacknowledged),
            Page::Buckets | Page::Schedule | Page::Worklog => None,
        }
    }

    /// The current page, drawn from the view the shell keeps alive for it.
    fn render_content(&self) -> impl IntoElement + use<> {
        match self.page {
            Page::Triage => self.triage_view.clone().into_any_element(),
            Page::Buckets => self.buckets_view.clone().into_any_element(),
            Page::Schedule => self.schedule_view.clone().into_any_element(),
            Page::Worklog => self.worklog_view.clone().into_any_element(),
            Page::Activity => self.activity_view.clone().into_any_element(),
        }
    }
}

impl Render for AppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title_bar = self.render_title_bar(cx);
        let sidebar = self.render_sidebar(cx);
        let content = self.render_content();

        div()
            .id(APP_VIEW_ID)
            // The body is the window's main region: the focused element needs a
            // role of its own, or assistive technology announces the whole window.
            .role(Role::Main)
            .key_context(KEY_CONTEXT)
            .test_support()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ShowTriage, _window, cx| {
                this.select_page(Page::Triage, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowBuckets, _window, cx| {
                this.select_page(Page::Buckets, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowSchedule, _window, cx| {
                this.select_page(Page::Schedule, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowWorklog, _window, cx| {
                this.select_page(Page::Worklog, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowActivity, _window, cx| {
                this.select_page(Page::Activity, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(title_bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(sidebar)
                    // The page takes the surplus and may shrink around its own
                    // content (Design Guides §Layout patterns).
                    .child(div().flex_1().min_w_0().min_h_0().child(content)),
            )
    }
}

/// Read what this machine is working on now (`docs/spec/08-ui.md` §Quick
/// actions), on the runtime the caller's services own.
async fn load_working(services: &Services) -> Option<crate::quick_actions::Working> {
    let machine = services
        .settings()
        .work_reports
        .machine_name
        .trim()
        .to_owned();
    if machine.is_empty() {
        return None;
    }
    let database = services.database().clone();
    let receiver = services.spawn(async move {
        crate::quick_actions::working_now(&database, &machine).await
    });
    match receiver.await {
        Ok(Ok(working)) => working,
        Ok(Err(error)) => {
            tracing::error!(%error, "cannot read the manual work in progress");
            None
        }
        Err(_) => None,
    }
}
