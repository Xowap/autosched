//! The Triage tab: open tickets of mine that are not filed in a bucket yet.
//!
//! The list arrives in T12; until then the panel is empty, because nothing real
//! can be drawn in it yet.

use gpui_kit::component::v_flex;
use gpui_kit::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Window, base::TestSupportExt as _,
};

use crate::services::Services;

/// Element id of the view root.
pub const TRIAGE_VIEW_ID: &str = "triage-view";

/// The Triage tab.
pub struct TriageView {
    /// Injected by the shell (spec 00, "Runtime model"); the view reads its
    /// tickets from here once they exist.
    _services: Services,
    focus_handle: FocusHandle,
}

impl TriageView {
    /// Build the view.
    pub fn new(services: Services, cx: &mut Context<Self>) -> Self {
        Self {
            _services: services,
            focus_handle: cx.focus_handle(),
        }
    }
}

impl Render for TriageView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id(TRIAGE_VIEW_ID)
            .role(Role::TabPanel)
            .test_support()
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
    }
}
