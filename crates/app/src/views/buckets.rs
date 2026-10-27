//! The Work buckets tab: the bucket tree and its inspector.

use gpui_kit::component::{IconName, v_flex};
use gpui_kit::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Window, base::TestSupportExt as _,
};

use super::placeholder;

/// Element id of the view root.
pub const BUCKETS_VIEW_ID: &str = "buckets-view";

/// The Work buckets tab.
pub struct BucketsView {
    focus_handle: FocusHandle,
}

impl BucketsView {
    /// Build the view; the tree arrives with the bucket repository.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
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
            .child(placeholder(
                IconName::Folder,
                "No buckets yet",
                "Buckets group related tickets and carry a weight for scheduling.",
            ))
    }
}
