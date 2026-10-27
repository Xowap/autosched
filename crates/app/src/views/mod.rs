//! The three main tab views of spec 08.
//!
//! T12 built the Triage tab; Work buckets (T13) and Scheduling (T14) are still
//! empty panels, because nothing real can be drawn in them yet (AGENTS.md,
//! "No fake UI").

pub mod buckets;
pub mod schedule;
pub mod triage;

pub use buckets::{BUCKETS_VIEW_ID, BucketsView};
pub use schedule::{SCHEDULE_VIEW_ID, ScheduleView};
pub use triage::{TRIAGE_VIEW_ID, TriageView};
