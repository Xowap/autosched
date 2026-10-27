//! The Linear and Everhour account repositories
//! (`docs/spec/13-multi-account.md`), and what `m20261027_000004` does to a
//! database that already holds tickets.

mod common;

use autosched_db::migration::{Migrator, MigratorTrait};
use autosched_db::repo::{accounts, issues};
use autosched_db::testing::memory_db;
use autosched_db::{entity, repo};
use common::{at, issue, now};
use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, Database, QueryOrder};

#[tokio::test]
async fn an_empty_database_holds_no_account_and_no_viewer() {
    let db = memory_db().await;
    assert_eq!(accounts::linear(&db).await.expect("accounts"), Vec::new());
    assert_eq!(accounts::everhour(&db).await.expect("accounts"), Vec::new());
    assert_eq!(
        accounts::viewers(&db).await.expect("viewers"),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn a_linear_account_round_trips_through_its_repository() {
    let db = memory_db().await;
    let account = accounts::create_linear(&db, "Work", "https://api.linear.app/graphql", now())
        .await
        .expect("create");
    assert_eq!(account.name, "Work");
    assert!(account.enabled);
    assert_eq!(account.viewer_id, None);

    accounts::update_linear(
        &db,
        account.id,
        "Offworld",
        "http://localhost:9/graphql",
        false,
    )
    .await
    .expect("update");
    let reloaded = accounts::linear_by_id(&db, account.id).await.expect("read");
    assert_eq!(reloaded.name, "Offworld");
    assert_eq!(reloaded.base_url, "http://localhost:9/graphql");
    assert!(!reloaded.enabled);

    accounts::set_linear_viewer(&db, account.id, "user-me", "Rémy")
        .await
        .expect("viewer");
    accounts::set_linear_workspace(&db, account.id, "ws-1", "offworld")
        .await
        .expect("workspace");
    let reloaded = accounts::linear_by_id(&db, account.id).await.expect("read");
    assert_eq!(reloaded.viewer_id.as_deref(), Some("user-me"));
    assert_eq!(reloaded.viewer_name.as_deref(), Some("Rémy"));
    assert_eq!(reloaded.workspace_url_key.as_deref(), Some("offworld"));

    accounts::delete_linear(&db, account.id)
        .await
        .expect("delete");
    assert!(accounts::linear(&db).await.expect("accounts").is_empty());
}

#[tokio::test]
async fn the_viewers_are_the_detected_ones_in_account_order() {
    let db = memory_db().await;
    let first = accounts::create_linear(&db, "A", "https://a", now())
        .await
        .expect("create");
    accounts::create_linear(&db, "B", "https://b", now())
        .await
        .expect("create");

    assert_eq!(
        accounts::viewers(&db).await.expect("viewers"),
        Vec::<String>::new(),
        "an account whose viewer is not detected yet has no viewer"
    );

    accounts::set_linear_viewer(&db, first.id, "user-a", "A")
        .await
        .expect("viewer");
    assert_eq!(
        accounts::viewers(&db).await.expect("viewers"),
        vec!["user-a".to_owned()]
    );
}

#[tokio::test]
async fn updating_an_account_that_is_gone_is_an_error() {
    let db = memory_db().await;
    let error = accounts::update_linear(&db, 7, "Nope", "https://nope", true)
        .await
        .expect_err("the account does not exist");
    assert!(matches!(
        error,
        autosched_db::Error::AccountNotFound {
            kind: "linear",
            id: 7
        }
    ));

    let error = accounts::linear_by_id(&db, 7).await.expect_err("gone");
    assert!(error.to_string().contains("linear account 7"), "{error}");
}

#[tokio::test]
async fn deleting_an_account_removes_its_tickets_and_their_triage_state() {
    let db = memory_db().await;
    let account = accounts::create_linear(&db, "Work", "https://linear", now())
        .await
        .expect("create");
    let other = accounts::create_linear(&db, "Personal", "https://linear", now())
        .await
        .expect("create");

    let mut mine = issue("issue-1", "KFF-1");
    mine.account_id = Some(account.id);
    let mut theirs = issue("issue-2", "KFF-2");
    theirs.account_id = Some(other.id);
    issues::upsert_many(&db, &[mine, theirs])
        .await
        .expect("issues");

    let root_id = "issue-1".to_owned();
    autosched_db::repo::placements::append(&db, &root_id, None, now())
        .await
        .expect("place");
    autosched_db::repo::discards::discard(&db, "issue-2", None, now())
        .await
        .expect("discard");

    accounts::delete_linear(&db, account.id)
        .await
        .expect("delete");

    assert_eq!(
        issues::get(&db, "issue-1").await.expect("read"),
        None,
        "the account's ticket is gone"
    );
    assert!(
        issues::get(&db, "issue-2").await.expect("read").is_some(),
        "the other account's ticket stays"
    );
    assert!(
        repo::placements::list(&db)
            .await
            .expect("placements")
            .is_empty(),
        "its placement went with it"
    );
    assert_eq!(
        repo::discards::discarded_issue_ids(&db)
            .await
            .expect("discards"),
        vec!["issue-2".to_owned()],
        "the other account's discard stays"
    );
}

#[tokio::test]
async fn an_identifier_is_unique_per_account_not_globally() {
    let db = memory_db().await;
    let first = accounts::create_linear(&db, "Work", "https://a", now())
        .await
        .expect("create");
    let second = accounts::create_linear(&db, "Personal", "https://b", now())
        .await
        .expect("create");

    let mut one = issue("issue-1", "KFF-1");
    one.account_id = Some(first.id);
    let mut two = issue("issue-2", "KFF-1");
    two.account_id = Some(second.id);
    issues::upsert_many(&db, &[one, two])
        .await
        .expect("two workspaces may both use KFF-1");

    // The same identifier twice in one account is still impossible.
    let mut clash = issue("issue-3", "KFF-1");
    clash.account_id = Some(first.id);
    let error = issues::upsert(&db, &clash)
        .await
        .expect_err("the identifier is taken in this account");
    assert!(
        matches!(error, autosched_db::Error::Db(_)),
        "error was {error:?}"
    );

    // A lookup by identifier cannot pick one of the two: it says so instead
    // (spec 13: an identifier names one issue per account, never globally).
    let error = issues::get_by_identifier(&db, "KFF-1")
        .await
        .expect_err("two accounts claim KFF-1");
    assert!(
        matches!(
            error,
            autosched_db::Error::AmbiguousIdentifier { ref identifier, accounts: 2 }
                if identifier == "KFF-1"
        ),
        "error was {error:?}"
    );
    assert_eq!(
        issues::get_by_identifier(&db, "LOG-7")
            .await
            .expect("no account has LOG-7"),
        None
    );
}

#[tokio::test]
async fn an_identifier_two_accounts_claim_is_ambiguous_never_guessed() {
    let db = memory_db().await;
    let work = accounts::create_linear(&db, "Work", "https://a", now())
        .await
        .expect("create");
    let personal = accounts::create_linear(&db, "Personal", "https://b", now())
        .await
        .expect("create");

    let mut shared_work = issue("issue-1", "KFF-1");
    shared_work.account_id = Some(work.id);
    let mut shared_personal = issue("issue-2", "KFF-1");
    shared_personal.account_id = Some(personal.id);
    let mut alone = issue("issue-3", "LOG-7");
    alone.account_id = Some(work.id);
    issues::upsert_many(&db, &[shared_work, shared_personal, alone])
        .await
        .expect("issues");

    let index = issues::IdentifierIndex::load(&db).await.expect("index");

    // Exactly one account has LOG-7: it is what the marker names.
    assert_eq!(
        index.unique("LOG-7").map(|issue| issue.id.as_str()),
        Some("issue-3")
    );
    // Two accounts have KFF-1: nothing is picked (spec 13).
    assert_eq!(index.unique("KFF-1"), None);
    assert_eq!(index.unique("NOPE-1"), None);
    assert_eq!(
        index
            .issues("KFF-1")
            .iter()
            .map(|issue| issue.account_id)
            .collect::<Vec<_>>(),
        vec![Some(work.id), Some(personal.id)],
        "the candidates are every account that has it, in issue id order"
    );

    // `known_tickets` (spec 05 §6 rule 1) is exactly the unambiguous set.
    let mut known: Vec<&str> = index.known().collect();
    known.sort_unstable();
    assert_eq!(known, vec!["LOG-7"]);

    let ambiguous: Vec<(&str, Vec<Option<&str>>)> = index
        .ambiguous()
        .map(|(identifier, candidates)| {
            (
                identifier,
                candidates
                    .iter()
                    .map(|issue| index.account_name(issue))
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        ambiguous,
        vec![("KFF-1", vec![Some("Work"), Some("Personal")])],
        "an ambiguity names the accounts it is between"
    );
}

#[tokio::test]
async fn a_ticket_without_an_account_has_no_name() {
    let db = memory_db().await;
    issues::upsert(&db, &issue("issue-1", "KFF-1"))
        .await
        .expect("issue");

    let index = issues::IdentifierIndex::load(&db).await.expect("index");
    let row = index.unique("KFF-1").expect("one issue");
    assert_eq!(index.account_name(row), None);
}

#[tokio::test]
async fn an_everhour_account_round_trips_through_its_repository() {
    let db = memory_db().await;
    let account = accounts::create_everhour(&db, "Everhour", "https://api.everhour.com", now())
        .await
        .expect("create");
    assert!(account.enabled);
    assert_eq!(account.user_id, None);

    accounts::set_everhour_user(&db, account.id, "42", "Rémy")
        .await
        .expect("user");
    let reloaded = accounts::everhour_by_id(&db, account.id)
        .await
        .expect("read");
    assert_eq!(reloaded.user_id.as_deref(), Some("42"));
    assert_eq!(reloaded.user_name.as_deref(), Some("Rémy"));

    accounts::update_everhour(
        &db,
        account.id,
        "Everhour (old)",
        "https://api.everhour.com",
        false,
    )
    .await
    .expect("update");
    assert!(
        !accounts::everhour_by_id(&db, account.id)
            .await
            .expect("read")
            .enabled
    );

    accounts::delete_everhour(&db, account.id)
        .await
        .expect("delete");
    assert!(accounts::everhour(&db).await.expect("accounts").is_empty());
}

/// The `issue` rebuild of `m20261027_000004` keeps the tickets of a database
/// that already has them.
///
/// SQLite cannot drop the implicit unique index of `identifier` in place, so
/// the migration creates `issue_new`, copies the rows, drops `issue` and
/// renames — the copy is the whole of the data's safety here, and a column it
/// forgot would lose its values silently.
#[tokio::test]
async fn the_account_migration_keeps_the_tickets_of_a_populated_database() {
    let db = Database::connect("sqlite::memory:")
        .await
        .expect("an in-memory sqlite database");
    // The schema as it was before the account tables: `issue` without
    // `account_id`, the unique index of `identifier` still implicit.
    Migrator::up(&db, Some(3)).await.expect("migrate up to #3");

    // Two tickets, the first with every nullable column set: a column the copy
    // forgets is a value that goes missing.
    db.execute_unprepared(
        "INSERT INTO issue (id, identifier, title, description, url, team_key, project_name,
             state_name, state_type, priority, linear_estimate, due_date, labels_json, parent_id,
             sort_order, sub_issue_sort_order, creator_id, assignee_id, created_at, updated_at,
             started_at, completed_at, canceled_at, archived_at, is_mine, raw_json, synced_at)
         VALUES
           ('issue-1', 'KFF-1', 'Fix the thing', 'Steps', 'https://linear.app/x/KFF-1', 'KFF',
            'Primagaz', 'In Progress', 'started', 1, 4.5, '2027-02-01', '[\"bug\"]', NULL, 2.0,
            1.5, 'user-me', 'user-me', '2027-01-15T08:00:00+00:00',
            '2027-01-15T08:00:00+00:00', '2027-01-14T08:00:00+00:00', NULL, NULL, NULL, 1,
            '{\"id\":\"issue-1\"}', '2027-01-15T08:00:00+00:00'),
           ('issue-2', 'KFF-2', 'Other', NULL, 'https://linear.app/x/KFF-2', 'KFF', NULL, 'Todo',
            'unstarted', 3, NULL, NULL, '[]', 'issue-1', 1.0, NULL, NULL, 'user-other',
            '2027-01-15T08:00:00+00:00', '2027-01-15T08:00:00+00:00', NULL, NULL, NULL, NULL, 0,
            '{}', '2027-01-15T08:00:00+00:00')",
    )
    .await
    .expect("two tickets");

    // Rows that name a ticket by id: nothing declares a foreign key to `issue`,
    // so the rebuild must leave them alone.
    db.execute_unprepared(
        "INSERT INTO issue_relation (id, issue_id, related_issue_id, type)
         VALUES ('rel-1', 'issue-1', 'issue-2', 'blocks')",
    )
    .await
    .expect("a relation");
    db.execute_unprepared(
        "INSERT INTO placement (issue_id, bucket_id, position, placed_at)
         VALUES ('issue-2', NULL, 1.0, '2027-01-15T08:00:00+00:00')",
    )
    .await
    .expect("a placement");
    db.execute_unprepared(
        "INSERT INTO discard (issue_id, discarded_at, reason)
         VALUES ('issue-1', '2027-01-15T08:00:00+00:00', NULL)",
    )
    .await
    .expect("a discard");

    Migrator::up(&db, None)
        .await
        .expect("apply the account tables");

    let rows = entity::issue::Entity::find()
        .order_by_asc(entity::issue::Column::Id)
        .all(&db)
        .await
        .expect("the tickets");
    assert_eq!(rows.len(), 2, "both tickets survived the rebuild");
    let first = &rows[0];
    assert_eq!(first.identifier, "KFF-1");
    assert_eq!(first.title, "Fix the thing");
    assert_eq!(first.description.as_deref(), Some("Steps"));
    assert_eq!(first.team_key, "KFF");
    assert_eq!(first.project_name.as_deref(), Some("Primagaz"));
    assert_eq!(
        (first.state_name.as_str(), first.state_type.as_str()),
        ("In Progress", "started")
    );
    assert_eq!(first.priority, 1);
    assert_eq!(first.linear_estimate, Some(4.5));
    assert_eq!(
        first.due_date,
        Some(chrono::NaiveDate::from_ymd_opt(2027, 2, 1).expect("a date"))
    );
    assert_eq!(first.labels_json, r#"["bug"]"#);
    assert_eq!(first.sort_order, 2.0);
    assert_eq!(first.sub_issue_sort_order, Some(1.5));
    assert_eq!(first.creator_id.as_deref(), Some("user-me"));
    assert_eq!(first.assignee_id.as_deref(), Some("user-me"));
    assert_eq!(first.created_at, now());
    assert_eq!(first.updated_at, now());
    assert_eq!(
        first.started_at,
        Some(at(1_799_913_600)),
        "2027-01-14T08:00:00Z"
    );
    assert!(first.is_mine);
    assert_eq!(first.raw_json, r#"{"id":"issue-1"}"#);
    assert_eq!(first.synced_at, now());
    assert_eq!(
        first.account_id, None,
        "a ticket cached before the accounts has none yet (spec 13)"
    );
    assert_eq!(rows[1].parent_id.as_deref(), Some("issue-1"));
    assert!(!rows[1].is_mine);
    assert_eq!(rows[1].identifier, "KFF-2");

    // The neighbours of the tickets are untouched.
    assert_eq!(
        entity::issue_relation::Entity::find()
            .count(&db)
            .await
            .expect("relations"),
        1
    );
    assert_eq!(
        repo::placements::list(&db).await.expect("placements").len(),
        1
    );
    assert_eq!(
        repo::discards::discarded_issue_ids(&db)
            .await
            .expect("discards"),
        vec!["issue-1".to_owned()]
    );

    // The tickets without an account share one slot as far as the uniqueness
    // rule goes, so the old `identifier` uniqueness still holds for them…
    let clash = issue("issue-3", "KFF-1");
    let error = issues::upsert(&db, &clash)
        .await
        .expect_err("KFF-1 is taken among the tickets without an account");
    assert!(
        matches!(error, autosched_db::Error::Db(_)),
        "error was {error:?}"
    );

    // …while a connected workspace may use the same identifier (spec 13).
    let account = accounts::create_linear(&db, "Work", "https://linear", now())
        .await
        .expect("create");
    let mut elsewhere = issue("issue-4", "KFF-1");
    elsewhere.account_id = Some(account.id);
    issues::upsert(&db, &elsewhere)
        .await
        .expect("another workspace may use KFF-1");
}
