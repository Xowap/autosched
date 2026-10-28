//! The main pages of spec 08, reached from the shell's sidebar (spec 12 §1;
//! "tab" in spec 08 means "page").
//!
//! Every page starts with its own [`PageHeader`](crate::shell::PageHeader): the
//! page title and the actions that act on the page as a whole. Each page is an
//! `Entity` the shell creates once and keeps alive, so its selection, scroll
//! position and component state survive navigating to another page and back.
//!
//! The shell's own pages (Activity, spec 12 §3, and the Work log, spec 14)
//! live here too, and so do the two pieces the Work log and the Everhour
//! preview share (spec 11 §3b): the day [`timeline`] and the [`range`] control
//! that says which days both of them look at.

pub mod activity;
pub mod buckets;
pub mod range;
pub mod schedule;
pub mod timeline;
pub mod triage;
pub mod worklog;

use autosched_db::settings::Settings;
use chrono_tz::Tz;

pub use activity::{ACTIVITY_VIEW_ID, ActivityView};
pub use buckets::{BUCKETS_VIEW_ID, BucketsView};
pub use range::{DateRange, RangeControl, RangeEvent, RangePreset};
pub use schedule::{SCHEDULE_VIEW_ID, ScheduleView};
pub use triage::{TRIAGE_VIEW_ID, TriageView};
pub use worklog::{WORKLOG_VIEW_ID, WorklogView};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Sizable as _, tag::Tag, tooltip::Tooltip};
use gpui_kit::{
    AnyView, App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, rems,
};

/// The tooltip of a value the layout had to shorten: the whole text, wrapped.
///
/// The pages that list what the work-report pipeline detected (spec 14) show
/// one line per row — a session, a marker, an ignored signal — and the line is
/// as long as the report's own excerpt. Cutting it to the pane means the full
/// text is one hover away instead of lost (Design Guides §Feedback and
/// overlays: "a tooltip supplies missing meaning").
pub fn full_text_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    // A measure rather than the pane: a long path must wrap instead of making
    // one very wide popover.
    move |window, cx| {
        Tooltip::new(text.clone())
            .max_w(rems(44.))
            .build(window, cx)
    }
}

/// The tag that tells which Linear account an issue row's ticket comes from.
///
/// `docs/spec/13-multi-account.md`: the account name is a small tag on issue
/// rows while more than one account is configured; the model hands the name out
/// only then ([`crate::data::Accounts::tag`]), so a single-account install
/// renders nothing extra. Quiet and neutral: which workspace a ticket belongs to
/// is metadata, not a state.
pub fn account_tag(account: &str) -> Tag {
    Tag::new()
        .outline()
        .xsmall()
        .child(SharedString::from(account.to_owned()))
}

/// The tag that names the Linear project an issue belongs to (spec 08: a mute
/// tag next to the team key).
///
/// A project is a way of grouping work, not a state of the ticket, so it wears
/// the same quiet treatment as the account tag: it is read once and then
/// ignored while scanning a list.
///
/// `surface` and `row_id` identify the node: the same ticket is drawn on a
/// list, in a details pane and in an inspector, and two nodes of one window
/// never share an element id.
pub fn project_tag(surface: &'static str, row_id: &str, project: &str) -> Tag {
    Tag::new().outline().xsmall().child(tag_text(
        (ElementId::from(surface), row_id.to_owned()),
        project.to_owned(),
        format!("Project {project}"),
    ))
}

/// The text of a tag, as a node a screen reader — and the UI driver of
/// `docs/spec/10-e2e.md` — can reach.
///
/// `AccessKit` drops a role-less `div` (the E1 finding of spec 10 §Harness), so
/// a tag that carries information of its own says it in a node of its own:
/// `Role::Label` with what the tag *means*, which is not always what it shows
/// (`Kerfufoo` → "Project Kerfufoo", `×10` → "weight 10", `killed` → "killed").
/// The recorded value is what the UI tests read back, so the tag stays
/// assertable without reading pixels.
///
/// The text of a `Label` node is its **value**, not its label: that is how
/// AccessKit models a label, and what an AT-SPI client reads as its name.
pub fn tag_text(
    id: impl Into<ElementId>,
    visible: impl Into<SharedString>,
    announced: impl Into<SharedString>,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(announced.into())
        .test_support()
        .child(visible.into())
}

/// The accessible name of a row that shows a ticket: the identity its lines
/// show (spec 08 §Triage), plus the account it comes from while more than one
/// Linear account is configured (spec 13) — where the tag is the only thing
/// that carries it for a reader who is not looking at pixels.
pub fn ticket_label(identifier: &str, title: &str, account: Option<&str>) -> SharedString {
    match account {
        Some(account) => SharedString::from(format!("{identifier} {title} \u{b7} {account}")),
        None => SharedString::from(format!("{identifier} {title}")),
    }
}

/// The time zone the settings name, or UTC when the name is not one.
///
/// The pages that show a local time resolve it here, so two pages can never
/// disagree about what "10:00" means. A setting whose name is not a time zone
/// is rejected when it is saved (spec 12 §2); a value a hand-edited database
/// holds falls back to UTC — loudly, because such a page would otherwise show
/// times that are wrong by hours without saying so — rather than blanking a
/// page.
pub fn timezone(settings: &Settings) -> Tz {
    settings.timezone().unwrap_or_else(|error| {
        tracing::error!(%error, "the settings name no time zone; showing times in UTC");
        chrono_tz::UTC
    })
}
