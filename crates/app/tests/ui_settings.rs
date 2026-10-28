//! The Settings window (`docs/spec/12-application.md` §2) driven through the
//! real component tree: the title-bar button, every section, Save with its
//! field errors, the Test buttons against the injected fakes, the accounts and
//! the keyring notice.
//!
//! Nothing here touches a network or the user's keyring: the services carry
//! `FakeConnections` and a `MemorySecrets` store (spec 10: tests never read or
//! write the real one).
#![cfg(feature = "test-support")]

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use autosched_app::app_view::OPEN_SETTINGS_ID;
use autosched_app::connections::{Connections, FakeConnections};
use autosched_app::runtime;
use autosched_app::services::Services;
use autosched_app::settings::window::{AccountKind, AccountRef, Status, StatusKey};
use autosched_app::settings::{SETTINGS_WINDOW_ID, SettingsSection, SettingsWindow};
use autosched_app::testing::{open_app, wait_for_ui};
use autosched_app::views::triage::{CONNECT_LINEAR_ID, EMPTY_ID};
use autosched_core::clock::FixedClock;
use autosched_db::secrets::{MemorySecrets, SecretError, SecretResult, Secrets};
use autosched_db::{Settings, repo};
use chrono::{DateTime, TimeZone as _, Utc};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, Entity, TestAppContext};
use sea_orm::DatabaseConnection;

/// How long a test waits for the runtime to finish a write.
const TIMEOUT: Duration = Duration::from_secs(10);

/// A database with the services and the test doubles the window runs on.
struct Fixture {
    services: Services,
    database: DatabaseConnection,
    secrets: Arc<MemorySecrets>,
}

impl Fixture {
    fn new(settings: Settings, connections: Arc<dyn Connections>) -> Self {
        let runtime = runtime::start().expect("a tokio runtime");
        let database = runtime.block_on(autosched_db::testing::memory_db());
        let secrets = Arc::new(MemorySecrets::new());
        let services = autosched_app::testing::services(
            runtime,
            database.clone(),
            Arc::new(FixedClock::new(fixed_now())),
            settings,
            secrets.clone() as Arc<dyn Secrets>,
            connections,
        );
        Self {
            services,
            database,
            secrets,
        }
    }
}

/// A fixed instant, so nothing in these tests depends on the clock.
fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
        .single()
        .expect("a valid instant")
}

/// Run one database task on the app's runtime and wait for its result.
///
/// The tests never start a runtime of their own: each `runtime::start()` lives
/// for the rest of the process, so they go through [`Services::spawn`] exactly
/// as the views do.
fn run<T: Send + 'static>(
    services: &Services,
    work: impl Future<Output = T> + Send + 'static,
) -> T {
    futures::executor::block_on(services.spawn(work)).expect("the task runs to the end")
}

/// Run the test executor and wait, in real time, for `check`.
fn wait_until(cx: &mut TestAppContext, mut check: impl FnMut(&mut TestAppContext) -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if check(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the expected state never arrived"
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Open the Settings window on `section`, in a test window.
fn open_settings(
    cx: &mut TestAppContext,
    services: &Services,
    section: SettingsSection,
) -> (AnyWindowHandle, Entity<SettingsWindow>) {
    cx.executor().allow_parking();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        gpui_kit::open_window(autosched_app::settings::options(), cx, |window, cx| {
            cx.new(|cx| SettingsWindow::new(services.clone(), section, window, cx))
        })
    })
    .expect("open the Settings window")
}

/// Wait until the window has loaded its data.
fn loaded(cx: &mut TestAppContext, handle: AnyWindowHandle, view: &Entity<SettingsWindow>) {
    wait_for_ui(cx, handle, "the settings load", |window, cx| {
        window.render_frame(cx);
        view.read(cx).is_loaded()
    });
}

/// The id of one stored settings field (spec 12 §2's form controls).
fn field_id(path: &'static str) -> ElementId {
    (ElementId::from("settings-field"), path.to_owned()).into()
}

/// The id of one control of an account card.
fn account_field(kind: &str, id: i32, part: &str) -> ElementId {
    (
        ElementId::from("settings-account-field"),
        format!("{kind}.{id}.{part}"),
    )
        .into()
}

/// The id of a section's Test button.
fn test_id(name: &str) -> ElementId {
    (ElementId::from("settings-test"), name.to_owned()).into()
}

/// The id of the "Add" button of an account list.
fn add_id(kind: &str) -> ElementId {
    (ElementId::from("settings-add"), kind.to_owned()).into()
}

/// Click a control and render the frame it changes.
fn click(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<gpui_kit::ElementId>) {
    cx.update_window(handle, |_, window, cx| {
        window.click(id, cx);
        window.render_frame(cx);
    })
    .expect("window update");
}

/// The status of `key`, for a test that waits for or asserts on it.
fn status(
    cx: &mut TestAppContext,
    view: &Entity<SettingsWindow>,
    key: StatusKey,
) -> Option<Status> {
    view.read_with(cx, |view, _| view.status(key).cloned())
}

/// The Linear accounts of the fixture's database.
fn linear_accounts(fixture: &Fixture) -> Vec<autosched_db::row::LinearAccountRow> {
    let database = fixture.database.clone();
    run(&fixture.services, async move {
        repo::accounts::linear(&database)
            .await
            .expect("the accounts load")
    })
}

/// The Everhour accounts of the fixture's database.
fn everhour_accounts(fixture: &Fixture) -> Vec<autosched_db::row::EverhourAccountRow> {
    let database = fixture.database.clone();
    run(&fixture.services, async move {
        repo::accounts::everhour(&database)
            .await
            .expect("the accounts load")
    })
}

/// One Linear account of the fixture's database.
fn linear_account(fixture: &Fixture, id: i32) -> autosched_db::row::LinearAccountRow {
    let database = fixture.database.clone();
    run(&fixture.services, async move {
        repo::accounts::linear_by_id(&database, id)
            .await
            .expect("the account loads")
    })
}

/// The stored JSON of one settings section, if any.
fn stored_section(fixture: &Fixture, section: SettingsSection) -> Option<serde_json::Value> {
    let key = section.stored().expect("a stored section").key();
    let database = fixture.database.clone();
    run(&fixture.services, async move {
        repo::settings::get_raw(&database, key)
            .await
            .expect("the setting loads")
            .map(|raw| serde_json::from_str(&raw).expect("the stored value is JSON"))
    })
}

/// Replace the text of the control `id` with `text` (and save nothing).
fn type_into(cx: &mut TestAppContext, handle: AnyWindowHandle, id: ElementId, text: &str) {
    cx.update_window(handle, |_, window, cx| {
        window.click(id, cx);
        // A form field opens on its stored value: select it before typing over
        // it.
        window.press("ctrl-a", cx);
        window.input(text, cx);
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn every_section_shows_its_form(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Settings::default(), Arc::new(FakeConnections::default()));
    let (handle, view) = open_settings(cx, &fixture.services, SettingsSection::General);
    loaded(cx, handle, &view);

    for section in SettingsSection::ALL {
        click(cx, handle, section.nav_id());
        cx.update_window(handle, |_, window, _| {
            assert!(
                window.try_find(section.body_id()).is_some(),
                "the {} section is not on screen",
                section.label()
            );
            assert_eq!(
                window.try_find(section.save_id()).is_some(),
                section.stored().is_some(),
                "the {} section disagrees about having stored settings",
                section.label()
            );
        })
        .expect("window update");
        assert_eq!(
            view.read_with(cx, |view, _| view.section()),
            section,
            "the window shows another section than the one clicked"
        );
    }
}

#[gpui_kit::test]
async fn a_section_that_does_not_validate_is_not_written(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Settings::default(), Arc::new(FakeConnections::default()));
    let (handle, view) = open_settings(cx, &fixture.services, SettingsSection::General);
    loaded(cx, handle, &view);

    type_into(cx, handle, field_id("general.timezone"), "Mars/Olympus");
    assert_eq!(
        view.read_with(cx, |view, _| view.draft().general.timezone.clone()),
        "Mars/Olympus",
        "the typed value is what the form edits"
    );

    click(cx, handle, SettingsSection::General.save_id());
    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Section(SettingsSection::General)),
            Some(Status::Failed(_))
        )
    });
    assert_eq!(
        stored_section(&fixture, SettingsSection::General),
        None,
        "an invalid section never reaches the database"
    );

    // The same field, a valid value: it is written and applied live.
    type_into(cx, handle, field_id("general.timezone"), "Europe/Paris");
    click(cx, handle, SettingsSection::General.save_id());

    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Section(SettingsSection::General)),
            Some(Status::Done(_))
        )
    });
    assert_eq!(
        fixture.services.settings().general.timezone,
        "Europe/Paris",
        "the running app uses the saved value"
    );
    assert_eq!(
        stored_section(&fixture, SettingsSection::General).expect("the section is stored")["timezone"],
        "Europe/Paris"
    );
}

#[gpui_kit::test]
async fn the_estimation_test_button_calls_the_client(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Settings::default(), Arc::new(FakeConnections::default()));
    let (handle, view) = open_settings(cx, &fixture.services, SettingsSection::Estimation);
    loaded(cx, handle, &view);

    // Paste the key and save: the secret goes to the store, never to the
    // settings table.
    type_into(cx, handle, field_id("estimation.api_key"), "sk-openrouter");
    click(cx, handle, SettingsSection::Estimation.save_id());
    wait_until(cx, |_| {
        fixture.secrets.names() == vec!["openrouter/api_key".to_owned()]
    });
    assert!(
        !stored_section(&fixture, SettingsSection::Estimation)
            .expect("the section is stored")
            .to_string()
            .contains("sk-openrouter"),
        "no secret is in the settings table"
    );

    click(cx, handle, test_id("estimation"));
    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Section(SettingsSection::Estimation)),
            Some(Status::Done(message)) if message.contains("Connected")
        )
    });
}

#[gpui_kit::test]
async fn a_test_button_reports_what_the_client_said(cx: &mut TestAppContext) {
    let fixture = Fixture::new(
        Settings::default(),
        Arc::new(FakeConnections::failing("invalid API key")),
    );
    let (handle, view) = open_settings(cx, &fixture.services, SettingsSection::Estimation);
    loaded(cx, handle, &view);

    type_into(cx, handle, field_id("estimation.api_key"), "sk-wrong");
    click(cx, handle, test_id("estimation"));

    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Section(SettingsSection::Estimation)),
            Some(Status::Failed(message)) if message.contains("invalid API key")
        )
    });
}

#[gpui_kit::test]
async fn a_linear_account_is_added_saved_tested_and_deleted(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Settings::default(), Arc::new(FakeConnections::default()));
    let (handle, view) = open_settings(cx, &fixture.services, SettingsSection::Linear);
    loaded(cx, handle, &view);

    click(cx, handle, add_id("linear"));
    wait_until(cx, |_| !linear_accounts(&fixture).is_empty());
    let account = linear_accounts(&fixture)
        .into_iter()
        .next()
        .expect("the account was added");
    let account_ref = AccountRef {
        kind: AccountKind::Linear,
        id: account.id,
    };

    // The window reloads its list on the runtime, so the card is there a
    // moment after the row is.
    wait_for_ui(cx, handle, "the account card", |window, cx| {
        window.render_frame(cx);
        window
            .try_find(account_button("linear", account.id, "save"))
            .is_some()
    });

    // Name it, paste a key and save: the row and the keyring are written.
    type_into(
        cx,
        handle,
        account_field("linear", account.id, "name"),
        "Work",
    );
    type_into(
        cx,
        handle,
        account_field("linear", account.id, "key"),
        "lin_api_key",
    );
    click(cx, handle, account_button("linear", account.id, "save"));

    wait_until(cx, |_| linear_account(&fixture, account.id).name == "Work");
    wait_until(cx, |_| {
        fixture
            .secrets
            .names()
            .contains(&format!("linear/{}", account.id))
    });

    // Test connection stores what the service reported about itself, and the
    // card shows it (spec 12 §2: the detected workspace and user).
    click(cx, handle, account_button("linear", account.id, "test"));
    wait_until(cx, |_| {
        linear_account(&fixture, account.id).viewer_id.as_deref() == Some("viewer-fake")
    });
    wait_until(cx, |cx| {
        view.read_with(cx, |view, _| {
            view.accounts()
                .draft(account_ref)
                .is_some_and(|draft| draft.detected.as_deref() == Some("Fake Viewer (viewer-fake)"))
        })
    });
    assert_eq!(
        linear_account(&fixture, account.id)
            .workspace_url_key
            .as_deref(),
        Some("fake-workspace"),
        "the detected workspace is stored on the account (spec 13)"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view
            .accounts()
            .draft(account_ref)
            .and_then(|draft| draft.workspace.clone())),
        Some("fake-workspace".to_owned()),
        "the card shows the workspace the connection reported"
    );

    // Delete asks first, then removes the row and its key.
    click(cx, handle, account_button("linear", account.id, "remove"));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("dialog").is_some(),
            "the confirmation is open"
        );
        window.within("dialog").click("ok", cx);
    })
    .expect("window update");

    wait_until(cx, |_| linear_accounts(&fixture).is_empty());
    wait_until(cx, |_| fixture.secrets.names().is_empty());
}

/// The id of one button of an account card.
fn account_button(kind: &str, id: i32, action: &str) -> gpui_kit::ElementId {
    (
        gpui_kit::ElementId::from("settings-account"),
        format!("{action}-{kind}.{id}"),
    )
        .into()
}

#[gpui_kit::test]
async fn an_everhour_account_is_added_and_tested(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Settings::default(), Arc::new(FakeConnections::default()));
    let (handle, view) = open_settings(cx, &fixture.services, SettingsSection::Everhour);
    loaded(cx, handle, &view);

    click(cx, handle, add_id("everhour"));
    wait_until(cx, |_| !everhour_accounts(&fixture).is_empty());
    let account = everhour_accounts(&fixture)
        .into_iter()
        .next()
        .expect("the account was added");
    let account_ref = AccountRef {
        kind: AccountKind::Everhour,
        id: account.id,
    };

    wait_for_ui(cx, handle, "the account card", |window, cx| {
        window.render_frame(cx);
        window
            .try_find(account_button("everhour", account.id, "test"))
            .is_some()
    });

    // The key the user types is what the check runs with (it is not saved
    // yet): the port answers with the fake user.
    type_into(
        cx,
        handle,
        account_field("everhour", account.id, "key"),
        "ev_key",
    );
    click(cx, handle, account_button("everhour", account.id, "test"));
    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Account(account_ref)),
            Some(Status::Done(message)) if message.contains("Fake User")
        )
    });
    assert_eq!(
        run(&fixture.services, {
            let database = fixture.database.clone();
            async move {
                repo::accounts::everhour_by_id(&database, account.id)
                    .await
                    .expect("the account loads")
                    .user_id
            }
        }),
        Some("9001".to_owned()),
        "the detected user is stored on the account (spec 12 §2)"
    );
}

/// A keyring that cannot be used at all: the state of a session without a
/// Secret Service (`docs/spec/12-application.md` §2).
struct NoKeyring;

#[async_trait::async_trait]
impl Secrets for NoKeyring {
    async fn get(&self, _name: &str) -> SecretResult<Option<String>> {
        Err(unavailable())
    }

    async fn set(&self, _name: &str, _value: &str) -> SecretResult<()> {
        Err(unavailable())
    }

    async fn delete(&self, _name: &str) -> SecretResult<()> {
        Err(unavailable())
    }

    async fn check(&self) -> SecretResult<()> {
        Err(unavailable())
    }
}

/// What a session without a Secret Service reports.
fn unavailable() -> SecretError {
    SecretError::Unavailable("no Secret Service on this bus".to_owned())
}

#[gpui_kit::test]
async fn an_unusable_keyring_is_reported_instead_of_crashing(cx: &mut TestAppContext) {
    let runtime = runtime::start().expect("a tokio runtime");
    let database = runtime.block_on(autosched_db::testing::memory_db());
    let services = autosched_app::testing::services(
        runtime,
        database,
        Arc::new(FixedClock::new(fixed_now())),
        Settings::default(),
        Arc::new(NoKeyring),
        Arc::new(FakeConnections::default()),
    );

    let (handle, view) = open_settings(cx, &services, SettingsSection::Linear);
    loaded(cx, handle, &view);

    let keyring = view.read_with(cx, |view, _| view.keyring());
    let error = keyring.expect_err("the window says the keyring cannot be used");
    assert!(
        error.contains("Secret Service"),
        "the message names the cause"
    );

    // And it still renders its form: a notice, not a crash.
    cx.update_window(handle, |_, window, _| {
        assert!(window.try_find(add_id("linear")).is_some());
    })
    .expect("window update");
}

#[gpui_kit::test]
async fn the_first_start_opens_settings_on_linear(cx: &mut TestAppContext) {
    // An empty database: no account and no cached issue.
    let fixture = Fixture::new(Settings::default(), Arc::new(FakeConnections::default()));
    let (_app, _) = open_app(fixture.services.clone(), cx);

    wait_until(cx, |cx| !settings_windows(cx).is_empty());
    let settings = settings_windows(cx)
        .into_iter()
        .next()
        .expect("the Settings window is open");
    wait_for_ui(cx, settings, "the Linear section", |window, cx| {
        window.render_frame(cx);
        window.try_find(SettingsSection::Linear.body_id()).is_some()
    });
}

#[gpui_kit::test]
async fn adding_an_account_ends_the_first_start_empty_state(cx: &mut TestAppContext) {
    // An empty database: the app opens Settings, and Triage says to connect
    // Linear.
    let fixture = Fixture::new(Settings::default(), Arc::new(FakeConnections::default()));
    let (handle, _) = open_app(fixture.services.clone(), cx);
    wait_until(cx, |cx| !settings_windows(cx).is_empty());
    let settings = settings_windows(cx)[0];
    wait_for_ui(cx, settings, "the Linear section", |window, cx| {
        window.render_frame(cx);
        window.try_find(SettingsSection::Linear.body_id()).is_some()
    });
    wait_for_ui(cx, handle, "the triage empty state", |window, cx| {
        window.render_frame(cx);
        window.try_find(CONNECT_LINEAR_ID).is_some()
    });

    click(cx, settings, add_id("linear"));
    wait_until(cx, |_| !linear_accounts(&fixture).is_empty());

    // The pages hear that the account list changed: triage is no longer a
    // database without an account.
    wait_for_ui(
        cx,
        handle,
        "triage without the connect prompt",
        |window, cx| {
            window.render_frame(cx);
            window.try_find(CONNECT_LINEAR_ID).is_none() && window.try_find(EMPTY_ID).is_some()
        },
    );
}

#[gpui_kit::test]
async fn the_triage_empty_state_opens_settings_on_linear(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Settings::default(), Arc::new(FakeConnections::default()));
    // A cached issue of somebody else keeps this from being a first start, so
    // what opens the Settings window is the page's empty-state button.
    let issue = issue_of_somebody_else();
    let database = fixture.database.clone();
    run(&fixture.services, async move {
        repo::issues::upsert(&database, &issue)
            .await
            .expect("the issue is cached")
    });

    let (handle, _) = open_app(fixture.services.clone(), cx);
    wait_for_ui(cx, handle, "the triage empty state", |window, cx| {
        window.render_frame(cx);
        window.try_find(EMPTY_ID).is_some()
    });
    assert!(
        settings_windows(cx).is_empty(),
        "a database with a cached issue is not a first start"
    );

    click(cx, handle, CONNECT_LINEAR_ID);
    wait_until(cx, |cx| !settings_windows(cx).is_empty());
    let settings = settings_windows(cx)[0];
    wait_for_ui(cx, settings, "the Linear section", |window, cx| {
        window.render_frame(cx);
        window.try_find(SettingsSection::Linear.body_id()).is_some()
    });
}

#[gpui_kit::test]
async fn the_title_bar_button_opens_and_reuses_the_settings_window(cx: &mut TestAppContext) {
    let services = autosched_app::testing::demo_services();
    let (handle, _) = open_app(services, cx);
    wait_for_ui(cx, handle, "the shell", |window, cx| {
        window.render_frame(cx);
        window.try_find("app-view").is_some()
    });

    click(cx, handle, OPEN_SETTINGS_ID);
    wait_until(cx, |cx| settings_windows(cx).len() == 1);
    let first = settings_windows(cx)[0];

    // The button reuses the window instead of piling up copies.
    click(cx, handle, OPEN_SETTINGS_ID);
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .expect("window update");
    assert_eq!(settings_windows(cx), vec![first]);
}

/// An issue of somebody else: cached, not mine, so triage is empty.
fn issue_of_somebody_else() -> autosched_db::row::IssueRow {
    let at = fixed_now();
    autosched_db::row::IssueRow {
        id: "issue-1".to_owned(),
        identifier: "KFF-1".to_owned(),
        title: "Not mine".to_owned(),
        description: None,
        url: "https://linear.app/acme/issue/KFF-1".to_owned(),
        team_key: "KFF".to_owned(),
        project_name: None,
        state_name: "Todo".to_owned(),
        state_id: None,
        state_type: "unstarted".to_owned(),
        priority: 3,
        linear_estimate: None,
        due_date: None,
        labels_json: "[]".to_owned(),
        parent_id: None,
        sort_order: 1.0,
        sub_issue_sort_order: None,
        creator_id: Some("user-other".to_owned()),
        assignee_id: Some("user-other".to_owned()),
        created_at: at,
        updated_at: at,
        started_at: None,
        completed_at: None,
        canceled_at: None,
        archived_at: None,
        is_mine: false,
        account_id: None,
        raw_json: "{}".to_owned(),
        synced_at: at,
    }
}

/// Every open window that shows the Settings window.
fn settings_windows(cx: &mut TestAppContext) -> Vec<AnyWindowHandle> {
    let handles = cx.update(|cx| cx.windows());
    let mut settings = Vec::new();
    for handle in handles {
        let shows = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.try_find(SETTINGS_WINDOW_ID).is_some()
            })
            .unwrap_or(false);
        if shows {
            settings.push(handle);
        }
    }
    settings
}
