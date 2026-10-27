//! The application shell of `docs/spec/12-application.md` §1: the window's
//! title bar, the sidebar that navigates between the pages of spec 08, and the
//! current page.
//!
//! The shell owns only navigation and chrome ([`crate::shell`] holds the pieces
//! and the extension points). Each page's content is an `Entity` created here
//! once and kept alive across navigation, so a page keeps its selection, scroll
//! position and component state while the user moves between pages.
//!
//! The status panel, the title-bar actions and the Activity page of spec 12 §1
//! are not drawn yet: they describe Linear sync, ingestion and replication state
//! that no code can produce, and nothing may appear in the UI unless it works.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme as _, TitleBar,
    sidebar::{Sidebar, SidebarCollapsible},
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div,
};

use autosched_db::repo;

use crate::data::RowId;
use crate::services::Services;
use crate::shell::{
    KEY_CONTEXT, LAST_PAGE_KEY, NavItem, NavMenu, Page, ShowBuckets, ShowSchedule, ShowTriage,
};
use crate::views::schedule::ScheduleEvent;
use crate::views::{BucketsView, ScheduleView, TriageView};

/// Element id of the shell root.
pub const APP_VIEW_ID: &str = "app-view";

/// Element id of the sidebar that navigates between the pages.
const SIDEBAR_ID: &str = "sidebar";

/// Bind the pages' shortcuts. Call once during startup, after `gpui_kit::init`.
pub fn bind_keys(cx: &mut App) {
    Page::bind_keys(cx);

    // A page binds the shortcuts of the commands it owns; the shell only calls
    // them, so one place still owns the key map.
    crate::views::triage::bind_keys(cx);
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
    /// Keeps the shell's subscriptions alive for as long as it lives: the
    /// Triage count is drawn in the sidebar (spec 12 §1), and the Scheduling
    /// page asks the shell to reveal a sequence in the bucket tree.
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

        let subscriptions = vec![
            // The Triage count is drawn in the sidebar (spec 12 §1), so the
            // shell re-renders when the page changes what it shows.
            cx.observe(&triage_view, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &schedule_view,
                window,
                |this, _, event: &ScheduleEvent, window, cx| match event {
                    ScheduleEvent::ShowInBuckets { sequence_root_id } => {
                        this.show_sequence_in_buckets(sequence_root_id, window, cx);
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
            _subscriptions: subscriptions,
        };
        view.restore_page(cx);
        view
    }

    /// Show the Work buckets page and select `sequence_root_id` in its tree
    /// (spec 08, the explanation panel's "Show in buckets").
    ///
    /// The pages are separate views that never talk to each other; the shell
    /// owns both, so it is the one that can answer the request.
    fn show_sequence_in_buckets(
        &mut self,
        sequence_root_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = RowId::Sequence(sequence_root_id.to_owned());
        self.buckets_view
            .update(cx, |view, cx| view.select(Some(selection), window, cx));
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

    /// The page currently shown.
    pub fn page(&self) -> Page {
        self.page
    }

    /// Show `page`, keeping the rest of the shell as it is, and remember the
    /// choice for the next start (spec 12 §1: `setting["ui.last_page"]`).
    pub fn select_page(&mut self, page: Page, cx: &mut Context<Self>) {
        // The choice settles the page: an answer that arrives late must not
        // navigate away from what the user asked for.
        self.page_settled = true;
        if self.page == page {
            return;
        }
        self.page = page;
        self.persist_page(page);
        cx.notify();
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
    /// Title bar actions belong to the jobs that back them, so they arrive with
    /// those tasks: *Sync now* with the JobRunner (T15), *Export to Everhour…*
    /// with the export (T18) and the settings button with the Settings window
    /// (T19). The bar lays its children out with `justify_between`, so the
    /// first of them is one more child on the right.
    fn render_title_bar(&self) -> impl IntoElement + use<> {
        TitleBar::new().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .font_medium()
                .child(SharedString::from(crate::window::TITLE)),
        )
    }

    /// The sidebar: the navigation block of spec 12 §1.
    ///
    /// The status panel of spec 12 §1 goes into this element's footer, one row
    /// per background job, once the JobRunner reports them (T15).
    fn render_sidebar(&self, cx: &App) -> impl IntoElement + use<> {
        let nav = NavMenu::new(
            Page::ALL.map(|page| NavItem::new(page, page == self.page, self.page_badge(page, cx))),
        );

        Sidebar::new(SIDEBAR_ID)
            // Nothing collapses the sidebar yet: it carries labelled
            // destinations and no icons to fall back on.
            .collapsible(SidebarCollapsible::None)
            .child(nav)
    }

    /// The count a page carries in the sidebar, once it has one loaded.
    ///
    /// Nothing is drawn while the rows load — a count is a claim about data —
    /// and an empty page carries no badge, where a permanent "0" would only be
    /// noise (spec 08 §Shell).
    fn page_badge(&self, page: Page, cx: &App) -> Option<usize> {
        match page {
            Page::Triage => self.triage_view.read(cx).count().filter(|count| *count > 0),
            Page::Buckets | Page::Schedule => None,
        }
    }

    /// The current page, drawn from the view the shell keeps alive for it.
    fn render_content(&self) -> impl IntoElement + use<> {
        match self.page {
            Page::Triage => self.triage_view.clone().into_any_element(),
            Page::Buckets => self.buckets_view.clone().into_any_element(),
            Page::Schedule => self.schedule_view.clone().into_any_element(),
        }
    }
}

impl Render for AppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title_bar = self.render_title_bar();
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
