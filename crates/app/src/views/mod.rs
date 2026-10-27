//! The three main tab views.
//!
//! Each view owns its element id and nothing else until its data layer exists:
//! an empty panel is honest, copy that claims something about tickets, buckets
//! or suggestions that cannot be loaded yet is not (AGENTS.md, "No fake UI").
//! T12–T14 fill them with the lists of spec 08.

pub mod buckets;
pub mod schedule;
pub mod triage;

pub use buckets::{BUCKETS_VIEW_ID, BucketsView};
pub use schedule::{SCHEDULE_VIEW_ID, ScheduleView};
pub use triage::{TRIAGE_VIEW_ID, TriageView};
