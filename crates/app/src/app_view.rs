//! The application shell: window title bar, main tab bar, the active view and
//! the status bar (spec 08, "Shell").
//!
//! The shell owns only navigation and chrome. Each tab's content is an
//! `Entity` created here once and kept alive across tab switches, so a view
//! keeps its selection, scroll position and component state while the user
//! moves between tabs.

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, TitleBar,
    badge::Badge,
    button::{Button, ButtonVariants as _},
    status_bar::StatusBar,
    tab::{Tab, TabBar},
};
use gpui_kit::{
    Action, AnyElement, App, AppContext as _, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyBinding, KeyBindingContextPredicate,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, base::TestSupportExt as _, div,
};

use crate::services::Services;
use crate::views::{BucketsView, ScheduleView, TriageView};

gpui_kit::actions!(autosched, [ShowTriage, ShowBuckets, ShowSchedule]);

/// Element id of the shell root.
pub const APP_VIEW_ID: &str = "app-view";

/// Element id of the main tab bar.
pub const MAIN_TABS_ID: &str = "main-tabs";

/// Element id of the bottom status bar.
pub const STATUS_BAR_ID: &str = "status-bar";

/// Element id of the "Sync now" button.
pub const SYNC_NOW_ID: &str = "sync-now";

/// Key context of the app body.
///
/// The tab shortcuts are bound to this context and the app body is focused on
/// startup, so `secondary-1/2/3` reach the shell without stealing focus from a
/// view that owns the keyboard.
pub const KEY_CONTEXT: &str = "Autosched";

/// The three destinations of the main tab bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MainTab {
    /// Tickets of mine that are not in a bucket yet.
    Triage,
    /// The bucket tree and its inspector.
    Buckets,
    /// The ordered work suggestions.
    Schedule,
}

impl MainTab {
    /// Every tab, in tab-bar order; a tab's position is its selection index.
    pub const ALL: [MainTab; 3] = [MainTab::Triage, MainTab::Buckets, MainTab::Schedule];

    /// The tab's position in the tab bar, as used by the tab shortcuts.
    pub fn index(self) -> usize {
        match self {
            MainTab::Triage => 0,
            MainTab::Buckets => 1,
            MainTab::Schedule => 2,
        }
    }

    /// The tab's label.
    pub fn label(self) -> &'static str {
        match self {
            MainTab::Triage => "Triage",
            MainTab::Buckets => "Work buckets",
            MainTab::Schedule => "Scheduling",
        }
    }
}

/// Bind the shell's tab shortcuts. Call once during startup, after
/// `gpui_kit::init`.
///
/// The shortcuts are spelled `secondary-1/2/3` (⌘1 on macOS, Ctrl 1 elsewhere).
/// GPUI resolves that alias against the host platform rather than at parse
/// time, so the bindings go through `KeyBinding::load`; a binding that cannot
/// be resolved is a bug in the static definitions below and panics.
pub fn bind_keys(cx: &mut App) {
    let context = Some(Rc::new(
        KeyBindingContextPredicate::parse(KEY_CONTEXT)
            .expect("the shell's key context is a valid predicate"),
    ));

    let mut bindings = Vec::with_capacity(3);
    for (keystrokes, action) in [
        ("secondary-1", Box::new(ShowTriage) as Box<dyn Action>),
        ("secondary-2", Box::new(ShowBuckets) as Box<dyn Action>),
        ("secondary-3", Box::new(ShowSchedule) as Box<dyn Action>),
    ] {
        bindings.push(
            KeyBinding::load(keystrokes, action, context.clone(), false, None, cx)
                .expect("the shell's tab shortcuts are valid keystrokes"),
        );
    }

    cx.bind_keys(bindings);
}

/// The application root view rendered inside the window's `Root`.
pub struct AppView {
    focus_handle: FocusHandle,
    active_tab: MainTab,
    /// Open triage tickets, shown as the Triage tab's badge.
    ///
    /// Zero until the database and a Linear sync exist; a zero count renders
    /// no badge.
    triage_count: usize,
    /// The services injected by the composition root (spec 00, "Runtime
    /// model"): the shell keeps them and hands a clone to every tab view.
    services: Services,
    triage_view: Entity<TriageView>,
    buckets_view: Entity<BucketsView>,
    schedule_view: Entity<ScheduleView>,
}

impl AppView {
    /// Build the shell and its tab views on the given services.
    ///
    /// The app body takes focus so the tab shortcuts work immediately; views
    /// move focus inside themselves when they need it.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let triage_view = cx.new(|cx| TriageView::new(services.clone(), cx));
        let buckets_view = cx.new(|cx| BucketsView::new(services.clone(), cx));
        let schedule_view = cx.new(|cx| ScheduleView::new(services.clone(), cx));

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        Self {
            focus_handle,
            active_tab: MainTab::Triage,
            triage_count: 0,
            services,
            triage_view,
            buckets_view,
            schedule_view,
        }
    }

    /// The services this shell and its views run on.
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// The tab currently shown.
    pub fn active_tab(&self) -> MainTab {
        self.active_tab
    }

    /// Show `tab`, keeping the rest of the shell as it is.
    pub fn select_tab(&mut self, tab: MainTab, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        cx.notify();
    }

    /// Set the number of open triage tickets.
    pub fn set_triage_count(&mut self, count: usize, cx: &mut Context<Self>) {
        if self.triage_count == count {
            return;
        }
        self.triage_count = count;
        cx.notify();
    }

    fn render_title_bar(&self) -> impl IntoElement + use<> {
        TitleBar::new().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(SharedString::from("Autosched")),
        )
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let triage_count = self.triage_count;

        let tab = move |tab: MainTab| {
            let item = Tab::new().label(tab.label());
            // A zero count renders no badge, so it must not leave the gap of one.
            if tab == MainTab::Triage && triage_count > 0 {
                item.suffix(
                    div()
                        .relative()
                        .child(Badge::new().count(triage_count).max(99).small()),
                )
            } else {
                item
            }
        };

        TabBar::new(MAIN_TABS_ID)
            .selected_index(self.active_tab.index())
            .child(tab(MainTab::Triage))
            .child(tab(MainTab::Buckets))
            .child(tab(MainTab::Schedule))
            .on_click(cx.listener(|this, index: &usize, _window, cx| {
                if let Some(tab) = MainTab::ALL.get(*index) {
                    this.select_tab(*tab, cx);
                }
            }))
    }

    fn render_content(&self) -> AnyElement {
        match self.active_tab {
            MainTab::Triage => self.triage_view.clone().into_any_element(),
            MainTab::Buckets => self.buckets_view.clone().into_any_element(),
            MainTab::Schedule => self.schedule_view.clone().into_any_element(),
        }
    }

    /// The bottom status line.
    ///
    /// Every state reads "not connected" until the background jobs exist; the
    /// "Sync now" button stays disabled for the same reason, so it cannot
    /// promise work it cannot do.
    fn render_status_bar(&self) -> impl IntoElement + use<> {
        div().id(STATUS_BAR_ID).test_support().child(
            StatusBar::new()
                .left(SharedString::from("Linear: never synced"))
                .child(SharedString::from("Work reports: none"))
                .right(SharedString::from("Replication: off"))
                .right(
                    Button::new(SYNC_NOW_ID)
                        .small()
                        .ghost()
                        .label("Sync now")
                        .disabled(true)
                        .tooltip("Sync runs once Linear is connected"),
                ),
        )
    }
}

impl Render for AppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.render_content();
        let title_bar = self.render_title_bar();
        let tabs = self.render_tabs(cx);
        let status_bar = self.render_status_bar();

        div()
            .id(APP_VIEW_ID)
            // The body is the window's main region: the focused element needs a
            // role of its own, or assistive technology announces the whole window.
            .role(Role::Main)
            .key_context(KEY_CONTEXT)
            .test_support()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ShowTriage, _window, cx| {
                this.select_tab(MainTab::Triage, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowBuckets, _window, cx| {
                this.select_tab(MainTab::Buckets, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowSchedule, _window, cx| {
                this.select_tab(MainTab::Schedule, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(title_bar)
            .child(tabs)
            .child(div().flex_1().min_h_0().child(content))
            .child(status_bar)
    }
}
