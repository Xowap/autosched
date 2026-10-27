//! The sidebar's navigation block (spec 12 §1): one item per [`Page`], in
//! `Page::ALL` order.
//!
//! The block is a [`SidebarItem`] of the shell's [`Sidebar`], so the sidebar
//! owns the surface, the width and the scrolling of the navigation while the
//! items here own their ids, their selected state and the count they carry
//! (spec 12 §1 fixes those ids as `("nav", page)`).
//!
//! [`Sidebar`]: gpui_kit::component::sidebar::Sidebar

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Collapsible, StyledExt as _, ThemeStyled as _, h_flex, sidebar::SidebarItem,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::shell::Page;

/// Element id of the navigation block; the items are its `("nav", page)`
/// children (spec 12 §1).
pub const NAV_ID: &str = "nav";

/// Element id of the sidebar item of `page` (spec 12 §1: `("nav", page)`).
pub fn nav_id(page: Page) -> ElementId {
    (ElementId::from(NAV_ID), page.key().to_owned()).into()
}

/// Element id of the count `page` carries in the sidebar, when it has one.
pub fn count_id(page: Page) -> ElementId {
    (ElementId::from("nav-count"), page.key().to_owned()).into()
}

/// The navigation block of the sidebar.
#[derive(Clone)]
pub struct NavMenu {
    items: Vec<NavItem>,
}

impl NavMenu {
    /// The block that shows `items`, in order.
    pub fn new(items: impl IntoIterator<Item = NavItem>) -> Self {
        Self {
            items: items.into_iter().collect(),
        }
    }
}

impl Collapsible for NavMenu {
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

impl SidebarItem for NavMenu {
    fn render(
        self,
        _id: impl Into<ElementId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        v_flex()
            .id(NAV_ID)
            .role(Role::List)
            .gap_1()
            .children(self.items.into_iter().map(|item| item.render(cx)))
    }
}

/// One destination in the navigation block.
#[derive(Clone)]
pub struct NavItem {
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
    /// The item of `page`, selected or not, with the count it carries.
    pub fn new(page: Page, active: bool, badge: Option<usize>) -> Self {
        Self {
            page,
            active,
            badge,
        }
    }

    /// The row a user clicks to show the page.
    fn render(self, cx: &mut App) -> AnyElement {
        let page = self.page;
        let active = self.active;

        h_flex()
            .id(nav_id(page))
            .role(Role::ListItem)
            .aria_label(SharedString::from(page.label()))
            .aria_selected(active)
            // The item is observed by the UI tests and the screenshot driver.
            .test_support()
            .h_7()
            .w_full()
            .items_center()
            .justify_between()
            .gap_x_2()
            .px_2()
            .rounded(cx.theme().radius)
            .text_sm()
            .when(active, |this| {
                this.font_medium()
                    .bg(cx.theme().tokens.sidebar_accent)
                    .text_color(cx.theme().sidebar_accent_foreground)
            })
            .when(!active, |this| {
                this.text_color(cx.theme().sidebar_foreground)
                    .hover(|this| {
                        this.bg(cx.theme().sidebar_accent.opacity(0.8))
                            .text_color(cx.theme().sidebar_accent_foreground)
                    })
            })
            // The click dispatches the same action the page's shortcut does, so
            // one handler in the shell answers both.
            .on_click(move |_, window, cx| window.dispatch_action(page.action(), cx))
            .child(div().min_w_0().truncate().child(page.label()))
            .when_some(self.badge, |this, count| {
                this.child(count_pill(page, count, active, cx))
            })
            .into_any_element()
    }
}

/// The count pill of a page's item.
///
/// The pill sits on the item's own surface, so it takes the sidebar's background
/// on the selected item and the sidebar's accent on a resting one: the two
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
