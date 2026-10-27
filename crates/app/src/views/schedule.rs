//! The Scheduling tab: ordered work suggestions and their explanation.
//!
//! The suggestion list arrives in T14; until then the panel is empty, because
//! nothing real can be drawn in it yet.

use gpui_kit::component::v_flex;
use gpui_kit::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Window, base::TestSupportExt as _,
};

use crate::services::Services;

/// Element id of the view root.
pub const SCHEDULE_VIEW_ID: &str = "schedule-view";

/// The Scheduling tab.
pub struct ScheduleView {
    /// Injected by the shell (spec 00, "Runtime model"); the view reads its
    /// buckets, deadlines and work hours from here once they exist.
    _services: Services,
    focus_handle: FocusHandle,
}

impl ScheduleView {
    /// Build the view.
    pub fn new(services: Services, cx: &mut Context<Self>) -> Self {
        Self {
            _services: services,
            focus_handle: cx.focus_handle(),
        }
    }
}

impl Render for ScheduleView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id(SCHEDULE_VIEW_ID)
            .role(Role::TabPanel)
            .test_support()
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
    }
}
