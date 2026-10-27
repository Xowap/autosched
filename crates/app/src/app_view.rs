//! The application shell: window title bar, main tab bar and the active view
//! (spec 08, "Shell").
//!
//! The shell owns only navigation and chrome. Each tab's content is an
//! `Entity` created here once and kept alive across tab switches, so a view
//! keeps its selection, scroll position and component state while the user
//! moves between tabs.
//!
//! The status bar and the triage badge of spec 08 are not drawn yet: they
//! describe Linear sync, ingestion and replication state that no code can
//! produce, and nothing may appear in the UI unless it works.

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, ThemeStyled as _, TitleBar,
    tab::{Tab, TabBar},
};
use gpui_kit::{
    Action, AnyElement, App, AppContext as _, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyBinding, KeyBindingContextPredicate,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, base::TestSupportExt as _, div,
};

use crate::services::Services;
use crate::views::schedule::ScheduleEvent;
use crate::views::{BucketsView, ScheduleView, TriageView};

gpui_kit::actions!(autosched, [ShowTriage, ShowBuckets, ShowSchedule]);

/// Element id of the shell root.
pub const APP_VIEW_ID: &str = "app-view";

/// Element id of the main tab bar.
pub const MAIN_TABS_ID: &str = "main-tabs";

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

    // A tab binds the shortcuts of the commands it owns; the shell only calls
    // them, so one place still owns the key map.
    crate::views::triage::bind_keys(cx);
}

/// The application root view rendered inside the window's `Root`.
pub struct AppView {
    focus_handle: FocusHandle,
    active_tab: MainTab,
    /// The services injected by the composition root (spec 00, "Runtime
    /// model"): the shell keeps them and hands a clone to every tab view.
    services: Services,
    triage_view: Entity<TriageView>,
    buckets_view: Entity<BucketsView>,
    schedule_view: Entity<ScheduleView>,
    /// The sequence the Scheduling tab asked the Work buckets tab to reveal.
    ///
    /// Spec 08: "Show in buckets" switches tab *and* selects the sequence. The
    /// shell is the only owner both tabs share, so the request lands here;
    /// [`AppView::pending_bucket_sequence`] is what the buckets view reads once
    /// it grows its own selection API (T13).
    pending_bucket_sequence: Option<String>,
    /// Keeps the shell's subscriptions alive for as long as it lives: the
    /// Triage tab's count is drawn in the tab bar (spec 08 §Shell), and the
    /// Scheduling tab asks the shell to reveal a sequence in the bucket tree.
    _subscriptions: Vec<Subscription>,
}

impl AppView {
    /// Build the shell and its tab views on the given services.
    ///
    /// The app body takes focus so the tab shortcuts work immediately; views
    /// move focus inside themselves when they need it.
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let triage_view = cx.new(|cx| TriageView::new(services.clone(), window, cx));
        let buckets_view = cx.new(|cx| BucketsView::new(services.clone(), cx));
        let schedule_view = cx.new(|cx| ScheduleView::new(services.clone(), window, cx));

        let subscriptions = vec![
            // The Triage tab's count is drawn in the tab bar (spec 08 §Shell),
            // so the shell re-renders when the tab view changes what it shows.
            cx.observe(&triage_view, |_, _, cx| cx.notify()),
            cx.subscribe(
                &schedule_view,
                |this, _, event: &ScheduleEvent, cx| match event {
                    ScheduleEvent::ShowInBuckets { sequence_root_id } => {
                        this.show_sequence_in_buckets(sequence_root_id, cx);
                    }
                },
            ),
        ];

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        Self {
            focus_handle,
            active_tab: MainTab::Triage,
            services,
            triage_view,
            buckets_view,
            schedule_view,
            pending_bucket_sequence: None,
            _subscriptions: subscriptions,
        }
    }

    /// The sequence the Scheduling tab asked the Work buckets tab to reveal.
    pub fn pending_bucket_sequence(&self) -> Option<&str> {
        self.pending_bucket_sequence.as_deref()
    }

    /// Show the Work buckets tab and ask it to reveal `sequence_root_id`
    /// (spec 08, the explanation panel's "Show in buckets").
    ///
    /// The buckets view grows its own selection API in T13; until then the
    /// request is kept on the shell, which is the only owner both tabs share.
    fn show_sequence_in_buckets(&mut self, sequence_root_id: &str, cx: &mut Context<Self>) {
        self.pending_bucket_sequence = Some(sequence_root_id.to_owned());
        self.select_tab(MainTab::Buckets, cx);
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
        // The Triage tab carries the real number of waiting sequences
        // (spec 08 §Shell). Nothing is drawn while they load — a count is a
        // claim about data — and nothing is drawn for an empty list, where a
        // permanent "0" would only be noise.
        let triage = Tab::new().label(MainTab::Triage.label());
        let triage = match self.triage_view.read(cx).count() {
            Some(0) | None => triage,
            Some(count) => triage.suffix(count_pill(count, cx)),
        };

        TabBar::new(MAIN_TABS_ID)
            .selected_index(self.active_tab.index())
            .child(triage)
            .child(Tab::new().label(MainTab::Buckets.label()))
            .child(Tab::new().label(MainTab::Schedule.label()))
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
}

/// The count a tab carries (spec 08 §Shell: "Triage (badge = count)").
fn count_pill(count: usize, cx: &Context<AppView>) -> impl IntoElement + use<> {
    div()
        .px_1p5()
        .rounded_full_style(cx)
        .bg(cx.theme().muted)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(SharedString::from(count.to_string()))
}

impl Render for AppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.render_content();
        let title_bar = self.render_title_bar();
        let tabs = self.render_tabs(cx);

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
    }
}
