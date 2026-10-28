//! The per-account Everhour task map and the attribution of spec 13: a ticket
//! is exportable only to the accounts whose cache holds a task for it.

use autosched_db::repo::{accounts, issues};
use autosched_db::row::IssueRow;
use autosched_db::testing::memory_db;
use autosched_everhour::{TicketTarget, attribution, remember, task_map, task_map_key};
use chrono::{DateTime, Utc};

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-27T09:00:00Z")
        .expect("a timestamp")
        .with_timezone(&Utc)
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

#[tokio::test]
async fn the_task_map_is_cached_and_named_per_account() {
    let db = memory_db().await;
    let first = accounts::create_everhour(&db, "Offworld", "https://api.everhour.com", now())
        .await
        .expect("an account")
        .id;
    let second = accounts::create_everhour(&db, "Freelance", "https://api.everhour.com", now())
        .await
        .expect("another account")
        .id;

    assert_eq!(task_map_key(7), "everhour.7.task_map");
    assert!(task_map(&db, first).await.expect("map").is_empty());

    remember(&db, first, "issue-1", "li:issue-1")
        .await
        .expect("cache");
    remember(&db, second, "issue-1", "li:issue-1-other")
        .await
        .expect("cache");

    let first_map = task_map(&db, first).await.expect("map");
    assert_eq!(
        first_map.get("issue-1").map(String::as_str),
        Some("li:issue-1")
    );
    let second_map = task_map(&db, second).await.expect("map");
    assert_eq!(
        second_map.get("issue-1").map(String::as_str),
        Some("li:issue-1-other"),
        "each account caches its own task ids"
    );
}

#[tokio::test]
async fn a_ticket_is_attributed_to_the_accounts_that_hold_a_task_for_it() {
    let db = memory_db().await;
    let work = accounts::create_linear(&db, "Work", "https://a", now())
        .await
        .expect("a workspace")
        .id;
    let personal = accounts::create_linear(&db, "Personal", "https://b", now())
        .await
        .expect("another workspace")
        .id;
    let offworld = accounts::create_everhour(&db, "Offworld", "https://api.everhour.com", now())
        .await
        .expect("an Everhour account")
        .id;
    let freelance = accounts::create_everhour(&db, "Freelance", "https://api.everhour.com", now())
        .await
        .expect("another Everhour account")
        .id;

    issues::upsert_many(
        &db,
        &[
            issue("issue-1", "KFF-1", work),
            issue("issue-2", "KFF-2", work),
            issue("issue-3", "KFF-3", personal),
        ],
    )
    .await
    .expect("the cached tickets");

    // KFF-1 exists in both Everhour accounts, KFF-2 in one, KFF-3 in none.
    remember(&db, offworld, "issue-1", "li:issue-1")
        .await
        .expect("cache");
    remember(&db, freelance, "issue-1", "li:issue-1")
        .await
        .expect("cache");
    remember(&db, offworld, "issue-2", "li:issue-2")
        .await
        .expect("cache");

    let targets = attribution(&db).await.expect("attribution");
    assert_eq!(
        targets.get("KFF-1"),
        Some(&vec![
            TicketTarget {
                account_id: offworld,
                account: "Offworld".to_owned(),
                task_id: "li:issue-1".to_owned(),
            },
            TicketTarget {
                account_id: freelance,
                account: "Freelance".to_owned(),
                task_id: "li:issue-1".to_owned(),
            },
        ]),
        "a ticket in several accounts lists them all: the export flags it instead of picking"
    );
    assert_eq!(
        targets
            .get("KFF-2")
            .and_then(|targets| targets.first())
            .map(|target| target.account.as_str()),
        Some("Offworld")
    );
    assert_eq!(
        targets.get("KFF-3"),
        None,
        "a ticket no account knows is not exportable anywhere"
    );
}

/// A ticket two workspaces name the same way is resolved to neither: spec 13
/// says an identifier names one issue or nothing, and everything downstream —
/// the intervals, and the export that reads them — follows that.
#[tokio::test]
async fn a_ticket_two_workspaces_share_is_attributed_nowhere() {
    let db = memory_db().await;
    let work = accounts::create_linear(&db, "Work", "https://a", now())
        .await
        .expect("a workspace")
        .id;
    let personal = accounts::create_linear(&db, "Personal", "https://b", now())
        .await
        .expect("another workspace")
        .id;
    let offworld = accounts::create_everhour(&db, "Offworld", "https://api.everhour.com", now())
        .await
        .expect("an Everhour account")
        .id;

    // Two workspaces both call a ticket KFF-1, and the Everhour account has a
    // task for each of them: nothing can say which one the time belongs to.
    issues::upsert_many(
        &db,
        &[
            issue("issue-1", "KFF-1", work),
            issue("issue-2", "KFF-1", personal),
        ],
    )
    .await
    .expect("the cached tickets");
    remember(&db, offworld, "issue-1", "li:issue-1")
        .await
        .expect("cache");
    remember(&db, offworld, "issue-2", "li:issue-2")
        .await
        .expect("cache");

    let targets = attribution(&db).await.expect("attribution");
    assert_eq!(
        targets.get("KFF-1"),
        None,
        "picking a task would post one workspace's time to the other's ticket"
    );
}
