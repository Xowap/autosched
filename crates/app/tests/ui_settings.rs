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
use autosched_app::jobs::{FakeBackup, FakeJobClients, JobClients};
use autosched_app::machines::{FAKE_HOME, FakeMachines, FakeShell, Machine};
use autosched_app::runtime;
use autosched_app::services::Services;
use autosched_app::settings::window::{
    AccountKind, AccountRef, BACKUP_NOW_ID, CALL_PLAN_ID, DEMO_NOTE_ID, FORM_ID, IMPORT_HISTORY_ID,
    INSTALL_PLUGIN_ID, LAST_IMPORT_ID, OPEN_DATA_FOLDER_ID, PLUGIN_STATE_ID, RESTORE_ID, Status,
    StatusKey, TRAIN_ON_HISTORY_ID, install_plugin_id, plugin_state_id, remote_error_id,
};
use autosched_app::settings::{SETTINGS_WINDOW_ID, SettingsSection, SettingsWindow};
use autosched_app::testing::{open_app, wait_for_ui};
use autosched_app::views::triage::{CONNECT_LINEAR_ID, EMPTY_ID};
use autosched_core::clock::{Clock, FixedClock};
use autosched_db::secrets::{MemorySecrets, SecretError, SecretResult, Secrets};
use autosched_db::settings::RemoteMachine;
use autosched_db::{Settings, repo};
use chrono::{DateTime, TimeZone as _, Utc};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, Entity, TestAppContext, px};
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
/// The queries go through [`Services::spawn`] rather than through a runtime of
/// their own: each `runtime::start()` lives for the rest of the process, so
/// only the fixtures that build a database start one.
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
    open_settings_at(cx, services, section, (960., 680.))
}

/// Open the Settings window `width` × `height` on `section`.
///
/// The sections that carry remote machines, the plugin row and the history
/// actions are taller than the default window, and the form scrolls: a test
/// that clicks those actions opens a window that holds them.
fn open_settings_at(
    cx: &mut TestAppContext,
    services: &Services,
    section: SettingsSection,
    (width, height): (f32, f32),
) -> (AnyWindowHandle, Entity<SettingsWindow>) {
    cx.executor().allow_parking();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        gpui_kit::open_window(
            autosched_app::settings::options_at((width, height)),
            cx,
            |window, cx| cx.new(|cx| SettingsWindow::new(services.clone(), section, window, cx)),
        )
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

/// Scroll the Settings form by `by` pixels: the production window is 960×680
/// and a section's form is taller than it, so a control at the end of a
/// section is reached the way a user reaches it — by scrolling.
fn scroll_form(cx: &mut TestAppContext, handle: AnyWindowHandle, by: gpui_kit::Pixels) {
    cx.update_window(handle, |_, window, cx| {
        window.scroll(
            FORM_ID,
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.), by)),
            cx,
        );
        window.render_frame(cx);
    })
    .expect("window update");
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

/// The stored JSON of one settings section of the fixture's database, if any.
fn stored_section(fixture: &Fixture, section: SettingsSection) -> Option<serde_json::Value> {
    stored_section_of(&fixture.services, &fixture.database, section)
}

/// The stored JSON of one settings section of a database, if any.
fn stored_section_of(
    services: &Services,
    database: &DatabaseConnection,
    section: SettingsSection,
) -> Option<serde_json::Value> {
    let key = section.stored().expect("a stored section").key();
    let database = database.clone();
    run(services, async move {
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
async fn the_about_section_only_offers_the_folder_of_a_database_that_is_a_file(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(Settings::default(), Arc::new(FakeConnections::default()));
    let (handle, view) = open_settings(cx, &fixture.services, SettingsSection::About);
    loaded(cx, handle, &view);

    // The fixture's database lives in memory: it names itself, sizes itself as
    // "not a file", and there is no folder to open — so the window does not
    // draw a control that could only fail (AGENTS.md, "No fake UI").
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(OPEN_DATA_FOLDER_ID).is_none(),
            "an in-memory database offers to open a folder it does not have"
        );
    })
    .expect("window update");
    let facts = view.read_with(cx, |view, _| view.about().cloned());
    let facts = facts.expect("the About facts are loaded");
    assert_eq!(facts.path, None, "the fixture's database is in memory");

    // A database in a file does have one: the action is the same control, and
    // the run that opens it is the one the window reports.
    let directory = tempfile::TempDir::new().expect("a temporary directory");
    let path = directory.path().join("autosched.db");
    let (handle, view) = open_file_settings(cx, &path);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(OPEN_DATA_FOLDER_ID).is_some(),
            "a database in a file offers to open its folder"
        );
    })
    .expect("window update");
    assert_eq!(
        view.read_with(cx, |view, _| view.about().cloned())
            .expect("the About facts are loaded")
            .path
            .as_deref(),
        Some(path.as_path())
    );
}

/// Open the Settings window on About, over a database at `path`.
fn open_file_settings(
    cx: &mut TestAppContext,
    path: &std::path::Path,
) -> (AnyWindowHandle, Entity<SettingsWindow>) {
    let runtime = runtime::start().expect("a tokio runtime");
    let database = runtime
        .block_on(autosched_db::connect(path))
        .expect("the database opens");
    let clock = Arc::new(FixedClock::new(fixed_now()));
    let clients = Arc::new(FakeJobClients::new(
        // Nothing answers there: no test reaches a real service.
        "http://127.0.0.1:9/graphql",
        Arc::new(FakeBackup::new(
            path.to_path_buf(),
            Arc::clone(&clock) as Arc<dyn Clock>,
        )),
    ));
    let services = autosched_app::testing::file_services(
        runtime,
        database,
        path.to_path_buf(),
        clock,
        Settings::default(),
        Arc::new(MemorySecrets::new()) as Arc<dyn Secrets>,
        clients,
    );
    let (handle, view) = open_settings(cx, &services, SettingsSection::About);
    loaded(cx, handle, &view);
    (handle, view)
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

    // The section's buttons come back when the write landed: a Test started
    // under a running Save would test the key the form had before the write.
    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Section(SettingsSection::Estimation)),
            Some(Status::Done(_))
        )
    });

    // The Test connection button sits at the end of the section's form, below
    // the fold of the production window: a user scrolls to it.
    scroll_form(cx, handle, px(-200.));
    click(cx, handle, test_id("estimation"));
    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Section(SettingsSection::Estimation)),
            Some(Status::Done(message)) if message.contains("Connected")
        )
    });
}

#[gpui_kit::test]
async fn a_demo_offers_no_restore_and_no_machine_action(cx: &mut TestAppContext) {
    // The demo's own settings: the backup is configured (so the Backup actions
    // would be drawn at all), and the jobs reach the test's fakes.
    let mut settings = Settings::default();
    settings.backup.enabled = true;
    settings.backup.bucket = "autosched-demo".to_owned();
    let clients: Arc<dyn JobClients> = Arc::new(FakeJobClients::new(
        "http://127.0.0.1:9/graphql",
        Arc::new(FakeBackup::new(
            std::path::PathBuf::from("/nonexistent/autosched.db"),
            Arc::new(FixedClock::new(fixed_now())),
        )),
    ));
    let services = demo_services(settings, clients, Arc::new(FakeConnections::default()));

    // **Restore…** is not drawn: a demo's database is a throwaway file the
    // process never reopens (it seeds a fresh one), so the action could only
    // quit the app (spec 09 §Demo dataset — `--demo` once did exactly that).
    let (handle, view) = open_settings(cx, &services, SettingsSection::Backup);
    loaded(cx, handle, &view);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(BACKUP_NOW_ID).is_some(),
            "a configured demo backup still offers Back up now"
        );
        assert!(
            window.try_find(RESTORE_ID).is_none(),
            "a demo offers a restore that cannot reopen its database"
        );
    })
    .expect("window update");

    // The Work reports section's machine groups are not drawn either — the
    // plugin row, the history actions and the remotes all ask a machine — and
    // the section says why instead (AGENTS.md, "No fake UI").
    click(cx, handle, SettingsSection::WorkReports.nav_id());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(DEMO_NOTE_ID).is_some(),
            "the demo does not say why it holds no machine actions"
        );
        for id in [PLUGIN_STATE_ID, INSTALL_PLUGIN_ID, IMPORT_HISTORY_ID] {
            assert!(
                window.try_find(id).is_none(),
                "{id} is drawn in a demo, where it can only fail"
            );
        }
    })
    .expect("window update");
}

/// The services of a **demo** process (`--demo`, spec 09 §Demo dataset): the
/// binary's own composition — a `Process::demo` — with the test's fakes, so a
/// test drives the demo's rules without a network, a keyring or a shell.
fn demo_services(
    settings: Settings,
    clients: Arc<dyn JobClients>,
    connections: Arc<dyn Connections>,
) -> Services {
    let runtime = runtime::start().expect("a tokio runtime");
    let database = runtime.block_on(autosched_db::testing::memory_db());
    let process = autosched_app::services::Process::with_jobs(
        None,
        std::env::temp_dir(),
        std::env::temp_dir().join("autosched-tests-demo"),
        std::env::temp_dir().join("autosched-tests-demo/config"),
        clients,
        Arc::new(autosched_app::jobs::ManualTimer::new()),
    )
    .as_demo();
    Services::new(
        runtime,
        database,
        Arc::new(FixedClock::new(fixed_now())),
        settings,
        Arc::new(MemorySecrets::new()) as Arc<dyn Secrets>,
        connections,
        process,
    )
}

#[gpui_kit::test]
async fn a_running_action_disables_its_buttons_until_it_answers(cx: &mut TestAppContext) {
    // A check that takes its time, so the window is observed while it runs.
    let connections = Arc::new(FakeConnections::default().with_delay(Duration::from_millis(400)));
    let fixture = Fixture::new(Settings::default(), connections);
    let (handle, view) = open_settings(cx, &fixture.services, SettingsSection::Backup);
    loaded(cx, handle, &view);

    let save = SettingsSection::Backup.save_id();
    let test = test_id("backup");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_ne!(window.find(test.clone()).disabled(), Some(true));
    })
    .expect("window update");

    click(cx, handle, test.clone());

    // While it runs, the section's own actions refuse a second press — a Test
    // that started a second request would answer twice, and the last answer
    // would be about a state the user has already left (spec 12 §2).
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find(test.clone()).disabled(),
            Some(true),
            "the Test button is still live while its check runs"
        );
        assert_eq!(
            window.find(save.clone()).disabled(),
            Some(true),
            "the Save button is still live while the check runs"
        );
    })
    .expect("window update");

    // …and the buttons come back once it answered.
    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Section(SettingsSection::Backup)),
            Some(Status::Done(_)) | Some(Status::Failed(_))
        )
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_ne!(
            window.find(test.clone()).disabled(),
            Some(true),
            "the Test button never came back"
        );
        assert_ne!(
            window.find(save.clone()).disabled(),
            Some(true),
            "the Save button never came back"
        );
    })
    .expect("window update");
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
    scroll_form(cx, handle, px(-200.));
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
    // The card's buttons come back when the write landed: a Test started under
    // a running Save would test the key the row had *before* the write.
    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Account(account_ref)),
            Some(Status::Done(_))
        )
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

// ----- the work-report actions and the training (spec 05 §3, §4; 06 §7) ----

/// A fixture whose work-report actions run on fake machines the test can read.
///
/// The plugin install and the history import run through the `JobRunner`, on
/// the machines the `JobClients` port hands out: this fixture keeps the fakes,
/// so a test can assert both what the window shows and what reached the
/// machine.
struct MachinesFixture {
    services: Services,
    machines: Arc<FakeMachines>,
    database: DatabaseConnection,
}

impl MachinesFixture {
    fn new(mut settings: Settings) -> Self {
        let runtime = runtime::start().expect("a tokio runtime");
        let database = runtime.block_on(autosched_db::testing::memory_db());
        let clock = Arc::new(FixedClock::new(fixed_now()));
        let clients = Arc::new(FakeJobClients::new(
            // A Linear endpoint that answers nothing: no test reaches a real
            // service, and no job runs unless a test asks for it.
            "http://127.0.0.1:9/graphql",
            Arc::new(FakeBackup::new(
                std::path::PathBuf::from("/nonexistent/autosched.db"),
                Arc::clone(&clock) as Arc<dyn autosched_core::clock::Clock>,
            )),
        ));
        let machines = clients.machines();
        // Install plugin writes the credentials of spec 05 §3a, so the fixture
        // is configured like a user who set the bucket and the backup key.
        settings.backup.bucket = "autosched-test".to_owned();
        let secrets = Arc::new(MemorySecrets::new());
        for (name, value) in [
            (autosched_db::settings::secret::OPENROUTER, "test-key"),
            (
                autosched_db::settings::secret::BACKUP_ACCESS_KEY,
                "backup-key-id",
            ),
            (
                autosched_db::settings::secret::BACKUP_SECRET_KEY,
                "backup-secret-key",
            ),
        ] {
            futures::executor::block_on(secrets.set(name, value))
                .expect("the in-memory store accepts a secret");
        }
        let services = autosched_app::testing::services_with_clients(
            runtime,
            database.clone(),
            clock,
            settings,
            secrets as Arc<dyn Secrets>,
            Arc::new(FakeConnections::default()),
            clients,
        );
        Self {
            services,
            machines,
            database,
        }
    }

    /// This machine, and the remote at `index`.
    fn local(&self) -> Machine {
        Machine::Local
    }

    fn remote(&self, index: usize) -> Machine {
        Machine::Remote(self.services.settings().work_reports.remote[index].clone())
    }

    fn shell(&self, machine: &Machine) -> Arc<FakeShell> {
        self.machines.shell(machine)
    }

    /// The OpenCode config directory, the old installer's plugin directory and
    /// the report root of `machine` on the fake machines: the three places the
    /// app asks about (spec 05 §3). A remote path starts with `~`, which that
    /// machine's shell expands — here against [`FAKE_HOME`], exactly as the
    /// fake shell resolves the app's commands.
    fn paths(&self, machine: &Machine) -> (String, String, String) {
        let name = self.services.settings().work_reports.machine_name.clone();
        let resolve = |path: String| match path.strip_prefix("~/") {
            Some(rest) => format!("{FAKE_HOME}/{rest}"),
            None => path,
        };
        (
            resolve(machine.config_dir(self.services.config_dir())),
            resolve(machine.plugin_dir(self.services.config_dir())),
            resolve(machine.reports_root(self.services.data_dir(), &name)),
        )
    }

    /// Enable the plugin on `machine` and, when `loaded` is given, stage the
    /// heartbeat of the OpenCode version that loaded it (`version`,
    /// `last_seen`) — the way the plugin writes it, and whether that OpenCode
    /// still runs (spec 05 §3).
    fn stage(&self, machine: &Machine, loaded: Option<Staged>) {
        let shell = self.shell(machine);
        let (config_dir, _, root) = self.paths(machine);
        let config = serde_json::json!({
            "plugins": [{
                "package": autosched_worklog::PLUGIN_PACKAGE,
                "options": { "machine": machine.label() },
            }],
        });
        shell.write(
            &format!("{config_dir}/{}", autosched_worklog::CONFIG_FILE),
            &serde_json::to_vec(&config).unwrap(),
        );
        let Some(loaded) = loaded else {
            return;
        };
        let heartbeat = serde_json::json!({
            "version": loaded.version,
            "loaded_at": "2026-10-27T08:00:00.000Z",
            "last_seen": loaded.last_seen,
            "pid": PLUGIN_PID,
        });
        shell.write(
            &format!("{root}/{}", autosched_worklog::HEARTBEAT_FILE),
            format!("{heartbeat}\n").as_bytes(),
        );
        if loaded.running {
            shell.runs(PLUGIN_PID);
        }
    }

    /// Stage the plugin the old installer copied into OpenCode's
    /// auto-discovered directory (spec 05 §3, the upgrade path).
    fn stage_legacy(&self, machine: &Machine, version: &str) {
        let (_, legacy, _) = self.paths(machine);
        self.shell(machine).write(
            &format!("{legacy}/package.json"),
            format!("{{\"name\":\"autosched-work-report\",\"version\":\"{version}\"}}\n")
                .as_bytes(),
        );
    }
}

/// The pid the staged heartbeats name (spec 05 §3).
const PLUGIN_PID: i64 = 4242;

/// The heartbeat a test stages, and the process it names: `running` is what the
/// liveness probe of `read_plugin` answers (spec 05 §3).
#[derive(Clone, Copy)]
struct Staged {
    version: &'static str,
    last_seen: &'static str,
    running: bool,
}

/// The heartbeat of an OpenCode that loaded the plugin and still runs.
fn running(version: &'static str, last_seen: &'static str) -> Staged {
    Staged {
        version,
        last_seen,
        running: true,
    }
}

/// The heartbeat of an OpenCode that loaded the plugin and then stopped.
fn stopped(version: &'static str, last_seen: &'static str) -> Staged {
    Staged {
        version,
        last_seen,
        running: false,
    }
}

/// The accessible name of an element, after a frame.
fn label_of(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<ElementId>) -> String {
    let id = id.into();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.find(id).label().unwrap_or_default().to_owned()
    })
    .expect("window update")
}

/// Settings with a named machine and one remote.
fn settings_with_remote() -> Settings {
    let mut settings = Settings::default();
    settings.work_reports.machine_name = "zbook".to_owned();
    settings.work_reports.remote.push(RemoteMachine {
        name: "laptop".to_owned(),
        ssh: "remys@laptop".to_owned(),
        path: "~/.local/share/autosched/work-reports/laptop".to_owned(),
        ssh_args: Vec::new(),
    });
    settings
}

#[gpui_kit::test]
async fn the_work_reports_section_reports_the_plugin_of_every_machine(cx: &mut TestAppContext) {
    let fixture = MachinesFixture::new(settings_with_remote());
    // A window that holds the whole section: its fields, the plugin row, the
    // history actions and a remote card, so every control is clickable.
    let (handle, view) = open_settings_at(
        cx,
        &fixture.services,
        SettingsSection::WorkReports,
        (1100., 1400.),
    );
    loaded(cx, handle, &view);

    // Both machines are asked, and both say they hold nothing (spec 05 §3).
    wait_until(cx, |cx| {
        label_of(cx, handle, PLUGIN_STATE_ID).ends_with("not configured")
            && label_of(cx, handle, plugin_state_id(0)).contains("not configured")
    });
    assert!(
        label_of(cx, handle, PLUGIN_STATE_ID).starts_with("This machine (zbook)"),
        "the row names the machine: {:?}",
        label_of(cx, handle, PLUGIN_STATE_ID)
    );
    // No history has been imported yet, and the section says so instead of
    // claiming a state it does not know (AGENTS.md, "No fake UI").
    assert_eq!(
        label_of(cx, handle, LAST_IMPORT_ID),
        "No history has been imported yet."
    );

    // Installing on the remote leaves this machine alone.
    click(cx, handle, install_plugin_id(0));
    let laptop = fixture.remote(0);
    let shell = fixture.shell(&laptop);
    let config = format!("{}/.config/opencode/opencode.json", FAKE_HOME);
    wait_until(cx, |_| shell.read(&config).is_some());
    let written = shell.read(&config).expect("the config is on the machine");
    let config: serde_json::Value = serde_json::from_slice(&written).unwrap();
    assert_eq!(
        config["plugins"][0]["package"],
        autosched_worklog::PLUGIN_PACKAGE,
        "the config names the public package"
    );
    let commands = shell.commands();
    assert!(
        commands
            .iter()
            .all(|command| !command.contains("bun install")),
        "the application runs no package manager: {commands:?}"
    );
    let (_, legacy, _) = fixture.paths(&laptop);
    assert!(
        shell.read(&format!("{legacy}/package.json")).is_none(),
        "no plugin directory is written any more"
    );
    assert!(
        fixture
            .shell(&fixture.local())
            .commands()
            .iter()
            .all(|command| {
                // Reading the machine is not touching it; writing it is.
                command.starts_with("cat ") || command.starts_with("kill ")
            }),
        "only the machine the user asked for is written to"
    );

    // The section reports the run, and the machine's row follows what the
    // machine now holds. A fresh install is *configured*, not *loaded*: whatever
    // OpenCode runs on that machine keeps running without the plugin until it is
    // restarted, so the success line says exactly that (spec 05 §3).
    let key = StatusKey::Section(SettingsSection::WorkReports);
    wait_until(cx, |cx| {
        matches!(
            view.read_with(cx, |view, _| view.status(key).cloned()),
            Some(Status::Done(message))
                if message.contains("laptop")
                    && message.contains("restart OpenCode on laptop")
        ) && label_of(cx, handle, plugin_state_id(0)).contains("not loaded by OpenCode yet")
    });

    // The run is in the database under its own job key (spec 12 §3).
    let runs = run(&fixture.services, {
        let database = fixture.database.clone();
        async move {
            repo::jobs::list(
                &database,
                &repo::jobs::RunFilter::new().job("plugin-install"),
            )
            .await
            .expect("the runs load")
        }
    });
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "ok");
}

/// A remote machine's `ssh args` field is POSIX shell words (spec 05 §5): a
/// value whose quoting does not close is refused under the row and never
/// reaches the database, and the documented Incus `ProxyCommand` round-trips
/// through the field as the arguments `ssh` reads.
#[gpui_kit::test]
async fn a_remote_machines_ssh_args_are_posix_shell_words(cx: &mut TestAppContext) {
    let fixture = MachinesFixture::new(settings_with_remote());
    let (handle, view) = open_settings_at(
        cx,
        &fixture.services,
        SettingsSection::WorkReports,
        (1100., 1400.),
    );
    loaded(cx, handle, &view);

    let ssh_args: ElementId = (
        ElementId::from("settings-remote-field"),
        "0.ssh_args".to_owned(),
    )
        .into();

    // An unclosed quote: the row says what the field refused and the section is
    // not saved (a half-taken word list is not what the user typed).
    type_into(cx, handle, ssh_args.clone(), "-o 'ProxyCommand=incus exec");
    click(cx, handle, SettingsSection::WorkReports.save_id());
    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Section(SettingsSection::WorkReports)),
            Some(Status::Failed(_))
        ) && label_of(cx, handle, remote_error_id(0)).contains("do not parse")
    });
    assert_eq!(
        stored_section_of(
            &fixture.services,
            &fixture.database,
            SettingsSection::WorkReports
        ),
        None,
        "a value the field cannot parse never reaches the database"
    );

    // The documented value: the `ProxyCommand` is one shell word, the `ssh`
    // arguments are the words the field stores.
    type_into(
        cx,
        handle,
        ssh_args,
        "-o 'ProxyCommand=incus exec chulak:opencode --project opencode -- nc 127.0.0.1 22' \
         -o HostKeyAlias=opencode.chulak -o StrictHostKeyChecking=accept-new",
    );
    click(cx, handle, SettingsSection::WorkReports.save_id());
    wait_until(cx, |cx| {
        matches!(
            status(cx, &view, StatusKey::Section(SettingsSection::WorkReports)),
            Some(Status::Done(_))
        )
    });
    let stored = stored_section_of(
        &fixture.services,
        &fixture.database,
        SettingsSection::WorkReports,
    )
    .expect("the section saved");
    assert_eq!(
        stored["remote"][0]["ssh_args"],
        serde_json::json!([
            "-o",
            "ProxyCommand=incus exec chulak:opencode --project opencode -- nc 127.0.0.1 22",
            "-o",
            "HostKeyAlias=opencode.chulak",
            "-o",
            "StrictHostKeyChecking=accept-new"
        ])
    );
}

/// The four states the plugin row has to tell apart (spec 05 §3): nothing
/// configured, configured but no OpenCode has loaded it, loaded, and loaded by
/// an OpenCode that has since stopped.
#[gpui_kit::test]
async fn the_plugin_row_says_configured_but_not_loaded(cx: &mut TestAppContext) {
    let fixture = MachinesFixture::new(settings_with_remote());
    fixture.stage(&fixture.local(), None);
    let (handle, view) = open_settings_at(
        cx,
        &fixture.services,
        SettingsSection::WorkReports,
        (1100., 1400.),
    );
    loaded(cx, handle, &view);

    wait_until(cx, |cx| {
        label_of(cx, handle, PLUGIN_STATE_ID).contains("not loaded by OpenCode yet")
    });
    assert_eq!(
        label_of(cx, handle, PLUGIN_STATE_ID),
        "This machine (zbook): configured, not loaded by OpenCode yet — restart OpenCode on \
         zbook (a running `opencode serve` only discovers plugins when it starts)",
        "the row names the machine and what to do about it"
    );
}

#[gpui_kit::test]
async fn the_plugin_row_says_loaded_and_how_long_ago(cx: &mut TestAppContext) {
    let fixture = MachinesFixture::new(settings_with_remote());
    // The window's clock is fixed at 2026-10-27T09:00:00Z (`fixed_now`), and
    // the heartbeat was refreshed three minutes earlier: the row ages it.
    fixture.stage(
        &fixture.local(),
        Some(running("0.1.0", "2026-10-27T08:57:00.000Z")),
    );
    let (handle, view) = open_settings_at(
        cx,
        &fixture.services,
        SettingsSection::WorkReports,
        (1100., 1400.),
    );
    loaded(cx, handle, &view);

    wait_until(cx, |cx| {
        label_of(cx, handle, PLUGIN_STATE_ID).contains("loaded ")
    });
    assert_eq!(
        label_of(cx, handle, PLUGIN_STATE_ID),
        "This machine (zbook): loaded 3 min ago · v0.1.0"
    );
}

/// An OpenCode that loaded the plugin and stopped: the heartbeat stays, and the
/// age of its last report alone would leave the user guessing (spec 05 §3).
#[gpui_kit::test]
async fn the_plugin_row_says_when_opencode_is_not_running(cx: &mut TestAppContext) {
    let fixture = MachinesFixture::new(settings_with_remote());
    fixture.stage(
        &fixture.local(),
        Some(stopped("0.1.0", "2026-10-24T09:00:00.000Z")),
    );
    let (handle, view) = open_settings_at(
        cx,
        &fixture.services,
        SettingsSection::WorkReports,
        (1100., 1400.),
    );
    loaded(cx, handle, &view);

    wait_until(cx, |cx| {
        label_of(cx, handle, PLUGIN_STATE_ID).contains("OpenCode is not running")
    });
    assert_eq!(
        label_of(cx, handle, PLUGIN_STATE_ID),
        "This machine (zbook): OpenCode is not running — loaded 3 d ago · v0.1.0"
    );
}

/// The upgrade path: the old installer copied the plugin into OpenCode's
/// auto-discovered directory. It still captures, so the row says what it is
/// and what the button does about it (spec 05 §3).
#[gpui_kit::test]
async fn the_plugin_row_says_an_old_installation_needs_the_switch(cx: &mut TestAppContext) {
    let fixture = MachinesFixture::new(settings_with_remote());
    fixture.stage_legacy(&fixture.remote(0), "0.2.0");
    let (handle, view) = open_settings_at(
        cx,
        &fixture.services,
        SettingsSection::WorkReports,
        (1100., 1400.),
    );
    loaded(cx, handle, &view);

    wait_until(cx, |cx| {
        label_of(cx, handle, plugin_state_id(0)).contains("installed the old way")
    });
    assert_eq!(
        label_of(cx, handle, plugin_state_id(0)),
        "Plugin: installed the old way (v0.2.0) — press Install plugin to switch it to the \
         GitHub package"
    );
    // This machine is untouched by that and holds nothing at all.
    assert_eq!(
        label_of(cx, handle, PLUGIN_STATE_ID),
        "This machine (zbook): not configured"
    );
}

#[gpui_kit::test]
async fn importing_the_history_runs_the_backfill_of_every_machine(cx: &mut TestAppContext) {
    let fixture = MachinesFixture::new(settings_with_remote());
    // A window that holds the whole section: its fields, the plugin row, the
    // history actions and a remote card, so every control is clickable.
    let (handle, view) = open_settings_at(
        cx,
        &fixture.services,
        SettingsSection::WorkReports,
        (1100., 1400.),
    );
    loaded(cx, handle, &view);
    wait_until(cx, |cx| {
        label_of(cx, handle, PLUGIN_STATE_ID).ends_with("not configured")
    });

    // The remote cannot be reached: the import still runs on this machine and
    // says which machine failed (spec 05 §5).
    fixture
        .shell(&fixture.remote(0))
        .unreachable("connect refused");

    click(cx, handle, IMPORT_HISTORY_ID);
    let local = fixture.shell(&fixture.local());
    wait_until(cx, |_| {
        local
            .commands()
            .iter()
            .any(|command| command.starts_with("bun run "))
    });
    let command = local
        .commands()
        .into_iter()
        .find(|command| command.starts_with("bun run "))
        .expect("the backfill ran");
    let version = autosched_worklog::PluginSource::bundled()
        .version()
        .expect("the bundled plugin has a version");
    let dir = format!(
        "{}/autosched/backfill/{version}",
        fixture.services.data_dir().display()
    );
    assert!(
        command.starts_with(&format!("bun run '{dir}/src/backfill.ts'")),
        "the backfill runs from this machine's copy: {command}"
    );
    assert!(
        command.contains("--machine 'zbook'"),
        "the events are stamped with this machine: {command}"
    );

    // The run is reported, the section says when the history was imported and
    // what it did, and it has re-read the machines (spec 05 §3, §4): the remote
    // that cannot be reached says so in its own words, while the machine that
    // answered keeps its answer.
    let key = StatusKey::Section(SettingsSection::WorkReports);
    let last = |cx: &mut TestAppContext| label_of(cx, handle, LAST_IMPORT_ID);
    let remote = |cx: &mut TestAppContext| label_of(cx, handle, plugin_state_id(0));
    wait_until(cx, |cx| {
        matches!(
            view.read_with(cx, |view, _| view.status(key).cloned()),
            Some(Status::Done(message)) if message.contains("laptop")
        ) && last(cx).contains("1200 messages")
            && remote(cx).contains("cannot be read")
    });
    assert!(last(cx).starts_with("Last import "), "{}", last(cx));
    assert!(remote(cx).contains("connect refused"), "{}", remote(cx));
    assert!(
        label_of(cx, handle, PLUGIN_STATE_ID).ends_with("not configured"),
        "the machine that answered keeps its answer"
    );
}

#[gpui_kit::test]
async fn the_estimation_section_plans_the_calls_before_training(cx: &mut TestAppContext) {
    let fixture = MachinesFixture::new(settings_with_remote());
    let (handle, view) = open_settings_at(
        cx,
        &fixture.services,
        SettingsSection::Estimation,
        (1100., 1000.),
    );
    loaded(cx, handle, &view);

    // The plan is read from the caches, and the section shows it before the
    // run: an empty database plans no call at all (spec 06 §0).
    wait_until(cx, |cx| {
        let plan = label_of(cx, handle, CALL_PLAN_ID);
        plan.starts_with("Plan:") && plan.contains("paid calls")
    });
    let plan = label_of(cx, handle, CALL_PLAN_ID);
    assert!(
        plan.contains("out of the 500 calls one run may make"),
        "{plan}"
    );

    // Training runs the pipeline through the runner (spec 06 §7).
    click(cx, handle, TRAIN_ON_HISTORY_ID);
    let key = StatusKey::Section(SettingsSection::Estimation);
    wait_until(cx, |cx| {
        matches!(
            view.read_with(cx, |view, _| view.status(key).cloned()),
            Some(Status::Done(message)) if message.contains("trained on history")
        )
    });

    let runs = run(&fixture.services, {
        let database = fixture.database.clone();
        async move {
            repo::jobs::list(
                &database,
                &repo::jobs::RunFilter::new().job("train-on-history"),
            )
            .await
            .expect("the runs load")
        }
    });
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "ok");
    assert_eq!(runs[0].trigger, "manual");
}
