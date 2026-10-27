//! The three main tab views.
//!
//! T01 ships them as honest empty shells: every view owns its element id and a
//! placeholder state that says what will appear there and what has to happen
//! first. The triage list, the bucket tree and the suggestion list fill these
//! in later.

pub mod buckets;
pub mod schedule;
pub mod triage;

pub use buckets::{BUCKETS_VIEW_ID, BucketsView};
pub use schedule::{SCHEDULE_VIEW_ID, ScheduleView};
pub use triage::{TRIAGE_VIEW_ID, TriageView};

use gpui_kit::ParentElement as _;
use gpui_kit::component::{
    Icon, IconName,
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
};

/// A centered empty state: an icon, a short title, and one line explaining
/// what appears here once it exists.
fn placeholder(icon: IconName, title: &'static str, description: &'static str) -> Empty {
    Empty::new().child(
        EmptyHeader::new()
            .media(
                EmptyMedia::new()
                    .with_variant(EmptyMediaVariant::Icon)
                    .child(Icon::new(icon)),
            )
            .title(EmptyTitle::new().child(title))
            .description(EmptyDescription::new().child(description)),
    )
}
