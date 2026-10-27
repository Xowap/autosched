//! The shell's destinations and the header band every page starts with
//! (`docs/spec/12-application.md` §1).
//!
//! A [`Page`] is everything the shell needs to know about a destination: the
//! name the sidebar shows, the setting key it is remembered under, the element
//! ids of its navigation item, the view it renders and the shortcut that shows
//! it. The pages of the sidebar are, in order, the three of spec 08, then
//! T21's Work log and T15's Activity (spec 12 §1 draws them in that order, and
//! a page's position is its shortcut number).

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex};
use gpui_kit::{
    Action, AnyElement, App, ElementId, InteractiveElement as _, IntoElement, KeyBinding,
    KeyBindingContextPredicate, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, rems,
};

use crate::shell::space;
use crate::views::{
    ACTIVITY_VIEW_ID, BUCKETS_VIEW_ID, SCHEDULE_VIEW_ID, TRIAGE_VIEW_ID, WORKLOG_VIEW_ID,
};

/// Key context of the app body.
///
/// The pages' shortcuts are bound to this context and the app body is focused
/// on startup, so `secondary-1…5` reach the shell without stealing focus from
/// a page view that owns the keyboard.
pub const KEY_CONTEXT: &str = "Autosched";

/// The setting the shell remembers the last page in (spec 12 §1).
pub const LAST_PAGE_KEY: &str = "ui.last_page";

gpui_kit::actions!(
    autosched,
    [
        ShowTriage,
        ShowBuckets,
        ShowSchedule,
        ShowWorklog,
        ShowActivity,
        OpenSettings
    ]
);

/// A destination of the sidebar (spec 12 §1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    /// Tickets of mine that are not in a bucket yet.
    Triage,
    /// The bucket tree and its inspector.
    Buckets,
    /// The ordered work suggestions.
    Schedule,
    /// What the work reports say was worked on, and when (spec 14).
    Worklog,
    /// What the application did, and why (spec 12 §3).
    Activity,
}

impl Page {
    /// Every page, in sidebar order; a page's position is its shortcut number.
    pub const ALL: [Page; 5] = [
        Page::Triage,
        Page::Buckets,
        Page::Schedule,
        Page::Worklog,
        Page::Activity,
    ];

    /// The name the settings and the element ids use (spec 12 §1:
    /// `setting["ui.last_page"]` holds it).
    pub fn key(self) -> &'static str {
        match self {
            Page::Triage => "triage",
            Page::Buckets => "buckets",
            Page::Schedule => "schedule",
            Page::Worklog => "worklog",
            Page::Activity => "activity",
        }
    }

    /// The name the sidebar shows.
    pub fn label(self) -> &'static str {
        match self {
            Page::Triage => "Triage",
            Page::Buckets => "Work buckets",
            Page::Schedule => "Scheduling",
            Page::Worklog => "Work log",
            Page::Activity => "Activity",
        }
    }

    /// The page a persisted [`Page::key`] names, or `None` when it names no
    /// page at all (a hand-edited setting, or a page a later version removed).
    pub fn from_key(key: &str) -> Option<Page> {
        Self::ALL.into_iter().find(|page| page.key() == key)
    }

    /// The id of the view this page renders, as the UI tests and the screenshot
    /// driver find it.
    pub fn view_id(self) -> &'static str {
        match self {
            Page::Triage => TRIAGE_VIEW_ID,
            Page::Buckets => BUCKETS_VIEW_ID,
            Page::Schedule => SCHEDULE_VIEW_ID,
            Page::Worklog => WORKLOG_VIEW_ID,
            Page::Activity => ACTIVITY_VIEW_ID,
        }
    }

    /// The keystroke that shows the page (spec 12 §1: `secondary-1…5`).
    ///
    /// The alias resolves against the host platform (⌘ on macOS, Ctrl
    /// elsewhere), which is why the bindings go through [`KeyBinding::load`].
    /// The numbers follow the sidebar order: Work log is 4, where spec 12 §1
    /// lists it, and Activity 5.
    pub fn shortcut(self) -> &'static str {
        match self {
            Page::Triage => "secondary-1",
            Page::Buckets => "secondary-2",
            Page::Schedule => "secondary-3",
            Page::Worklog => "secondary-4",
            Page::Activity => "secondary-5",
        }
    }

    /// The action that shows the page (GPUI's Command: the navigation command
    /// of one destination, answered by the shell).
    ///
    /// Clicking the sidebar row dispatches it and so does its shortcut, so both
    /// paths end in the shell's one handler per page.
    pub fn action(self) -> Box<dyn Action> {
        match self {
            Page::Triage => Box::new(ShowTriage),
            Page::Buckets => Box::new(ShowBuckets),
            Page::Schedule => Box::new(ShowSchedule),
            Page::Worklog => Box::new(ShowWorklog),
            Page::Activity => Box::new(ShowActivity),
        }
    }

    /// Bind every page's shortcut to [`KEY_CONTEXT`]. Call once during startup,
    /// after `gpui_kit::init`.
    ///
    /// A shortcut that cannot be resolved is a bug in the static definitions
    /// above and panics here, at startup, rather than silently doing nothing.
    pub fn bind_keys(cx: &mut App) {
        let context = Some(Rc::new(
            KeyBindingContextPredicate::parse(KEY_CONTEXT)
                .expect("the shell's key context is a valid predicate"),
        ));

        let bindings = Page::ALL
            .into_iter()
            .map(|page| {
                KeyBinding::load(
                    page.shortcut(),
                    page.action(),
                    context.clone(),
                    false,
                    None,
                    cx,
                )
                .expect("the pages' shortcuts are valid keystrokes")
            })
            .collect::<Vec<_>>();

        cx.bind_keys(bindings);
    }
}

/// The header band of a page: its title and the actions that belong to the page
/// as a whole (Design Guides §Visual language: "the window or page title
/// identifies the current object"; §Layout patterns: a sidebar workspace keeps
/// the destination visible while the content changes).
///
/// A page builds its own header as the first child of its root, so the band and
/// its actions stay with the logic they run.
#[derive(IntoElement)]
pub struct PageHeader {
    page: Page,
    actions: Vec<AnyElement>,
    trailing: Option<AnyElement>,
}

impl PageHeader {
    /// The header of `page`.
    pub fn new(page: Page) -> Self {
        Self {
            page,
            actions: Vec::new(),
            trailing: None,
        }
    }

    /// A page-level action, in reading order after the title.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }

    /// Quiet page-level information, at the trailing edge of the band.
    pub fn trailing(mut self, trailing: impl IntoElement) -> Self {
        self.trailing = Some(trailing.into_any_element());
        self
    }

    /// Element id of the header of `page`; the UI tests read its title from it.
    pub fn id(page: Page) -> ElementId {
        (ElementId::from("page-header"), page.key().to_owned()).into()
    }
}

impl RenderOnce for PageHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .id(Self::id(self.page))
            .role(Role::Heading)
            .aria_label(SharedString::from(self.page.label()))
            .test_support()
            .flex_none()
            .items_center()
            .gap(rems(space::BLOCK_GAP))
            .px(rems(space::PAGE_PAD))
            .py(rems(space::BLOCK_GAP))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().font_medium().child(self.page.label()))
            .children(self.actions)
            .child(div().flex_1())
            .children(self.trailing)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn every_page_has_a_distinct_key_label_and_shortcut() {
        for page in Page::ALL {
            assert_eq!(Page::from_key(page.key()), Some(page));
            assert!(!page.label().is_empty());
        }

        for (ix, page) in Page::ALL.into_iter().enumerate() {
            assert_eq!(page.shortcut(), format!("secondary-{}", ix + 1));
        }
    }

    #[test]
    fn a_key_that_names_no_page_is_not_a_page() {
        assert_eq!(Page::from_key("work-log"), None);
        assert_eq!(Page::from_key("pages"), None);
        assert_eq!(Page::from_key(""), None);
    }

    #[test]
    fn the_sidebar_order_is_the_shortcut_order_of_spec_12() {
        assert_eq!(
            Page::ALL.map(Page::key),
            ["triage", "buckets", "schedule", "worklog", "activity"],
            "spec 12 §1 lists the Work log before Activity"
        );
        assert_eq!(Page::Worklog.shortcut(), "secondary-4");
        assert_eq!(
            Page::Activity.shortcut(),
            "secondary-5",
            "adding the Work log moved Activity's shortcut"
        );
    }
}
