//! The export against a database and a fake Everhour account
//! (`docs/spec/11-everhour-export.md` §2, §3): resolving a ticket to a task,
//! reading what a date already holds, and posting a plan.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use autosched_db::repo::{accounts, issues};
use autosched_db::row::{EverhourAccountRow, IssueRow};
use autosched_db::testing::memory_db;
use autosched_everhour::{
    Choices, DayStatus, ExportApi as _, FakeEverhour, Poster, account_data, apply, plan, task_map,
    tickets_of,
};
use chrono::{DateTime, NaiveDate, Utc};
use sea_orm::DatabaseConnection;

const ISSUE_ID: &str = "6f1c0f2e-0000-4000-8000-000000000001";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-27T09:00:00Z")
        .expect("a timestamp")
        .with_timezone(&Utc)
}

fn date(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 10, day).expect("a valid date")
}

fn issue(id: &str, identifier: &str, account_id: i32) -> IssueRow {
    IssueRow {
        id: id.to_owned(),
        identifier: identifier.to_owned(),
        title: format!("Issue {identifier}"),
        description: None,
        url: format!("https://linear.app/acme/issue/{identifier}"),
        team_key: "KFF".to_owned(),
        project_name: None,
        state_id: None,
        state_name: "Todo".to_owned(),
        state_type: "unstarted".to_owned(),
        priority: 3,
        linear_estimate: None,
        due_date: None,
        labels_json: "[]".to_owned(),
        parent_id: None,
        sort_order: 1.0,
        sub_issue_sort_order: None,
        creator_id: Some("user-me".to_owned()),
        assignee_id: Some("user-me".to_owned()),
        created_at: now(),
        updated_at: now(),
        started_at: None,
        completed_at: None,
        canceled_at: None,
        archived_at: None,
        is_mine: true,
        account_id: Some(account_id),
        raw_json: "{}".to_owned(),
        synced_at: now(),
    }
}

/// A database holding two tickets of one Linear workspace, and the Everhour
/// account the export posts to.
async fn fixture() -> (DatabaseConnection, EverhourAccountRow, FakeEverhour) {
    let db = memory_db().await;
    let workspace = accounts::create_linear(&db, "Work", "https://a", now())
        .await
        .expect("a workspace")
        .id;
    issues::upsert_many(
        &db,
        &[
            issue(ISSUE_ID, "KFF-129", workspace),
            issue("6f1c0f2e-0000-4000-8000-000000000002", "GAZ-207", workspace),
        ],
    )
    .await
    .expect("the cached tickets");
    let account = accounts::create_everhour(&db, "Offworld", "https://api.everhour.com", now())
        .await
        .expect("an Everhour account");
    let fake = FakeEverhour::with_linear_tasks([("KFF-129".to_owned(), ISSUE_ID.to_owned())]);
    (db, account, fake)
}

/// The tickets of the range, as `tickets_of` reads them from the cache.
fn tickets() -> BTreeMap<String, String> {
    BTreeMap::from([("KFF-129".to_owned(), ISSUE_ID.to_owned())])
}

#[tokio::test]
async fn a_ticket_is_resolved_by_the_li_scheme_and_the_answer_is_cached() {
    let (db, account, fake) = fixture().await;
    let tickets = tickets();

    let data = account_data(&db, &fake, &account, &tickets, date(19), date(25))
        .await
        .expect("the account data");

    let task_id = autosched_everhour::task_id_of(ISSUE_ID);
    assert_eq!(data.tasks.get("KFF-129"), Some(&task_id));
    assert!(data.filled.is_empty());
    assert_eq!(data.user_id, "9001");
    assert_eq!(
        task_map(&db, account.id)
            .await
            .expect("the cache")
            .get(ISSUE_ID)
            .map(String::as_str),
        Some(task_id.as_str()),
        "the resolution is remembered per account (spec 11 §2)"
    );

    // The cache answers the next plan even without the task in the account.
    let gone = FakeEverhour::new();
    let data = account_data(&db, &gone, &account, &tickets, date(19), date(25))
        .await
        .expect("the account data");
    assert_eq!(data.tasks.get("KFF-129"), Some(&task_id));
}

#[tokio::test]
async fn a_ticket_is_resolved_by_its_identifier_when_the_task_id_does_not_exist() {
    let (db, account, _) = fixture().await;
    // An account whose Linear import named the task something else, with the
    // ticket's identifier on it: the search fallback finds it (spec 11 §2).
    let fake = FakeEverhour::new();
    fake.add_task("li:whatever", Some("KFF-129"));

    let data = account_data(&db, &fake, &account, &tickets(), date(19), date(25))
        .await
        .expect("the account data");

    assert_eq!(
        data.tasks.get("KFF-129").map(String::as_str),
        Some("li:whatever")
    );
}

#[tokio::test]
async fn a_task_under_the_id_scheme_that_names_another_ticket_is_not_this_ticket() {
    let (db, account, _) = fixture().await;
    // The id `li:<issue id>` exists, but its issue key is another ticket's: the
    // scheme would then post this ticket's time on someone else's task, so the
    // answer is not taken and the identifier search decides instead (spec 11
    // §2 — the account really names a Linear task `li:<issue id>` *with* the
    // ticket's own identifier).
    let fake = FakeEverhour::new();
    fake.add_task(&autosched_everhour::task_id_of(ISSUE_ID), Some("GAZ-207"));

    let data = account_data(&db, &fake, &account, &tickets(), date(19), date(25))
        .await
        .expect("the account data");

    assert!(
        data.tasks.is_empty(),
        "a task that is not this ticket is not posted to: {:?}",
        data.tasks
    );
}

#[tokio::test]
async fn a_task_that_carries_no_issue_key_is_taken_on_its_id() {
    let (db, account, _) = fixture().await;
    // An account whose tasks carry no issue key at all: the id derived from the
    // Linear issue uuid is the only fact there is, and it is the fact the
    // scheme is built on (spec 11 §2).
    let fake = FakeEverhour::new();
    fake.add_task(&autosched_everhour::task_id_of(ISSUE_ID), None);

    let data = account_data(&db, &fake, &account, &tickets(), date(19), date(25))
        .await
        .expect("the account data");

    assert_eq!(
        data.tasks.get("KFF-129"),
        Some(&autosched_everhour::task_id_of(ISSUE_ID))
    );
}

#[tokio::test]
async fn a_ticket_the_account_does_not_have_is_left_out() {
    let (db, account, _) = fixture().await;
    // The account only has the other ticket.
    let fake = FakeEverhour::with_linear_tasks([(
        "GAZ-207".to_owned(),
        "6f1c0f2e-0000-4000-8000-000000000002".to_owned(),
    )]);
    assert!(fake.task("li:missing").await.expect("no task").is_none());

    let data = account_data(&db, &fake, &account, &tickets(), date(19), date(25))
        .await
        .expect("the account data");

    assert!(
        data.tasks.is_empty(),
        "a ticket the account does not hold is not an Everhour task"
    );
}

#[tokio::test]
async fn a_date_that_already_carries_time_is_not_empty() {
    let (db, account, fake) = fixture().await;
    fake.add_time_already_there("9001", "li:cleared", date(20), 0);
    fake.add_time_already_there("9001", "li:abc", date(21), 3600);

    let data = account_data(&db, &fake, &account, &tickets(), date(19), date(25))
        .await
        .expect("the account data");

    assert_eq!(
        data.filled,
        BTreeSet::from([date(21)]),
        "a record cleared to zero seconds leaves its date empty"
    );
}

#[tokio::test]
async fn applying_a_plan_posts_it_and_the_next_plan_skips_those_dates() {
    let (db, account, fake) = fixture().await;
    let fake = Arc::new(fake);
    let from = date(19);
    let to = date(25);
    let allocations = vec![
        autosched_core::export::DayAllocation {
            date: date(20),
            entries: vec![("KFF-129".to_owned(), 105), ("GAZ-207".to_owned(), 45)],
            wall_minutes: 150,
            segments: Vec::new(),
        },
        autosched_core::export::DayAllocation {
            date: date(21),
            entries: vec![("KFF-129".to_owned(), 60)],
            wall_minutes: 60,
            segments: Vec::new(),
        },
    ];
    let titles = BTreeMap::from([
        ("KFF-129".to_owned(), "Seminal".to_owned()),
        ("GAZ-207".to_owned(), "Gaz".to_owned()),
    ]);

    // The 21st already has time in the account: it must stay untouched.
    fake.add_time_already_there("9001", "li:kff", date(21), 3600);

    let data = account_data(
        &db,
        fake.as_ref(),
        &account,
        &tickets_of(&db, &allocations).await.expect("the tickets"),
        from,
        to,
    )
    .await
    .expect("the account data");

    let first = plan(
        from,
        to,
        &allocations,
        std::slice::from_ref(&data),
        &Choices::new(),
        &titles,
        date(27),
    );

    let first_day = &first.days[1];
    assert_eq!(first_day.date, date(20));
    assert_eq!(first_day.accounts[0].status, DayStatus::WillExport);
    assert_eq!(first_day.dropped.len(), 1, "GAZ-207 is not in Everhour");
    assert_eq!(first.days[2].accounts[0].status, DayStatus::AlreadyFilled);
    assert_eq!(first.to_export(), 1);

    let posters = vec![Poster {
        account_id: account.id,
        api: fake.clone(),
    }];
    let applied = apply(&first, &posters).await.expect("the posts");
    assert_eq!(applied.days, 1);
    assert_eq!(applied.entries, 1);
    assert_eq!(applied.seconds, 105 * 60);
    assert_eq!(applied.accounts, 1);
    assert_eq!(
        fake.records()
            .iter()
            .map(|record| (record.date, record.seconds, record.comment.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (date(20), 105 * 60, "autosched: KFF-129"),
            (date(21), 3600, "recorded by hand"),
        ]
    );

    // Re-running is safe: the posted date is no longer empty (spec 11 §3).
    let data = account_data(
        &db,
        fake.as_ref(),
        &account,
        &tickets_of(&db, &allocations).await.expect("the tickets"),
        from,
        to,
    )
    .await
    .expect("the account data");
    let second = plan(
        from,
        to,
        &allocations,
        std::slice::from_ref(&data),
        &Choices::new(),
        &titles,
        date(27),
    );
    assert_eq!(second.to_export(), 0);
    assert!(second.entries().is_empty());
    assert_eq!(second.days[1].accounts[0].status, DayStatus::AlreadyFilled);
}

#[tokio::test]
async fn the_user_of_an_account_that_never_ran_a_test_is_asked_for() {
    let (db, account, fake) = fixture().await;
    // The settings window writes the detected user when a Test connection
    // succeeds; an account that never ran one has none stored.
    let mut account = account;
    account.user_id = None;
    let data = account_data(&db, &fake, &account, &tickets(), date(19), date(25))
        .await
        .expect("the account data");
    assert_eq!(data.user_id, "9001", "users/me answers who the key is");
}
