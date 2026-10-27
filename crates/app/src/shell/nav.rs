//! The sidebar's navigation (spec 12 §1): one row per [`Page`], in `Page::ALL`
//! order.
//!
//! The rows are the kit's own [`SidebarMenuItem`], so their hover, selected and
//! accessible states behave like every other GPUI Kit sidebar instead of being
//! a second, drifting copy of that treatment. What this module adds is
//! Autosched's own: the page each row opens, and the real count it carries.
//!
//! A row is rendered through [`SidebarItem::render`] because that is where its
//! element id comes from. A `Sidebar` numbers its children by position, while
//! spec 12 §1 names the destinations (`("nav", page)`): an id the UI tests, the
//! screenshot driver and the e2e harness target must survive a change to the
//! navigation order.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Collapsible, ThemeStyled as _,
    sidebar::{SidebarItem, SidebarMenuItem},
};
use gpui_kit::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::shell::Page;

/// Element id of the sidebar row of `page` (spec 12 §1: `("nav", page)`).
pub fn nav_id(page: Page) -> ElementId {
    (ElementId::from("nav"), page.key().to_owned()).into()
}

/// Element id of the count `page` carries in the sidebar, when it has one.
pub fn count_id(page: Page) -> ElementId {
    (ElementId::from("nav-count"), page.key().to_owned()).into()
}

/// One destination in the navigation.
#[derive(Clone)]
pub(crate) struct NavItem {
    page: Page,
    /// Whether the shell shows this page. The selected destination is part of
    /// the information model (Design Guides §Interaction states), not hover
    /// polish.
    active: bool,
    /// The count the page carries, once it is loaded (spec 12 §1: "Triage
    /// (badge = real count)").
    badge: Option<usize>,
}

impl NavItem {
    /// The row of `page`, selected or not, with the count it carries.
    pub(crate) fn new(page: Page, active: bool, badge: Option<usize>) -> Self {
        Self {
            page,
            active,
            badge,
        }
    }
}

impl Collapsible for NavItem {
    /// The sidebar keeps its labels.
    ///
    /// Nothing collapses it yet: an icon-only sidebar needs icons, and spec 12
    /// §1 draws the destinations as labelled rows.
    fn collapsed(self, _collapsed: bool) -> Self {
        self
    }

    fn is_collapsed(&self) -> bool {
        false
    }
}

impl SidebarItem for NavItem {
    /// The kit's row, wearing the id spec 12 §1 gives the destination.
    fn render(
        self,
        _id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let page = self.page;
        let active = self.active;

        // The click dispatches the same action the page's shortcut does, so one
        // handler in the shell answers both (spec 12 §1: `secondary-1…5`).
        let row = SidebarMenuItem::new(page.label())
            .active(active)
            .on_click(move |_, window, cx| window.dispatch_action(page.action(), cx));
        // A count is a claim about data, so it joins the row only once it is
        // loaded.
        let row = match self.badge {
            Some(count) => row.suffix(move |_, cx| count_pill(page, count, active, cx)),
            None => row,
        };

        // The row keeps the kit's own treatment (`active` above, and the hover
        // and selected surfaces that come with it) under the id the rest of the
        // app targets it by.
        SidebarItem::render(row, nav_id(page), window, cx)
    }
}

/// The count pill of a page's row.
///
/// The pill sits on the row's own surface, so it takes the sidebar's background
/// on the selected row and the sidebar's accent on a resting one: the two
/// sidebar tokens the theme keeps apart in both modes, instead of a neutral
/// fill that collapses into one of them. Its text is the accent's foreground,
/// which the theme keeps readable on both.
fn count_pill(page: Page, count: usize, active: bool, cx: &App) -> impl IntoElement + use<> {
    div()
        .id(count_id(page))
        .aria_label(SharedString::from(count.to_string()))
        .test_support()
        .px_1p5()
        .rounded_full_style(cx)
        .bg(if active {
            cx.theme().tokens.sidebar
        } else {
            cx.theme().tokens.sidebar_accent
        })
        .text_xs()
        .text_color(cx.theme().sidebar_accent_foreground)
        .child(SharedString::from(count.to_string()))
}
