//! `FakeEverhour` — an in-process Everhour account, for the tests, the
//! screenshot runs and the local e2e harness
//! (`docs/spec/11-everhour-export.md` §4, `docs/spec/10-e2e.md` §E2E-1:
//! "a local `FakeEverhour` (allowed fake, like Linear)").
//!
//! It implements [`ExportApi`] the way the spec describes the real service: a
//! task per Linear issue named `li:<issue id>`, time records per date (so a
//! date with a record is not empty), and `POST /time` upserting the record of
//! one `(user, date, task)`.
//!
//! It is stateful on purpose: a test asserts on what was posted, and a second
//! apply must see the dates the first one filled. Nothing here reaches a
//! network, and nothing is configured from the environment.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::NaiveDate;

use crate::api::ExportApi;
use crate::client::{Task, TimeRecord, User};
use crate::error::Result;
use crate::task_map::task_id_of;

/// One time record the fake holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    /// Everhour user id the time belongs to.
    pub user_id: String,
    /// The task the time was posted on.
    pub task_id: String,
    /// The date the time sits on.
    pub date: NaiveDate,
    /// Seconds recorded.
    pub seconds: u32,
    /// The comment the export wrote.
    pub comment: String,
}

/// What the fake account holds.
#[derive(Debug, Default)]
struct State {
    /// Task id → task.
    tasks: BTreeMap<String, Task>,
    /// The records of the account, per `(user, date, task)`: Everhour keeps one
    /// record for that triple and posting again updates it.
    records: BTreeMap<(String, NaiveDate, String), Posted>,
}

/// An Everhour account that answers without a network.
#[derive(Debug)]
pub struct FakeEverhour {
    /// The user the fake reports from `users/me`.
    user: User,
    state: Mutex<State>,
}

impl FakeEverhour {
    /// An account with no task and no record — the state of a real account
    /// before anything is connected.
    pub fn new() -> Self {
        Self {
            user: User {
                id: "9001".to_owned(),
                name: "Fake Everhour user".to_owned(),
            },
            state: Mutex::new(State::default()),
        }
    }

    /// An account that knows every `(identifier, issue id)` of `tickets` as a
    /// Linear-imported task (`li:<issue id>`, spec 11 §2), like a connected
    /// Linear integration.
    pub fn with_linear_tasks(tickets: impl IntoIterator<Item = (String, String)>) -> Self {
        let fake = Self::new();
        for (identifier, issue_id) in tickets {
            fake.add_task(&task_id_of(&issue_id), Some(identifier.as_str()));
        }
        fake
    }

    /// Add a task to the account: `task_id` exists from now on, with the issue
    /// key `number` when the account has one.
    ///
    /// The issue key is what the search fallback matches a ticket identifier
    /// against (spec 11 §2), so a task added without one is only found by its
    /// id. Everhour's Linear import always carries one; a task with none is
    /// what another integration leaves behind.
    pub fn add_task(&self, task_id: &str, number: Option<&str>) -> &Self {
        self.state
            .lock()
            .expect("the fake account is not poisoned")
            .tasks
            .insert(
                task_id.to_owned(),
                Task {
                    id: task_id.to_owned(),
                    name: match number {
                        Some(number) => format!("Task {number}"),
                        None => format!("Task {task_id}"),
                    },
                    number: number.map(str::to_owned),
                },
            );
        self
    }

    /// Record that `date` already carries time in this account, so the export
    /// leaves it alone (spec 11 §3: a day that is not empty is never posted to).
    pub fn add_time_already_there(
        &self,
        user_id: &str,
        task_id: &str,
        date: NaiveDate,
        seconds: u32,
    ) {
        self.post(user_id, task_id, date, seconds, "recorded by hand");
    }

    /// Everything the account holds, oldest date first.
    pub fn records(&self) -> Vec<Posted> {
        let state = self.state.lock().expect("the fake account is not poisoned");
        let mut records: Vec<Posted> = state.records.values().cloned().collect();
        records.sort_by(|left, right| {
            left.date
                .cmp(&right.date)
                .then_with(|| left.task_id.cmp(&right.task_id))
        });
        records
    }

    /// The dates the account has time on.
    pub fn filled_dates(&self) -> Vec<NaiveDate> {
        let mut dates: Vec<NaiveDate> = self
            .records()
            .into_iter()
            .filter(|record| record.seconds > 0)
            .map(|record| record.date)
            .collect();
        dates.dedup();
        dates
    }

    /// The records of one `(user, date, task)`, as `POST /time` upserts them.
    fn post(&self, user_id: &str, task_id: &str, date: NaiveDate, seconds: u32, comment: &str) {
        self.state
            .lock()
            .expect("the fake account is not poisoned")
            .records
            .insert(
                (user_id.to_owned(), date, task_id.to_owned()),
                Posted {
                    user_id: user_id.to_owned(),
                    task_id: task_id.to_owned(),
                    date,
                    seconds,
                    comment: comment.to_owned(),
                },
            );
    }
}

impl Default for FakeEverhour {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ExportApi for FakeEverhour {
    async fn user(&self) -> Result<User> {
        Ok(self.user.clone())
    }

    async fn time_records(
        &self,
        user_id: &str,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Vec<TimeRecord>> {
        let mut records: Vec<TimeRecord> = self
            .records()
            .into_iter()
            .filter(|record| record.user_id == user_id)
            .filter(|record| from <= record.date && record.date <= to)
            .enumerate()
            .map(|(index, record)| TimeRecord {
                id: (index + 1).to_string(),
                time: record.seconds,
                date: record.date,
                task: Some(record.task_id),
            })
            .collect();
        records.sort_by_key(|record| record.date);
        Ok(records)
    }

    async fn task(&self, task_id: &str) -> Result<Option<Task>> {
        Ok(self
            .state
            .lock()
            .expect("the fake account is not poisoned")
            .tasks
            .get(task_id)
            .cloned())
    }

    async fn search_tasks(&self, query: &str) -> Result<Vec<Task>> {
        let state = self.state.lock().expect("the fake account is not poisoned");
        Ok(state
            .tasks
            .values()
            .filter(|task| {
                task.number
                    .as_deref()
                    .is_some_and(|number| number.eq_ignore_ascii_case(query))
                    || task.name.to_lowercase().contains(&query.to_lowercase())
            })
            .cloned()
            .collect())
    }

    async fn add_time(
        &self,
        user_id: &str,
        task_id: &str,
        date: NaiveDate,
        seconds: u32,
        comment: &str,
    ) -> Result<TimeRecord> {
        self.post(user_id, task_id, date, seconds, comment);
        Ok(TimeRecord {
            id: "0".to_owned(),
            time: seconds,
            date,
            task: Some(task_id.to_owned()),
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, day).expect("a valid date")
    }

    #[tokio::test]
    async fn the_fake_resolves_a_linear_task_by_its_issue_id_and_by_its_identifier() {
        let fake = FakeEverhour::with_linear_tasks([(
            "KFF-129".to_owned(),
            "6f1c0f2e-0000-4000-8000-000000000001".to_owned(),
        )]);

        let id = task_id_of("6f1c0f2e-0000-4000-8000-000000000001");
        assert!(fake.task("li:nope").await.unwrap().is_none());
        assert_eq!(fake.task(&id).await.unwrap().unwrap().name, "Task KFF-129");
        let found = fake.search_tasks("KFF-129").await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, id);
    }

    #[tokio::test]
    async fn posting_upserts_and_fills_the_date() {
        let fake = FakeEverhour::new();
        fake.add_time("9001", "li:1", date(19), 1800, "autosched: KFF-129")
            .await
            .unwrap();
        fake.add_time("9001", "li:1", date(19), 3600, "autosched: KFF-129")
            .await
            .unwrap();

        let records = fake.time_records("9001", date(18), date(20)).await.unwrap();
        assert_eq!(records.len(), 1, "one record per (user, date, task)");
        assert_eq!(records[0].time, 3600, "posting again replaces the time");
        assert_eq!(fake.filled_dates(), vec![date(19)]);
        assert!(
            fake.time_records("other", date(18), date(20))
                .await
                .unwrap()
                .is_empty(),
            "another user's records are not this user's"
        );
        assert!(
            fake.time_records("9001", date(20), date(21))
                .await
                .unwrap()
                .is_empty(),
            "the range is what is asked for"
        );
    }
}
