//! The operations of `docs/spec/11-everhour-export.md` §2 the export needs, as
//! a trait so the export can run against a local fake instead of the network.
//!
//! [`crate::EverhourClient`] is the real implementation and
//! [`crate::FakeEverhour`] the double the tests, the screenshot runs and the
//! e2e harness use (spec 11 §4, spec 10 §E2E-1). Nothing in the export builds a
//! client itself: the composition root hands one in
//! (`docs/spec/12-application.md` §2, "no global state").

use async_trait::async_trait;
use chrono::NaiveDate;

use crate::client::{Task, TimeRecord, User};
use crate::error::Result;

/// One Everhour account, as the export uses it.
#[async_trait]
pub trait ExportApi: Send + Sync + 'static {
    /// The authenticated user (`GET /users/me`): whose time records the export
    /// reads and whose time it posts.
    async fn user(&self) -> Result<User>;

    /// The time records of `user_id` between `from` and `to`, both included
    /// (spec 11 §2: a date is empty iff it has no record).
    async fn time_records(
        &self,
        user_id: &str,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Vec<TimeRecord>>;

    /// One task by id, or `None` when this account does not have it — the 404
    /// of spec 11 §2, which sends the export to the search fallback.
    async fn task(&self, task_id: &str) -> Result<Option<Task>>;

    /// The tasks matching `query` (spec 11 §2): the fallback that resolves a
    /// ticket by its identifier when the task id does not exist.
    async fn search_tasks(&self, query: &str) -> Result<Vec<Task>>;

    /// Post `seconds` on `task_id` for `user_id` on `date`, with `comment`
    /// (spec 11 §2: `POST /time`).
    async fn add_time(
        &self,
        user_id: &str,
        task_id: &str,
        date: NaiveDate,
        seconds: u32,
        comment: &str,
    ) -> Result<TimeRecord>;
}
