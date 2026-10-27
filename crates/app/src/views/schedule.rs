//! The Scheduling tab: ordered work suggestions and their explanation.

use gpui_kit::component::{IconName, v_flex};
use gpui_kit::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Window, base::TestSupportExt as _,
};

use crate::services::Services;

use super::placeholder;

/// Element id of the view root.
pub const SCHEDULE_VIEW_ID: &str = "schedule-view";

/// The Scheduling tab.
pub struct ScheduleView {
    /// Injected by the shell (spec 00, "Runtime model"); the suggestion list
    /// reads the buckets, deadlines and work hours from here once they exist.
    _services: Services,
    focus_handle: FocusHandle,
}

impl ScheduleView {
    /// Build the view; suggestions arrive with the scheduler.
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
            .child(placeholder(
                IconName::Calendar,
                "Nothing to schedule yet",
                "Scheduling orders the work in your buckets. Place tickets into a bucket to see what comes next.",
            ))
    }
}
