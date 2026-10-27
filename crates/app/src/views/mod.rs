//! The main pages of spec 08, reached from the shell's sidebar (spec 12 §1;
//! "tab" in spec 08 means "page").
//!
//! Every page starts with its own [`PageHeader`](crate::shell::PageHeader): the
//! page title and the actions that act on the page as a whole. Each page is an
//! `Entity` the shell creates once and keeps alive, so its selection, scroll
//! position and component state survive navigating to another page and back.
//!
//! The shell's own pages (Activity, spec 12 §3, and the Work log, spec 14)
//! live here too, and so does the day timeline the Work log and the Everhour
//! preview share (spec 11 §3b).

pub mod activity;
pub mod buckets;
pub mod schedule;
pub mod timeline;
pub mod triage;
pub mod worklog;

use autosched_db::settings::Settings;
use chrono_tz::Tz;

pub use activity::{ACTIVITY_VIEW_ID, ActivityView};
pub use buckets::{BUCKETS_VIEW_ID, BucketsView};
pub use schedule::{SCHEDULE_VIEW_ID, ScheduleView};
pub use triage::{TRIAGE_VIEW_ID, TriageView};
pub use worklog::{WORKLOG_VIEW_ID, WorklogView};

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
