//! The Work buckets tab: the bucket tree and its inspector.
//!
//! The tree arrives in T13; until then the panel is empty, because nothing real
//! can be drawn in it yet.

use gpui_kit::component::v_flex;
use gpui_kit::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Window, base::TestSupportExt as _,
};

use crate::services::Services;

/// Element id of the view root.
pub const BUCKETS_VIEW_ID: &str = "buckets-view";

/// The Work buckets tab.
pub struct BucketsView {
    /// Injected by the shell (spec 00, "Runtime model"); the view reads its
    /// buckets and placements from here once they exist.
    _services: Services,
    focus_handle: FocusHandle,
}

impl BucketsView {
    /// Build the view.
    pub fn new(services: Services, cx: &mut Context<Self>) -> Self {
        Self {
            _services: services,
            focus_handle: cx.focus_handle(),
        }
    }
}

impl Render for BucketsView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id(BUCKETS_VIEW_ID)
            .role(Role::TabPanel)
            .test_support()
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
    }
}
