//! The window chrome of `docs/spec/12-application.md` §1: the sidebar
//! destinations ([`Page`], [`NavItem`]), the title bar and the shell that hosts
//! the current page ([`crate::app_view::AppView`]).
//!
//! The shell is built so the pieces later tasks add are small additions:
//!
//! - a **destination** (T15's Activity, T21's Work log, T18's Export) is one
//!   more [`Page`] variant with its label, key, view id, shortcut and action,
//!   and its view in [`crate::views`];
//! - a **status row** (T15) goes into the `Sidebar::footer` of the shell;
//! - a **title-bar action** (T15's *Sync now*, T18's *Export…*) is one more
//!   child of the shell's title bar, which lays its children out with
//!   `justify_between`; T19's *Settings…* is there already and opens the
//!   Settings window (`crate::settings`);
//! - a **page-level action** is one more [`PageHeader::action`] in the page's
//!   own header.
//!
//! The pages also share three layout pieces: [`space`] is the one spacing
//! scale every page and the Settings window draw their padding, gaps and row
//! heights from (spec 08 §Layout & balance), [`panes`] is the resizable pane
//! helper every multi-pane page (and the Settings window) mounts its splits
//! with, and [`undo`] is the **Undo** offer the pages' ticket-taking commands
//! show.

mod nav;
mod page;
pub mod panes;
pub mod space;
mod status;
pub mod undo;

pub(crate) use nav::NavItem;
pub use nav::{count_id, nav_id};
pub use page::{
    KEY_CONTEXT, LAST_PAGE_KEY, OpenSettings, Page, PageHeader, ShowActivity, ShowBuckets,
    ShowSchedule, ShowTriage, ShowWorklog,
};
pub use status::{
    DotColor, STATUS_PANEL_ID, StatusAction, WORKING_ROW_ID, ago, dot, state_text, status_panel,
    status_row_id,
};
