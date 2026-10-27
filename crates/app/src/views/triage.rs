//! The Triage tab: open tickets of mine that are not filed in a bucket yet.

use gpui_kit::component::{IconName, v_flex};
use gpui_kit::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Window, base::TestSupportExt as _,
};

use crate::services::Services;

use super::placeholder;

/// Element id of the view root.
pub const TRIAGE_VIEW_ID: &str = "triage-view";

/// The Triage tab.
pub struct TriageView {
    /// Injected by the shell (spec 00, "Runtime model"); the triage list reads
    /// the database and the work intervals from here once they exist.
    _services: Services,
    focus_handle: FocusHandle,
}

impl TriageView {
    /// Build the view; data loading arrives with the triage list.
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
            .child(placeholder(
                IconName::Inbox,
                "Nothing to triage yet",
                "Tickets you own that are not filed in a bucket land here after a Linear sync.",
            ))
    }
}
