//! `sync` / `fetch_by_identifiers` against the recorded fixtures of
//! `tests/fixtures/` (spec 02 §Testability).
//!
//! Every mock asserts it is hit exactly once, so a test that makes an extra
//! request fails instead of passing quietly.

mod common;

use std::collections::HashMap;

use autosched_db::repo::{issues, relations, settings};
use autosched_linear::{
    Error, HardDeadline, Organization, SyncMode, Viewer, fetch_by_identifiers, label_catalog,
    labels_key, last_sync_key, set_hard_deadline, set_issue_state, sync, team_states,
    unknown_identifiers_key, viewer_key, workflow_states_key,
};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use common::*;
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, ResponseTemplate};

/// The viewer, both mine pages and the two closure levels of the recorded
/// workspace — the mocks shared by the pagination tests.
async fn mount_full_workspace(server: &wiremock::MockServer) {
    mount_graphql(server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        server,
        json!({ "after": null, "filter": full_filter() }),
        fixture("mine_page1.json"),
    )
    .await;
    mount_graphql(
        server,
        json!({ "after": "cursor-page-2", "filter": full_filter() }),
        fixture("mine_page2.json"),
    )
    .await;
    mount_graphql(
        server,
        json!({ "i0": P, "i1": C, "i2": B }),
        fixture("closure_level1.json"),
    )
    .await;
    mount_graphql(
        server,
        json!({ "i0": GP, "i1": GC }),
        fixture("closure_level2.json"),
    )
    .await;
    mount_team_states(server, &[TEAM]).await;
}

#[tokio::test]
async fn full_sync_pages_mine_and_follows_the_structure_closure() {
    let server = server().await;
    mount_full_workspace(&server).await;
    let db = db().await;

    let report = sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect("sync");

    assert_eq!(
        report.viewer,
        Viewer {
            id: ME.to_owned(),
            name: "Rémy".to_owned(),
            organization: Organization {
                id: WORKSPACE.to_owned(),
                url_key: "offworld".to_owned(),
            }
        }
    );
    assert_eq!(report.issues, 7, "mine (2) + closure (5)");
    assert_eq!(report.relations, 2);
    assert_eq!(report.last_sync, Some(instant("2027-01-12T11:00:00Z")));

    let mut identifiers: Vec<String> = issues::list(&db)
        .await
        .expect("list")
        .into_iter()
        .map(|row| row.identifier)
        .collect();
    identifiers.sort();
    assert_eq!(
        identifiers,
        [
            "KFF-0", "KFF-1", "KFF-101", "KFF-102", "KFF-103", "KFF-201", "KFF-90"
        ]
    );
    assert_eq!(
        issues::get(&db, OTHER).await.expect("get"),
        None,
        "only a `blocks` relation pulls its target into the closure"
    );

    let a = issues::get(&db, A).await.expect("get").expect("cached");
    assert!(a.is_mine);
    assert_eq!(a.parent_id.as_deref(), Some(P));
    assert_eq!(a.state_type, "started");
    assert_eq!(a.state_name, "In Progress");
    assert_eq!(a.priority, 1);
    assert_eq!(a.linear_estimate, Some(3.0));
    assert_eq!(
        a.due_date,
        Some(NaiveDate::from_ymd_opt(2027, 1, 20).expect("date"))
    );
    assert_eq!(a.project_name.as_deref(), Some("Autosched"));
    assert_eq!(a.team_key, "KFF");
    assert_eq!(a.labels_json, r#"["Hard Deadline"]"#);
    assert_eq!(a.synced_at, now());
    assert_eq!(
        serde_json::from_str::<Value>(&a.raw_json).expect("raw json")["id"],
        json!(A)
    );

    let p = issues::get(&db, P).await.expect("get").expect("cached");
    assert!(!p.is_mine, "an ancestor that is not mine is context only");
    assert_eq!(p.parent_id.as_deref(), Some(GP));

    let rows = relations::list(&db).await.expect("relations");
    let blocks = rows
        .iter()
        .find(|row| row.id == "rel-1")
        .expect("the blocks relation");
    assert_eq!(blocks.issue_id, B, "B blocks A");
    assert_eq!(blocks.related_issue_id, A);
    assert_eq!(blocks.relation_type, "blocks");

    assert_eq!(
        settings::get::<Viewer>(&db, &viewer_key(ACCOUNT))
            .await
            .expect("viewer"),
        Some(Viewer {
            id: ME.to_owned(),
            name: "Rémy".to_owned(),
            organization: Organization {
                id: WORKSPACE.to_owned(),
                url_key: "offworld".to_owned(),
            }
        })
    );
    assert_eq!(
        settings::get::<DateTime<Utc>>(&db, &last_sync_key(ACCOUNT))
            .await
            .expect("cursor"),
        Some(instant("2027-01-12T11:00:00Z")),
        "the cursor is the greatest updatedAt seen"
    );
    assert_eq!(
        authorizations(&server).await,
        vec![API_KEY.to_owned(); 6],
        "a personal API key is sent bare, without `Bearer` (spec 02)"
    );
}

#[tokio::test]
async fn a_full_sync_ignores_the_cursor() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "after": null }),
        fixture("mine_page1.json"),
    )
    .await;
    mount_graphql(
        &server,
        json!({ "after": "cursor-page-2" }),
        fixture("mine_page2.json"),
    )
    .await;
    mount_graphql(
        &server,
        json!({ "i0": P, "i1": C, "i2": B }),
        fixture("closure_level1.json"),
    )
    .await;
    mount_graphql(
        &server,
        json!({ "i0": GP, "i1": GC }),
        fixture("closure_level2.json"),
    )
    .await;
    mount_team_states(&server, &[TEAM]).await;

    let db = db().await;
    settings::set(
        &db,
        &last_sync_key(ACCOUNT),
        &instant("2027-01-14T00:00:00Z"),
    )
    .await
    .expect("seed the cursor");

    sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect("sync");

    let filters: Vec<Value> = received_variables(&server)
        .await
        .into_iter()
        .filter_map(|variables| variables.get("filter").cloned())
        .collect();
    assert_eq!(filters.len(), 2, "one filter per mine page");
    for filter in filters {
        assert_eq!(filter, full_filter(), "a full sync sends no updatedAt");
    }
}

#[tokio::test]
async fn an_incremental_sync_overlaps_the_cursor_by_five_minutes() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    let mut filter = full_filter();
    // The cursor is 2027-01-11T00:00:00Z; the overlap is five minutes.
    filter["updatedAt"] = json!({ "gt": "2027-01-10T23:55:00.000Z" });
    mount_graphql(
        &server,
        json!({ "after": null, "filter": filter }),
        fixture("mine_page1.json"),
    )
    .await;
    mount_graphql(
        &server,
        json!({ "after": "cursor-page-2", "filter": filter }),
        fixture("mine_page2.json"),
    )
    .await;
    mount_graphql(
        &server,
        json!({ "i0": P, "i1": C, "i2": B }),
        fixture("closure_level1.json"),
    )
    .await;
    mount_graphql(
        &server,
        json!({ "i0": GP, "i1": GC }),
        fixture("closure_level2.json"),
    )
    .await;
    mount_team_states(&server, &[TEAM]).await;

    let db = db().await;
    settings::set(
        &db,
        &last_sync_key(ACCOUNT),
        &instant("2027-01-11T00:00:00Z"),
    )
    .await
    .expect("seed the cursor");

    let report = sync(&db, &client(&server), ACCOUNT, SyncMode::Incremental, now())
        .await
        .expect("sync");

    assert_eq!(report.last_sync, Some(instant("2027-01-12T11:00:00Z")));
}

#[tokio::test]
async fn sync_follows_the_nested_pages_of_children_and_relations() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "after": null }),
        fixture("mine_nested.json"),
    )
    .await;
    mount_graphql(
        &server,
        json!({
            "id": N,
            "children": "children-cursor-1",
            "relations": "relations-cursor-1",
            "inverseRelations": null,
        }),
        fixture("nested_page2.json"),
    )
    .await;
    mount_graphql(
        &server,
        json!({ "i0": C1, "i1": C2, "i2": X }),
        fixture("closure_nested.json"),
    )
    .await;
    mount_team_states(&server, &[TEAM]).await;

    let db = db().await;
    let report = sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect("sync");

    assert_eq!(
        report.issues, 4,
        "the parent plus both child pages plus the blocker"
    );
    assert_eq!(
        report.relations, 1,
        "the relation that came on the second page"
    );

    let n = issues::get(&db, N).await.expect("get").expect("cached");
    let raw: Value = serde_json::from_str(&n.raw_json).expect("raw json");
    assert_eq!(
        raw["children"]["nodes"].as_array().expect("children").len(),
        2,
        "raw_json keeps every child page"
    );

    let rows = relations::list(&db).await.expect("relations");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].issue_id, N);
    assert_eq!(rows[0].related_issue_id, X);
    assert_eq!(rows[0].relation_type, "blocks");
    assert!(
        issues::get(&db, C2).await.expect("get").is_some(),
        "the child of the second page joins the closure"
    );
}

/// The sync caches the workflow states of the teams it saw, which is what the
/// pages offer "Mark done" / "Mark canceled" from (spec 02 §Mutations).
#[tokio::test]
async fn a_sync_caches_the_workflow_states_of_the_teams_it_saw() {
    let server = server().await;
    mount_full_workspace(&server).await;
    let db = db().await;

    sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect("sync");

    let states = team_states(&db, ACCOUNT).await.expect("the states");
    assert_eq!(states.len(), 1, "the sync saw one team");
    assert_eq!(states[0].key, TEAM_KEY);
    assert_eq!(
        states[0]
            .states
            .iter()
            .map(|state| state.name.as_str())
            .collect::<Vec<_>>(),
        [
            "Triage",
            "Todo",
            "In Progress",
            "Done",
            "In Production",
            "Canceled"
        ],
        "every state of the team, in Linear's order"
    );
    assert_eq!(
        settings::get::<Vec<autosched_linear::TeamStates>>(&db, &workflow_states_key(ACCOUNT))
            .await
            .expect("the setting"),
        Some(states),
        "the cache is the setting the app reads"
    );

    // The cached tickets carry the UUID of the state they are in, which is what
    // an `issueUpdate` sends and what an undo puts back.
    let issue = issues::get(&db, A).await.expect("get").expect("cached");
    assert_eq!(issue.state_name, "In Progress");
    assert_eq!(issue.state_id.as_deref(), Some("state-in-progress"));
}

/// An incremental sync does not ask again for the states it already has: the
/// states of a team change when the workspace is reconfigured, which is what a
/// full resync is for.
#[tokio::test]
async fn an_incremental_sync_does_not_ask_again_for_the_states_it_has() {
    let server = server().await;
    mount_full_workspace(&server).await;
    let db = db().await;
    cache_states(&db).await;

    sync(&db, &client(&server), ACCOUNT, SyncMode::Incremental, now())
        .await
        .expect("sync");

    assert_eq!(
        state_requests(&server).await,
        0,
        "the team's states are already cached"
    );
    assert_eq!(
        team_states(&db, ACCOUNT).await.expect("the states").len(),
        1,
        "and the cache survived the sync"
    );
}

/// A full resync re-reads them, so a state added in Linear shows up.
#[tokio::test]
async fn a_full_resync_re_reads_the_workflow_states() {
    let server = server().await;
    mount_full_workspace(&server).await;
    let db = db().await;
    cache_states(&db).await;

    sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect("sync");

    assert_eq!(state_requests(&server).await, 1);
}

/// How many workflow-states requests the server received.
async fn state_requests(server: &wiremock::MockServer) -> usize {
    received_variables(server)
        .await
        .into_iter()
        .filter(|variables| variables.get("id") == Some(&json!(TEAM)))
        .count()
}

/// The workflow-states cache as a previous sync would have left it.
async fn cache_states(db: &sea_orm::DatabaseConnection) {
    let team = team_states_fixture(TEAM)["data"]["team"].clone();
    let states: autosched_linear::TeamStates = serde_json::from_value(json!({
        "id": team["id"],
        "key": team["key"],
        "name": team["name"],
        "states": team["states"]["nodes"],
    }))
    .expect("the fixture is a team's states");
    settings::set(db, &workflow_states_key(ACCOUNT), &vec![states])
        .await
        .expect("seed the states");
}

/// The one Linear write: `issueUpdate(stateId)` moves the issue and the cache
/// keeps Linear's own answer (spec 02 §Mutations).
#[tokio::test]
async fn set_issue_state_moves_the_issue_and_caches_what_linear_answered() {
    let server = server().await;
    mount_full_workspace(&server).await;
    let db = db().await;
    sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect("sync");

    // The node Linear answers the write with: the same ticket, moved to Done.
    let mut done =
        mine_page_of(A, "KFF-101", ME, "2027-01-12T11:00:00.000Z")["data"]["issues"]["nodes"][0]
            .clone();
    done["state"] = json!({ "id": "state-done", "name": "Done", "type": "completed" });
    mount_graphql(
        &server,
        json!({ "id": A, "stateId": "state-done" }),
        issue_update(done, true),
    )
    .await;

    let row = set_issue_state(
        &db,
        &client(&server),
        ACCOUNT,
        A,
        "state-done",
        at(NOW + 60),
    )
    .await
    .expect("the write");

    assert_eq!(row.state_name, "Done");
    assert_eq!(row.state_id.as_deref(), Some("state-done"));
    assert_eq!(row.state_type, "completed");
    let cached = issues::get(&db, A).await.expect("get").expect("cached");
    assert_eq!(cached.state_name, "Done", "the cache follows the write");
    assert_eq!(cached.synced_at, at(NOW + 60));
}

/// A write Linear accepted and refused (`success: false`) is an error: the
/// caller must not tell the user the ticket moved.
#[tokio::test]
async fn an_update_linear_refuses_is_an_error() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    let refused =
        mine_page_of(A, "KFF-101", ME, "2027-01-12T11:00:00.000Z")["data"]["issues"]["nodes"][0]
            .clone();
    mount_graphql(
        &server,
        json!({ "id": A, "stateId": "state-done" }),
        issue_update(refused, false),
    )
    .await;

    let db = db().await;
    let error = set_issue_state(&db, &client(&server), ACCOUNT, A, "state-done", now())
        .await
        .expect_err("the write was refused");
    assert!(
        error.to_string().contains("refused to move issue"),
        "error was {error}"
    );
    assert!(
        issues::get(&db, A).await.expect("get").is_none(),
        "nothing was cached from a refused write"
    );
}

#[tokio::test]
async fn a_cursor_that_does_not_advance_fails_the_sync() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    // `hasNextPage` without a cursor that moves forward would page forever.
    let mut page = fixture("mine_page1.json");
    page["data"]["issues"]["pageInfo"] = json!({ "hasNextPage": true, "endCursor": "stuck" });
    mount_graphql(&server, json!({ "after": null }), page.clone()).await;
    mount_graphql(&server, json!({ "after": "stuck" }), page).await;

    let db = db().await;
    let error = sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect_err("a stuck cursor must not loop");

    assert!(
        matches!(error, Error::MissingEndCursor { operation: "Mine" }),
        "got {error}"
    );
}

#[tokio::test]
async fn a_nested_cursor_that_does_not_advance_fails_the_sync() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "after": null }),
        fixture("mine_nested.json"),
    )
    .await;
    // The children page claims another page at the cursor it was asked with.
    mount_graphql(
        &server,
        json!({
            "id": N,
            "children": "children-cursor-1",
            "relations": "relations-cursor-1",
            "inverseRelations": null,
        }),
        json!({ "data": { "issue": {
            "id": N,
            "children": {
                "pageInfo": { "hasNextPage": true, "endCursor": "children-cursor-1" },
                "nodes": [],
            },
            "relations": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [],
            },
            "inverseRelations": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [],
            },
        }}}),
    )
    .await;

    let db = db().await;
    let error = sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect_err("a stuck cursor must not loop");

    assert!(
        matches!(
            error,
            Error::MissingEndCursor {
                operation: "Children"
            }
        ),
        "got {error}"
    );
}

#[tokio::test]
async fn http_429_is_retried_with_the_injected_backoff() {
    let server = server().await;
    Mock::given(method("POST"))
        .and(path(GRAPHQL_PATH))
        .respond_with(ResponseTemplate::new(429).set_body_json(fixture("rate_limited.json")))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    mount_full_workspace(&server).await;

    let db = db().await;
    let started = std::time::Instant::now();
    let report = sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect("the retried requests must succeed");
    assert_eq!(report.issues, 7);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "the test backoff (1ms) must be used, not the 1s default"
    );
}

#[tokio::test]
async fn a_ratelimited_graphql_error_is_retried() {
    let server = server().await;
    Mock::given(method("POST"))
        .and(path(GRAPHQL_PATH))
        .and(body_partial_json(json!({ "variables": null })))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture("rate_limited.json")))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    mount_full_workspace(&server).await;

    let db = db().await;
    let started = std::time::Instant::now();
    let report = sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect("the retried requests must succeed");
    assert_eq!(report.issues, 7);
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[tokio::test]
async fn graphql_errors_fail_the_sync() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "after": null }),
        fixture("mine_error.json"),
    )
    .await;

    let db = db().await;
    let error = sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect_err("an authentication error must not pass");

    assert!(
        matches!(
            error,
            Error::GraphQl {
                operation: "Mine",
                ..
            }
        ),
        "got {error}"
    );
}

#[tokio::test]
async fn a_closure_issue_linear_cannot_return_fails_the_sync() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    let mut page = fixture("mine_page1.json");
    page["data"]["issues"]["pageInfo"]["hasNextPage"] = json!(false);
    mount_graphql(&server, json!({ "after": null }), page).await;
    mount_graphql(
        &server,
        json!({ "i0": P, "i1": C, "i2": B }),
        fixture("closure_missing.json"),
    )
    .await;

    let db = db().await;
    let error = sync(&db, &client(&server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect_err("a missing ancestor must fail the sync");

    assert!(
        matches!(&error, Error::MissingIssue { id, .. } if id == P),
        "got {error}"
    );
}

#[tokio::test]
async fn nodes_that_cannot_be_cached_fail_the_sync() {
    let mut broken = fixture("mine_page1.json");
    broken["data"]["issues"]["nodes"][0]["priority"] = json!(9.0);
    let error = sync_one_mine_page(broken).await.expect_err("priority");
    assert!(error.to_string().contains("priority 9"), "got {error}");

    let mut broken = fixture("mine_page1.json");
    broken["data"]["issues"]["nodes"][0]["dueDate"] = json!("tomorrow");
    let error = sync_one_mine_page(broken).await.expect_err("due date");
    assert!(error.to_string().contains("dueDate"), "got {error}");

    let mut broken = fixture("mine_page1.json");
    broken["data"]["issues"]["nodes"][0]["state"]["type"] = json!("frozen");
    let error = sync_one_mine_page(broken).await.expect_err("state type");
    assert!(error.to_string().contains("frozen"), "got {error}");

    let mut broken = fixture("mine_page1.json");
    broken["data"]["issues"]["nodes"][0]
        .as_object_mut()
        .expect("an issue object")
        .remove("url");
    let error = sync_one_mine_page(broken).await.expect_err("missing url");
    assert!(
        matches!(
            error,
            Error::Decode {
                operation: "Mine",
                ..
            }
        ),
        "got {error}"
    );
}

#[tokio::test]
async fn fetch_by_identifiers_records_the_unknown_ones() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "i0": "KFF-1", "i1": "KFF-404", "i2": "KFF-2" }),
        fixture("identifiers_partial.json"),
    )
    .await;

    let db = db().await;
    let identifiers = ["KFF-1", "KFF-404", "KFF-2"].map(str::to_owned);
    let report = fetch_by_identifiers(&db, &client(&server), ACCOUNT, &identifiers, now())
        .await
        .expect("fetch");

    assert_eq!(report.issues, 2);
    assert_eq!(report.unknown, ["KFF-404"]);
    assert!(report.skipped.is_empty());
    assert_eq!(
        settings::get::<HashMap<String, DateTime<Utc>>>(&db, &unknown_identifiers_key(ACCOUNT))
            .await
            .expect("unknowns"),
        Some(HashMap::from([("KFF-404".to_owned(), now())]))
    );

    let kff1 = issues::get_by_identifier(&db, "KFF-1")
        .await
        .expect("get")
        .expect("cached");
    assert!(
        !kff1.is_mine,
        "is_mine is computed for backfilled issues too"
    );
    assert!(
        issues::get_by_identifier(&db, "KFF-404")
            .await
            .expect("get")
            .is_none()
    );
    assert_eq!(
        settings::get::<DateTime<Utc>>(&db, &last_sync_key(ACCOUNT))
            .await
            .expect("cursor"),
        None,
        "a backfill is not a sync pass"
    );
}

#[tokio::test]
async fn an_all_or_nothing_batch_error_is_isolated_per_identifier() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "i0": "KFF-1", "i1": "KFF-404", "i2": "KFF-2" }),
        fixture("identifiers_all_or_nothing.json"),
    )
    .await;
    // `issue(id:): Issue!`, so the missing identifier nulls the whole
    // response: the retry asks for the values Linear did not blame, and they
    // resolve together.
    let mut retry = fixture("identifier_kff1.json");
    retry["data"]["i1"] = fixture("identifier_kff2.json")["data"]["i0"].clone();
    mount_graphql(&server, json!({ "i0": "KFF-1", "i1": "KFF-2" }), retry).await;

    let db = db().await;
    let identifiers = ["KFF-1", "KFF-404", "KFF-2"].map(str::to_owned);
    let report = fetch_by_identifiers(&db, &client(&server), ACCOUNT, &identifiers, now())
        .await
        .expect("fetch");

    assert_eq!(report.issues, 2);
    assert_eq!(report.unknown, ["KFF-404"]);
}

#[tokio::test]
async fn a_repeated_identifier_is_looked_up_once() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "i0": "KFF-1" }),
        fixture("identifier_kff1.json"),
    )
    .await;

    let db = db().await;
    let identifiers = ["KFF-1", "kff-1"].map(str::to_owned);
    let report = fetch_by_identifiers(&db, &client(&server), ACCOUNT, &identifiers, now())
        .await
        .expect("fetch");

    assert_eq!(report.issues, 1);
    assert!(report.unknown.is_empty());
    assert!(report.skipped.is_empty());
}

#[tokio::test]
async fn an_error_that_names_no_value_fails_the_fetch() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "i0": "KFF-1" }),
        json!({
            "data": null,
            "errors": [{ "message": "Authentication required" }]
        }),
    )
    .await;

    let db = db().await;
    let error = fetch_by_identifiers(&db, &client(&server), ACCOUNT, &["KFF-1".to_owned()], now())
        .await
        .expect_err("only an error that names an identifier means 'unknown'");

    assert!(
        matches!(
            error,
            Error::GraphQl {
                operation: "Issues",
                ..
            }
        ),
        "got {error}"
    );
}

#[tokio::test]
async fn fetch_by_identifiers_records_a_single_unknown_identifier() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "i0": "KFF-404" }),
        fixture("identifier_error.json"),
    )
    .await;

    let db = db().await;
    let report = fetch_by_identifiers(
        &db,
        &client(&server),
        ACCOUNT,
        &["KFF-404".to_owned()],
        now(),
    )
    .await
    .expect("fetch");

    assert_eq!(report.issues, 0);
    assert_eq!(report.unknown, ["KFF-404"]);
    assert_eq!(
        settings::get::<HashMap<String, DateTime<Utc>>>(&db, &unknown_identifiers_key(ACCOUNT))
            .await
            .expect("unknowns"),
        Some(HashMap::from([("KFF-404".to_owned(), now())]))
    );
}

#[tokio::test]
async fn unknown_identifiers_are_not_retried_within_seven_days() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "i0": "KFF-1" }),
        fixture("identifier_kff1.json"),
    )
    .await;

    let db = db().await;
    let yesterday = now() - TimeDelta::days(1);
    settings::set(
        &db,
        &unknown_identifiers_key(ACCOUNT),
        &HashMap::from([("kff-404".to_owned(), yesterday)]),
    )
    .await
    .expect("seed the unknown identifiers");

    let identifiers = ["KFF-1", "KFF-404"].map(str::to_owned);
    let report = fetch_by_identifiers(&db, &client(&server), ACCOUNT, &identifiers, now())
        .await
        .expect("fetch");

    assert_eq!(report.issues, 1);
    assert!(report.unknown.is_empty());
    assert_eq!(report.skipped, ["KFF-404"]);
    assert_eq!(
        settings::get::<HashMap<String, DateTime<Utc>>>(&db, &unknown_identifiers_key(ACCOUNT))
            .await
            .expect("unknowns"),
        Some(HashMap::from([("KFF-404".to_owned(), yesterday)])),
        "the record keeps its original instant, normalised"
    );
}

#[tokio::test]
async fn unknown_identifiers_are_retried_after_seven_days() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_graphql(
        &server,
        json!({ "i0": "KFF-404" }),
        fixture("identifier_error.json"),
    )
    .await;

    let db = db().await;
    settings::set(
        &db,
        &unknown_identifiers_key(ACCOUNT),
        &HashMap::from([("KFF-404".to_owned(), now() - TimeDelta::days(8))]),
    )
    .await
    .expect("seed the unknown identifiers");

    let report = fetch_by_identifiers(
        &db,
        &client(&server),
        ACCOUNT,
        &["KFF-404".to_owned()],
        now(),
    )
    .await
    .expect("fetch");

    assert_eq!(report.unknown, ["KFF-404"]);
    assert_eq!(
        settings::get::<HashMap<String, DateTime<Utc>>>(&db, &unknown_identifiers_key(ACCOUNT))
            .await
            .expect("unknowns"),
        Some(HashMap::from([("KFF-404".to_owned(), now())])),
        "the expired record is replaced by the new instant"
    );
}

// ----- two connected workspaces (spec 13) ---------------------------------

/// The `viewer` answer of a workspace: its own user, its own organization.
fn workspace_viewer(user: &str, name: &str) -> Value {
    json!({ "data": { "viewer": {
        "id": user, "name": name,
        "organization": { "id": WORKSPACE, "urlKey": name }
    }}})
}

// ----- the hard-deadline write (spec 02 §Mutations) -----------------------

/// The label a hard deadline uses, as `issueLabels` answers it.
const HARD_LABEL: &str = "label-hard";

/// Every `IssueLabel` of the recorded workspace: one workspace-level label and
/// the team's own label of the same name (the team's wins, spec 02 §Mutations).
fn issue_labels_page() -> Value {
    json!({ "data": { "issueLabels": {
        "pageInfo": { "hasNextPage": false, "endCursor": null },
        "nodes": [
            { "id": "label-global-hard", "name": "Hard Deadline", "team": null },
            { "id": HARD_LABEL, "name": "Hard Deadline", "team": { "id": TEAM } },
            { "id": "label-bug", "name": "Bug", "team": null }
        ]
    } } })
}

/// Answer the workspace label query: it is the one request whose variables
/// are empty, so it is matched on its document, and exactly once.
async fn mount_issue_labels(server: &wiremock::MockServer) {
    use wiremock::matchers::body_string_contains;
    Mock::given(method("POST"))
        .and(path(GRAPHQL_PATH))
        .and(body_string_contains("query IssueLabels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_labels_page()))
        .expect(1)
        .mount(server)
        .await;
}

/// The `issueUpdate` documents the server received, in order: what Linear was
/// asked to select for the issue it answers a write with.
///
/// Linear answers only what a document selects, so the answer is only decodable
/// when both fragments are in it — the real failure this guards against came
/// from a fixture carrying `relations` the document had never asked for.
async fn update_queries(server: &wiremock::MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("requests are recorded")
        .iter()
        .filter_map(|request| {
            let body: Value = request.body_json().ok()?;
            let query = body["query"].as_str()?;
            query
                .contains("mutation UpdateIssue")
                .then(|| query.to_owned())
        })
        .collect()
}

/// The `issueUpdate(input: {…})` a command sent, as the server saw it.
async fn update_inputs(server: &wiremock::MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .expect("requests are recorded")
        .iter()
        .filter_map(|request| {
            let body: Value = request.body_json().ok()?;
            body["query"]
                .as_str()?
                .contains("mutation UpdateIssue")
                .then(|| body["variables"]["input"].clone())
        })
        .collect()
}

/// The node Linear answers a label write with: the ticket, its new label and
/// its due date.
fn labelled_issue(labels: Value, due: Value) -> Value {
    let mut issue =
        mine_page_of(A, "KFF-101", ME, "2027-01-12T11:00:00.000Z")["data"]["issues"]["nodes"][0]
            .clone();
    issue["labels"] = json!({ "nodes": labels });
    issue["dueDate"] = due;
    issue
}

/// The Hard deadline toggle adds the configured label **by name**, sends the
/// due date with it, and caches Linear's own answer (spec 02 §Mutations).
#[tokio::test]
async fn the_hard_deadline_toggle_adds_the_label_and_the_due_date() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    let db = db().await;

    // The catalog a previous read would have cached: the team's own label.
    settings::set(
        &db,
        &labels_key(ACCOUNT),
        &vec![
            autosched_linear::WorkspaceLabel {
                id: "label-global-hard".to_owned(),
                name: "Hard Deadline".to_owned(),
                team_id: None,
            },
            autosched_linear::WorkspaceLabel {
                id: HARD_LABEL.to_owned(),
                name: "Hard Deadline".to_owned(),
                team_id: Some(TEAM.to_owned()),
            },
        ],
    )
    .await
    .expect("seed the label catalog");
    cache_states(&db).await;

    let due = NaiveDate::from_ymd_opt(2027, 1, 22).expect("a date");
    mount_graphql(
        &server,
        json!({ "id": A, "input": { "addedLabelIds": [HARD_LABEL], "dueDate": "2027-01-22" } }),
        issue_update(
            labelled_issue(json!([{ "name": "Hard Deadline" }]), json!("2027-01-22")),
            true,
        ),
    )
    .await;

    let row = set_hard_deadline(
        &db,
        &client(&server),
        &HardDeadline {
            account_id: ACCOUNT,
            issue_id: A,
            team_key: TEAM_KEY,
            label_name: "Hard Deadline",
            hard: true,
            due: Some(due),
        },
        now(),
    )
    .await
    .expect("the write");

    assert_eq!(
        update_inputs(&server).await,
        vec![json!({ "addedLabelIds": [HARD_LABEL], "dueDate": "2027-01-22" }),],
        "one write, with the team's own label id and the date"
    );
    assert!(
        update_queries(&server).await[0].contains("fragment RelationFields on Issue"),
        "the write selects every fragment the issue it answers with is decoded from"
    );
    assert_eq!(
        row.labels_json, r#"["Hard Deadline"]"#,
        "the cache keeps Linear's own answer"
    );
    assert_eq!(row.due_date, Some(due));
    assert_eq!(
        issues::get(&db, A)
            .await
            .expect("get")
            .expect("cached")
            .due_date,
        Some(due)
    );
}

/// Removing the label sends only `removedLabelIds` and leaves the due date
/// alone: a soft deadline is still one (spec 02 §Mutations).
#[tokio::test]
async fn removing_the_hard_deadline_leaves_the_due_date_alone() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    let db = db().await;
    seed_label_catalog(&db).await;
    cache_states(&db).await;

    let keep = NaiveDate::from_ymd_opt(2027, 1, 22).expect("a date");
    mount_graphql(
        &server,
        json!({ "id": A, "input": { "removedLabelIds": [HARD_LABEL] } }),
        issue_update(labelled_issue(json!([]), json!("2027-01-22")), true),
    )
    .await;

    let row = set_hard_deadline(
        &db,
        &client(&server),
        &HardDeadline {
            account_id: ACCOUNT,
            issue_id: A,
            team_key: TEAM_KEY,
            label_name: "Hard Deadline",
            hard: false,
            // A date the page could have kept from its own model: a removal
            // does not write one.
            due: Some(keep),
        },
        now(),
    )
    .await
    .expect("the write");

    assert_eq!(
        update_inputs(&server).await,
        vec![json!({ "removedLabelIds": [HARD_LABEL] })]
    );
    assert_eq!(row.labels_json, "[]");
    assert_eq!(row.due_date, Some(keep), "the due date is untouched");
}

/// A label the cached table does not know is looked up once, and the answer
/// stays cached — the second toggle costs no extra request (spec 02
/// §Mutations: "label id looked up by name … and cached").
#[tokio::test]
async fn an_unknown_label_is_looked_up_once_and_cached() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_issue_labels(&server).await;
    let db = db().await;
    // The teams the lookup resolves the team's own label against.
    cache_states(&db).await;

    let due = NaiveDate::from_ymd_opt(2027, 1, 22).expect("a date");
    mount_graphql(
        &server,
        json!({ "id": A, "input": { "addedLabelIds": [HARD_LABEL], "dueDate": "2027-01-22" } }),
        issue_update(
            labelled_issue(json!([{ "name": "Hard Deadline" }]), json!("2027-01-22")),
            true,
        ),
    )
    .await;

    set_hard_deadline(
        &db,
        &client(&server),
        &HardDeadline {
            account_id: ACCOUNT,
            issue_id: A,
            team_key: TEAM_KEY,
            label_name: "Hard Deadline",
            hard: true,
            due: Some(due),
        },
        now(),
    )
    .await
    .expect("the first write fills the catalog");

    let catalog = label_catalog(&db, ACCOUNT).await.expect("the catalog");
    assert_eq!(catalog.len(), 3, "the whole workspace table is cached");
    assert_eq!(
        catalog
            .iter()
            .find(|label| label.id == HARD_LABEL)
            .expect("the team's label")
            .team_id
            .as_deref(),
        Some(TEAM)
    );
}

/// A name Linear does not have is an error, and nothing is written and nothing
/// created (spec 02 §Mutations): the page says the label does not exist.
#[tokio::test]
async fn a_label_the_workspace_does_not_have_is_an_error() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    mount_issue_labels(&server).await;
    let db = db().await;

    let error = set_hard_deadline(
        &db,
        &client(&server),
        &HardDeadline {
            account_id: ACCOUNT,
            issue_id: A,
            team_key: TEAM_KEY,
            label_name: "Very Hard Deadline",
            hard: true,
            due: None,
        },
        now(),
    )
    .await
    .expect_err("the workspace has no such label");

    assert!(
        matches!(error, Error::MissingLabel { ref name } if name == "Very Hard Deadline"),
        "{error:?}"
    );
    assert!(
        update_inputs(&server).await.is_empty(),
        "no label is created and no issue is written"
    );
}

/// A write Linear refused is an error, like a refused state change.
#[tokio::test]
async fn a_hard_deadline_write_linear_refuses_is_an_error() {
    let server = server().await;
    mount_graphql(&server, json!(null), fixture("viewer.json")).await;
    let db = db().await;
    seed_label_catalog(&db).await;
    cache_states(&db).await;
    mount_graphql(
        &server,
        json!({ "id": A, "input": { "addedLabelIds": [HARD_LABEL] } }),
        issue_update(labelled_issue(json!([]), json!(null)), false),
    )
    .await;

    let error = set_hard_deadline(
        &db,
        &client(&server),
        &HardDeadline {
            account_id: ACCOUNT,
            issue_id: A,
            team_key: TEAM_KEY,
            label_name: "Hard Deadline",
            hard: true,
            due: None,
        },
        now(),
    )
    .await
    .expect_err("Linear refused");

    assert!(matches!(error, Error::UpdateRefused { .. }), "{error:?}");
}

/// The label catalog of the tests: the workspace and the team label of the
/// same name, so a lookup has to pick the team's (which needs the team's own
/// id from the workflow-states cache).
async fn seed_label_catalog(db: &sea_orm::DatabaseConnection) {
    settings::set(
        db,
        &labels_key(ACCOUNT),
        &vec![
            autosched_linear::WorkspaceLabel {
                id: "label-global-hard".to_owned(),
                name: "Hard Deadline".to_owned(),
                team_id: None,
            },
            autosched_linear::WorkspaceLabel {
                id: HARD_LABEL.to_owned(),
                name: "Hard Deadline".to_owned(),
                team_id: Some(TEAM.to_owned()),
            },
        ],
    )
    .await
    .expect("seed the label catalog");
}

/// One page of mine issues holding the single issue `(id, identifier)`.
fn mine_page_of(id: &str, identifier: &str, assignee: &str, updated_at: &str) -> Value {
    let page_info = json!({
        "hasNextPage": false, "hasPreviousPage": false, "startCursor": null, "endCursor": null
    });
    json!({ "data": { "issues": { "pageInfo": page_info.clone(), "nodes": [{
        "id": id,
        "identifier": identifier,
        "title": format!("Ticket {identifier}"),
        "description": null,
        "url": format!("https://linear.app/{identifier}"),
        "priority": 3.0,
        "estimate": null,
        "dueDate": null,
        "sortOrder": 1.0,
        "subIssueSortOrder": null,
        "createdAt": "2026-12-01T08:00:00.000Z",
        "updatedAt": updated_at,
        "startedAt": null,
        "completedAt": null,
        "canceledAt": null,
        "archivedAt": null,
        "team": { "id": TEAM, "key": TEAM_KEY },
        "project": null,
        "state": { "id": "state-todo", "name": "Todo", "type": "unstarted" },
        "labels": { "nodes": [] },
        "parent": null,
        "creator": { "id": assignee },
        "assignee": { "id": assignee },
        "children": { "pageInfo": page_info.clone(), "nodes": [] },
        "relations": { "pageInfo": page_info.clone(), "nodes": [] },
        "inverseRelations": { "pageInfo": page_info, "nodes": [] }
    }]}}})
}

/// A second Linear account pointed at its own workspace.
async fn second_account(db: &sea_orm::DatabaseConnection, name: &str) -> i32 {
    autosched_db::repo::accounts::create_linear(db, name, "https://api.linear.app/graphql", now())
        .await
        .expect("the second account is created")
        .id
}

/// Two accounts sync from two workspaces: each ticket lands with its account,
/// each account keeps its own viewer and its own cursor — even when both
/// workspaces use the same team key (spec 13).
#[tokio::test]
async fn two_accounts_sync_from_their_own_workspaces_despite_the_same_identifier() {
    let work_server = server().await;
    mount_graphql(&work_server, json!(null), workspace_viewer(ME, "work")).await;
    mount_graphql(
        &work_server,
        json!({ "after": null, "filter": full_filter() }),
        mine_page_of(A, "KFF-1", ME, "2027-01-10T10:00:00.000Z"),
    )
    .await;

    mount_team_states(&work_server, &[TEAM]).await;

    let personal_server = server().await;
    // The second workspace's *viewer* is another user: an issue assigned to the
    // first account's viewer is not mine here.
    let other_viewer = "00000000-0000-4000-8000-000000000002";
    mount_graphql(
        &personal_server,
        json!(null),
        workspace_viewer(other_viewer, "personal"),
    )
    .await;
    mount_graphql(
        &personal_server,
        json!({ "after": null, "filter": full_filter() }),
        json!({ "data": { "issues": {
            "pageInfo": { "hasNextPage": false, "hasPreviousPage": false,
                          "startCursor": null, "endCursor": null },
            "nodes": [
                mine_page_of(X, "KFF-1", ME, "2027-01-12T10:00:00.000Z")
                    ["data"]["issues"]["nodes"][0].clone(),
                mine_page_of(C1, "LOG-7", other_viewer, "2027-01-12T11:00:00.000Z")
                    ["data"]["issues"]["nodes"][0].clone()
            ]
        }}}),
    )
    .await;

    mount_team_states(&personal_server, &[TEAM]).await;

    let db = db().await;
    let personal = second_account(&db, "personal").await;

    let work_report = sync(&db, &client(&work_server), ACCOUNT, SyncMode::Full, now())
        .await
        .expect("the first workspace syncs");
    let personal_report = sync(
        &db,
        &client(&personal_server),
        personal,
        SyncMode::Full,
        now(),
    )
    .await
    .expect("the second workspace syncs");

    assert_eq!(work_report.issues, 1);
    assert_eq!(personal_report.issues, 2);

    // Every ticket belongs to the account that synced it.
    assert_eq!(
        issues::get(&db, A)
            .await
            .expect("issue")
            .map(|row| row.account_id),
        Some(Some(ACCOUNT))
    );
    assert_eq!(
        issues::get(&db, X)
            .await
            .expect("issue")
            .map(|row| row.account_id),
        Some(Some(personal))
    );

    // "Mine" is per account: LOG-7 is assigned to the second workspace's
    // viewer (mine there), while KFF-1 is assigned to the *first* account's
    // viewer, who is not me in the second workspace.
    assert!(
        issues::get(&db, C1)
            .await
            .expect("issue")
            .expect("cached")
            .is_mine,
        "the second account's own viewer is me there"
    );
    assert!(
        !issues::get(&db, X)
            .await
            .expect("issue")
            .expect("cached")
            .is_mine,
        "another account's viewer is not me"
    );

    // Each account keeps its own viewer and its own cursor.
    assert_eq!(
        settings::get::<Viewer>(&db, &viewer_key(ACCOUNT))
            .await
            .expect("viewer")
            .map(|v| v.id),
        Some(ME.to_owned())
    );
    assert_eq!(
        settings::get::<Viewer>(&db, &viewer_key(personal))
            .await
            .expect("viewer")
            .map(|v| v.id),
        Some(other_viewer.to_owned())
    );
    assert_eq!(
        settings::get::<DateTime<Utc>>(&db, &last_sync_key(ACCOUNT))
            .await
            .expect("cursor"),
        Some(instant("2027-01-10T10:00:00Z"))
    );
    assert_eq!(
        settings::get::<DateTime<Utc>>(&db, &last_sync_key(personal))
            .await
            .expect("cursor"),
        Some(instant("2027-01-12T11:00:00Z")),
        "a shared cursor would make one account skip the other's history"
    );

    // KFF-1 now names one ticket in each workspace: it resolves to neither.
    let index = issues::IdentifierIndex::load(&db).await.expect("index");
    assert_eq!(index.unique("KFF-1"), None);
    assert_eq!(
        index
            .issues("KFF-1")
            .iter()
            .map(|issue| issue.account_id)
            .collect::<Vec<_>>(),
        vec![Some(ACCOUNT), Some(personal)]
    );
    assert_eq!(
        index.unique("LOG-7").map(|issue| issue.id.as_str()),
        Some(C1)
    );
    let mut known: Vec<&str> = index.known().collect();
    known.sort_unstable();
    assert_eq!(known, vec!["LOG-7"]);
}

#[tokio::test]
async fn the_states_of_a_team_follow_their_pages() {
    let server = wiremock::MockServer::start().await;
    let mut first = team_states_fixture(TEAM);
    first["data"]["team"]["states"]["pageInfo"] =
        json!({ "hasNextPage": true, "endCursor": "states-2" });
    let mut second = team_states_fixture(TEAM);
    second["data"]["team"]["states"]["nodes"] =
        json!([{ "id": "state-merged", "name": "Merged", "type": "completed", "position": 6.0 }]);
    Mock::given(method("POST"))
        .and(path(GRAPHQL_PATH))
        .and(body_partial_json(
            json!({ "variables": { "id": TEAM, "after": "states-2" } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(second))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(GRAPHQL_PATH))
        .and(body_partial_json(json!({ "variables": { "id": TEAM } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(first))
        .with_priority(2)
        .expect(1)
        .mount(&server)
        .await;

    let team = client(&server).team_states(TEAM).await.expect("the states");
    assert_eq!(team.states.len(), 7, "both pages: {:?}", team.states);
    assert_eq!(team.states[6].name, "Merged");
}
