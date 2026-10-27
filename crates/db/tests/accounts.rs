//! The Linear and Everhour account repositories
//! (`docs/spec/13-multi-account.md`).

mod common;

use autosched_db::repo::{accounts, issues};
use autosched_db::testing::memory_db;
use common::{issue, now};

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
        autosched_db::repo::placements::list(&db)
            .await
            .expect("placements")
            .is_empty(),
        "its placement went with it"
    );
    assert_eq!(
        autosched_db::repo::discards::discarded_issue_ids(&db)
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
