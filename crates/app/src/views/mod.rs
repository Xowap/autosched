//! The main pages of spec 08, reached from the shell's sidebar (spec 12 §1;
//! "tab" in spec 08 means "page").
//!
//! Every page starts with its own [`PageHeader`](crate::shell::PageHeader): the
//! shell's own page, Activity (spec 12 §3), lives here too.
//! page title and the actions that act on the page as a whole. Each page is an
//! `Entity` the shell creates once and keeps alive, so its selection, scroll
//! position and component state survive navigating to another page and back.

pub mod activity;
pub mod buckets;
pub mod schedule;
pub mod triage;

pub use activity::{ACTIVITY_VIEW_ID, ActivityView};
pub use buckets::{BUCKETS_VIEW_ID, BucketsView};
pub use schedule::{SCHEDULE_VIEW_ID, ScheduleView};
pub use triage::{TRIAGE_VIEW_ID, TriageView};

use gpui_kit::component::{Sizable as _, tag::Tag};
use gpui_kit::{ParentElement as _, SharedString};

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
