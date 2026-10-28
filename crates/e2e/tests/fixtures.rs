//! The fixtures of the harness, driven by the **real** client code
//! (`docs/spec/10-e2e.md`).
//!
//! Each fake is checked the way a scenario uses it: the real `LinearClient`
//! syncs from `FakeLinear`, the real extractor and embedder of
//! `autosched-estimate` ask `FakeLlm`, the real `EverhourClient` asks
//! `FakeEverhour`, and the real `object_store` client talks to the SeaweedFS
//! gateway. A fake that drifts from the API it stands for fails here, long
//! before a scenario fails in the UI.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use anyhow::Result;
use autosched_app::demo;
use autosched_db::repo;
use autosched_db::row::IssueRow;
use autosched_e2e::fake::everhour::FakeEverhour;
use autosched_e2e::fake::linear::FakeLinear;
use autosched_e2e::fake::llm::FakeLlm;
use autosched_e2e::prereq;
use autosched_e2e::seaweed::Seaweed;
use autosched_estimate::{
    AspectExtractor as _, Embedder as _, IssueContent, OpenRouterClient, OpenRouterEmbedder,
    OpenRouterExtractor, SizeHint, Uncertainty,
};
use autosched_everhour::EverhourClient;
use autosched_linear::{LinearClient, SyncMode, sync};
use chrono::NaiveDate;
use futures::StreamExt as _;
use object_store::aws::AmazonS3Builder;
use object_store::{ObjectStore as _, ObjectStoreExt as _};

/// A runtime for the client code under test (the fixtures own their own).
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .expect("the test runtime")
}

/// A fresh, migrated in-memory database.
fn memory_db(runtime: &tokio::runtime::Runtime) -> sea_orm::DatabaseConnection {
    runtime.block_on(autosched_db::testing::memory_db())
}

#[test]
fn fake_linear_serves_the_demo_workspace_to_the_real_sync() -> Result<()> {
    let runtime = runtime();
    let fake = FakeLinear::start()?;
    let db = memory_db(&runtime);
    let account = runtime.block_on(repo::accounts::create_linear(
        &db,
        "Demo workspace",
        &fake.base_url(),
        demo::now(),
    ))?;
    let client = LinearClient::new(fake.base_url(), "test-key")?;

    let report = runtime.block_on(sync(&db, &client, account.id, SyncMode::Full, demo::now()))?;

    // The viewer is the demo workspace's, which is what the Settings window
    // shows as the account's detected user and workspace.
    assert_eq!(report.viewer, demo::viewer());
    assert_eq!(
        runtime
            .block_on(repo::accounts::linear_by_id(&db, account.id))?
            .viewer_id,
        Some(demo::USER.to_owned())
    );

    // The sync wrote the demo workspace: same issues, same relations, same
    // fields. Anything else would mean the fixture and the dataset disagree.
    let synced = runtime.block_on(repo::issues::list(&db))?;
    let seeded = seeded_workspace(&runtime)?;
    assert_eq!(synced.len(), seeded.len());
    assert_eq!(synced.len(), demo::workspace().len());
    for (found, expected) in synced.iter().zip(seeded.iter()) {
        assert_same_issue(found, expected);
    }
    // Relations are listed from both sides of the `blocks` edge, so the
    // cached rows are the demo's two and no more.
    assert_eq!(
        runtime.block_on(repo::relations::list(&db))?.len(),
        demo::blockers().len()
    );
    assert!(report.relations > 0);

    // The closure of the "mine" filter: the demo's non-mine context issues are
    // fetched by id, and they are in the cache too.
    let identifiers: Vec<&str> = synced.iter().map(|row| row.identifier.as_str()).collect();
    assert!(identifiers.contains(&"LOG-10"), "{identifiers:?}");
    assert!(identifiers.contains(&"KFF-305"), "{identifiers:?}");
    Ok(())
}

#[test]
fn fake_linear_pages_every_connection_and_records_unknown_identifiers() -> Result<()> {
    let runtime = runtime();
    // One page of seven nodes: the client has to follow the cursors of the
    // top-level connection, of the nested ones and of the closure lookups.
    let fake = FakeLinear::with_page_size(7)?;
    let db = memory_db(&runtime);
    let account = runtime.block_on(repo::accounts::create_linear(
        &db,
        "Paged",
        &fake.base_url(),
        demo::now(),
    ))?;
    let client = LinearClient::new(fake.base_url(), "test-key")?;

    let report = runtime.block_on(sync(&db, &client, account.id, SyncMode::Full, demo::now()))?;

    assert_eq!(report.issues, demo::workspace().len());
    assert_eq!(
        runtime.block_on(repo::issues::list(&db))?.len(),
        demo::workspace().len()
    );
    // Four children of KFF-300 do not fit in a page of seven together with the
    // rest of its fragment, and the nested follow-up query is what completes
    // them.
    let children = runtime
        .block_on(repo::issues::list(&db))?
        .into_iter()
        .filter(|row| row.parent_id.as_deref() == Some(demo::issue_id("KFF-300").as_str()))
        .count();
    assert_eq!(children, 4, "the nested page was not followed");

    // A batch of one known and one unknown identifier, which is how the
    // historical backfill works: the unknown one is recorded, not an error
    // (spec 02 §5).
    let fetched = runtime.block_on(autosched_linear::fetch_by_identifiers(
        &db,
        &client,
        account.id,
        &["KFF-310".to_owned(), "KFF-9999".to_owned()],
        demo::now(),
    ))?;
    assert_eq!(fetched.issues, 1, "KFF-310 is in the demo workspace");
    assert_eq!(fetched.unknown, vec!["KFF-9999".to_owned()]);
    assert_eq!(
        runtime.block_on(repo::issues::get_by_identifier(&db, "KFF-9999"))?,
        None
    );
    Ok(())
}

/// The one write of the app, through the real client: the fake caches the
/// workflow states of its teams and answers an `issueUpdate` with the issue in
/// its new state (`docs/spec/02-linear-sync.md` §Mutations).
#[test]
fn fake_linear_moves_an_issue_to_another_state() -> Result<()> {
    let runtime = runtime();
    let fake = FakeLinear::start()?;
    let db = memory_db(&runtime);
    let account = runtime.block_on(repo::accounts::create_linear(
        &db,
        "Demo workspace",
        &fake.base_url(),
        demo::now(),
    ))?;
    let client = LinearClient::new(fake.base_url(), "test-key")?;
    runtime.block_on(sync(&db, &client, account.id, SyncMode::Full, demo::now()))?;

    // The sync cached the states of the workspace's teams.
    let states = runtime.block_on(autosched_linear::team_states(&db, account.id))?;
    assert!(!states.is_empty(), "no team's states were cached");
    let issue_id = demo::issue_id("GAZ-110");
    let team = states
        .iter()
        .find(|team| team.key == "GAZ")
        .expect("the fake workspace has a GAZ team");
    let done = team
        .states
        .iter()
        .find(|state| state.state_type == "completed")
        .expect("the fake team has a completed state")
        .clone();

    let row = runtime.block_on(autosched_linear::set_issue_state(
        &db,
        &client,
        account.id,
        &issue_id,
        &done.id,
        demo::now(),
    ))?;

    assert_eq!(row.state_id.as_deref(), Some(done.id.as_str()));
    assert_eq!(row.state_name, done.name);
    assert_eq!(row.state_type, "completed");
    let cached = runtime
        .block_on(repo::issues::get(&db, &issue_id))?
        .expect("the ticket is cached");
    assert_eq!(cached.state_name, done.name, "the cache follows the write");
    Ok(())
}

#[test]
fn fake_linear_answers_the_test_connection_query() -> Result<()> {
    let runtime = runtime();
    let fake = FakeLinear::start()?;
    let client = LinearClient::new(fake.base_url(), "test-key")?;

    let viewer = runtime.block_on(client.viewer())?;

    assert_eq!(viewer.name, demo::viewer().name);
    assert_eq!(viewer.organization.url_key, demo::WORKSPACE_URL_KEY);
    Ok(())
}

#[test]
fn fake_llm_answers_the_real_extractor_and_embedder() -> Result<()> {
    let runtime = runtime();
    let fake = FakeLlm::start()?;
    let client = OpenRouterClient::new(fake.base_url(), "test-key")?;

    // The default reply is the aspect contract of spec 06 §1: the estimation
    // job of a scenario runs without a script.
    let extractor = OpenRouterExtractor::new(client.clone(), "fake/chat");
    let content = IssueContent {
        issue_id: demo::issue_id("KFF-310"),
        identifier: "KFF-310".to_owned(),
        title: "L'export CSV sort un fichier vide".to_owned(),
        description: Some("Aucune donnée quand aucun filtre n'est appliqué.".to_owned()),
        labels: Vec::new(),
        team_key: "KFF".to_owned(),
        project_name: None,
        parent_title: None,
        children_titles: Vec::new(),
        linear_estimate: None,
    };
    let aspects = runtime.block_on(extractor.extract(&content))?;
    assert_eq!(aspects.size_hint, SizeHint::M);
    assert_eq!(aspects.uncertainty, Uncertainty::Medium);
    assert!(aspects.outcome.contains("delivered"));

    // Scripted replies are used in order: how a scenario drives multi-turn
    // conversations (E2E-1 lets OpenCode make a tool call).
    fake.push_reply(r#"{"outcome":"scripted","work_type":"feature — x","technical_scope":"y","complexity":"z","domain":"d","size_hint":"S","uncertainty":"low"}"#);
    let aspects = runtime.block_on(extractor.extract(&content))?;
    assert_eq!(aspects.outcome, "scripted");

    // Embeddings are deterministic per text and counted, with the index the
    // API promises.
    let embedder = OpenRouterEmbedder::new(client, "fake/embed");
    let inputs = vec!["one".to_owned(), "two".to_owned()];
    let vectors = runtime.block_on(embedder.embed(&inputs))?;
    assert_eq!(vectors.len(), 2);
    assert_eq!(vectors[0].len(), autosched_e2e::fake::llm::EMBEDDING_DIM);
    assert_ne!(vectors[0], vectors[1]);
    let again = runtime.block_on(embedder.embed(&inputs[..1]))?;
    assert_eq!(
        again[0], vectors[0],
        "the same text embeds to the same vector"
    );
    assert_eq!(
        fake.embedded_inputs(),
        vec!["one".to_owned(), "two".to_owned(), "one".to_owned()]
    );

    // The chat requests are recorded, so a scenario can assert on the prompt.
    let prompts = fake.messages().join("\n");
    assert!(prompts.contains("KFF-310"), "prompt was {prompts}");
    assert!(fake.chats().iter().all(|chat| chat["model"] == "fake/chat"));
    Ok(())
}

#[test]
fn fake_everhour_serves_records_and_checks_the_api_key() -> Result<()> {
    let runtime = runtime();
    let fake = FakeEverhour::start()?;
    let client = EverhourClient::new(fake.base_url(), fake.api_key())?;

    let user = runtime.block_on(client.user())?;
    assert_eq!((user.id.as_str(), user.name.as_str()), ("42", "Rémy"));
    assert_eq!(fake.user(), ("42".to_owned(), "Rémy".to_owned()));

    // A wrong key is refused: a scenario proves the app sends the key it read
    // from the keyring.
    let wrong = EverhourClient::new(fake.base_url(), "not-the-key")?;
    let error = runtime.block_on(wrong.user()).unwrap_err();
    assert!(format!("{error}").contains("401"), "error was {error}");

    // The days an account already holds are what makes an export skip them.
    let task = fake.add_linear_task("KFF-310", "KFF-310 L'export CSV sort un fichier vide");
    assert!(task.starts_with("li:"));
    let filled = NaiveDate::from_ymd_opt(2026, 10, 20).unwrap();
    fake.fill(filled, task.clone(), 5400);
    assert_eq!(fake.times().len(), 1);
    assert_eq!(fake.times()[0].seconds, 5400);

    // The other endpoints of spec 11 §2 answer over HTTP: the range query, the
    // task lookup and its search fallback.
    let records = get_json(
        &runtime,
        &format!(
            "{}/users/42/time?from=2026-10-20&to=2026-10-26",
            fake.base_url()
        ),
        &fake.api_key(),
    )?;
    assert_eq!(records.as_array().unwrap().len(), 1);
    assert_eq!(records[0]["time"], 5400);
    let empty = get_json(
        &runtime,
        &format!(
            "{}/users/42/time?from=2026-10-01&to=2026-10-05",
            fake.base_url()
        ),
        &fake.api_key(),
    )?;
    assert_eq!(empty.as_array().unwrap().len(), 0);

    let found = get_json(
        &runtime,
        &format!("{}/tasks/{task}", fake.base_url()),
        &fake.api_key(),
    )?;
    assert_eq!(found["number"], "KFF-310");
    let search = get_json(
        &runtime,
        &format!(
            "{}/tasks/search?query=KFF-310&searchInClosed=true",
            fake.base_url()
        ),
        &fake.api_key(),
    )?;
    assert_eq!(search.as_array().unwrap().len(), 1);

    // `POST /time` in the shape of the spec, and its state is what a scenario
    // asserts on after an export.
    let body = serde_json::json!({
        "task": task,
        "date": "2026-10-21",
        "time": 6300,
        "user": 42,
        "comment": "autosched: KFF-310",
    });
    let created = post_json(
        &runtime,
        &format!("{}/time", fake.base_url()),
        &fake.api_key(),
        &body,
    )?;
    assert_eq!(created["time"], 6300);
    assert_eq!(fake.posts(), vec![body]);
    assert_eq!(fake.times().len(), 2);
    // Every call above went over HTTP: the fixture is a server, not a stub.
    assert!(
        fake.requests() >= 7,
        "the fake answered {} calls",
        fake.requests()
    );
    Ok(())
}

#[test]
fn seaweed_serves_a_real_s3_bucket() -> Result<()> {
    prereq::require(&prereq::docker())?;
    let runtime = runtime();
    let dir = prereq::artifacts_root().join("fixtures-seaweed");
    let gateway = Seaweed::start(&dir, "fixtures")?;

    let store = AmazonS3Builder::new()
        .with_endpoint(gateway.endpoint())
        .with_bucket_name(gateway.bucket())
        .with_access_key_id(gateway.access_key())
        .with_secret_access_key(gateway.secret_key())
        .with_region("us-east-1")
        .with_allow_http(true)
        .build()?;

    // A real put, list and get through the real S3 API, which is what the
    // replication of spec 07 needs.
    let path = object_store::path::Path::from("prefix/probe.txt");
    let (listed, read) = runtime.block_on(async {
        store
            .put(&path, object_store::PutPayload::from_static(b"autosched"))
            .await?;
        let listed: Vec<_> = store.list(None).collect().await;
        let read = store.get(&path).await?.bytes().await?;
        Ok::<_, object_store::Error>((listed, read))
    })?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].as_ref().unwrap().location, path);
    assert_eq!(read.as_ref(), b"autosched");

    let container = gateway.container().to_owned();
    drop(gateway);
    // The container is gone after the fixture's Drop: nothing of the scenario
    // stays on the machine.
    let out = std::process::Command::new("docker")
        .args([
            "ps",
            "-a",
            "--filter",
            &format!("name={container}"),
            "--format",
            "{{.Names}}",
        ])
        .output()?;
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "");
    Ok(())
}

/// A `GET` of the fake APIs, with the account's key header.
fn get_json(runtime: &tokio::runtime::Runtime, url: &str, key: &str) -> Result<serde_json::Value> {
    let answer = runtime.block_on(async {
        reqwest::Client::new()
            .get(url)
            .header("X-Api-Key", key)
            .send()
            .await?
            .error_for_status()?
            .json::<serde_json::Value>()
            .await
    })?;
    Ok(answer)
}

/// A `POST` of the fake APIs, with the account's key header.
fn post_json(
    runtime: &tokio::runtime::Runtime,
    url: &str,
    key: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let answer = runtime.block_on(async {
        reqwest::Client::new()
            .post(url)
            .header("X-Api-Key", key)
            .json(body)
            .send()
            .await?
            .error_for_status()?
            .json::<serde_json::Value>()
            .await
    })?;
    Ok(answer)
}

/// The demo workspace as `--demo` seeds it, for a field-by-field comparison
/// with what a sync of `FakeLinear` wrote.
fn seeded_workspace(runtime: &tokio::runtime::Runtime) -> Result<Vec<IssueRow>> {
    let db = memory_db(runtime);
    runtime.block_on(demo::seed(&db, demo::DEFAULT_SEED))?;
    Ok(runtime.block_on(repo::issues::list(&db))?)
}

/// Assert two rows describe the same issue.
///
/// The two columns that differ by design are the ones a sync fills from the
/// wire (`raw_json`) and its own timestamp (`synced_at`).
fn assert_same_issue(found: &IssueRow, expected: &IssueRow) {
    assert_eq!(found.id, expected.id);
    assert_eq!(found.identifier, expected.identifier);
    assert_eq!(found.title, expected.title);
    assert_eq!(found.description, expected.description);
    assert_eq!(found.url, expected.url);
    assert_eq!(found.team_key, expected.team_key);
    assert_eq!(found.state_name, expected.state_name);
    assert_eq!(found.state_type, expected.state_type);
    assert_eq!(found.priority, expected.priority);
    assert_eq!(found.due_date, expected.due_date);
    assert_eq!(found.labels_json, expected.labels_json);
    assert_eq!(found.parent_id, expected.parent_id);
    assert_eq!(found.creator_id, expected.creator_id);
    assert_eq!(found.assignee_id, expected.assignee_id);
    assert_eq!(found.created_at, expected.created_at);
    assert_eq!(found.updated_at, expected.updated_at);
    assert_eq!(found.is_mine, expected.is_mine);
    // The sync writes the node it received; the demo seed writes a placeholder.
    assert_ne!(found.raw_json, "{}");
}
