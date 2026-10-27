//! The main pages of spec 08, reached from the shell's sidebar (spec 12 §1;
//! "tab" in spec 08 means "page").
//!
//! Every page starts with its own [`PageHeader`](crate::shell::PageHeader): the
//! page title and the actions that act on the page as a whole. Each page is an
//! `Entity` the shell creates once and keeps alive, so its selection, scroll
//! position and component state survive navigating to another page and back.

pub mod buckets;
pub mod schedule;
pub mod triage;

pub use buckets::{BUCKETS_VIEW_ID, BucketsView};
pub use schedule::{SCHEDULE_VIEW_ID, ScheduleView};
pub use triage::{TRIAGE_VIEW_ID, TriageView};
