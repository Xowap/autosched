//! The settings store: `config.<section>` keys in the `setting` table
//! (`docs/spec/12-application.md` §2).

mod common;

use autosched_db::repo::settings::{get, get_raw, load_settings, save_section, set};
use autosched_db::settings::{Backup, RemoteMachine, Section, Settings};
use autosched_db::testing::memory_db;

#[tokio::test]
async fn an_empty_database_gives_the_spec_defaults_and_writes_nothing() {
    let db = memory_db().await;

    let settings = load_settings(&db).await.expect("the defaults");
    assert_eq!(settings, Settings::default());
    for section in Section::ALL {
        assert_eq!(get_raw(&db, section.key()).await.expect("read"), None);
    }
}

#[tokio::test]
async fn every_section_is_stored_under_its_config_key() {
    let db = memory_db().await;

    let mut settings = Settings::default();
    settings.work_reports.machine_name = "zbook".to_owned();
    settings.general.timezone = "Europe/Paris".to_owned();

    save_section(&db, Section::WorkReports, &settings)
        .await
        .expect("a valid section");
    save_section(&db, Section::General, &settings)
        .await
        .expect("a valid section");

    assert!(
        get_raw(&db, "config.work_reports")
            .await
            .expect("read")
            .is_some()
    );
    assert!(
        get_raw(&db, "config.general")
            .await
            .expect("read")
            .is_some()
    );

    let reloaded = load_settings(&db).await.expect("the stored settings");
    assert_eq!(reloaded.work_reports, settings.work_reports);
    assert_eq!(reloaded.general.timezone, "Europe/Paris");
    assert_eq!(
        reloaded.estimation,
        Settings::default().estimation,
        "a section that was never saved keeps its default"
    );
}

#[tokio::test]
async fn an_invalid_section_is_not_written() {
    let db = memory_db().await;
    let mut settings = Settings::default();
    settings.work_reports.machine_name = "zbook".to_owned();
    settings.work_hours.end = "08:00".to_owned();
    settings.backup.bucket = "backups".to_owned();

    let error = save_section(&db, Section::WorkHours, &settings)
        .await
        .expect_err("the working day ends before it starts");
    assert!(error.to_string().contains("work_hours.end"), "{error}");
    assert_eq!(get_raw(&db, "config.work_hours").await.expect("read"), None);

    // The other sections are unaffected.
    save_section(&db, Section::Backup, &settings)
        .await
        .expect("a valid section");
}

#[tokio::test]
async fn a_section_that_cannot_be_read_is_an_error() {
    let db = memory_db().await;
    set(&db, Section::WorkHours.key(), &serde_json::json!(["mon"]))
        .await
        .expect("raw write");

    let error = load_settings(&db).await.expect_err("not a section");
    assert!(matches!(error, autosched_db::Error::Json(_)), "{error:?}");
}

#[tokio::test]
async fn other_setting_keys_are_left_alone() {
    let db = memory_db().await;
    set(&db, "ui.last_page", &"buckets").await.expect("write");

    let mut settings = Settings::default();
    settings.work_reports.machine_name = "zbook".to_owned();
    save_section(&db, Section::WorkReports, &settings)
        .await
        .expect("save");

    assert_eq!(
        get::<String>(&db, "ui.last_page").await.expect("read"),
        Some("buckets".to_owned())
    );
    assert_eq!(load_settings(&db).await.expect("load"), settings);
}

#[tokio::test]
async fn a_saved_section_round_trips_every_field() {
    let db = memory_db().await;

    let mut settings = Settings::default();
    settings.work_reports.machine_name = "zbook".to_owned();
    settings.backup = Backup {
        enabled: true,
        endpoint: "http://localhost:8333".to_owned(),
        region: "ams3".to_owned(),
        bucket: "autosched-backups".to_owned(),
        prefix: "autosched".to_owned(),
    };
    settings.work_reports.remote.push(RemoteMachine {
        name: "laptop".to_owned(),
        ssh: "remys@laptop.local".to_owned(),
        path: "~/.local/share/autosched/work-reports".to_owned(),
        ssh_args: vec!["-p".to_owned(), "2222".to_owned()],
    });
    settings.scheduling.review_state_names = vec!["QA".to_owned()];

    for section in Section::ALL {
        save_section(&db, section, &settings)
            .await
            .unwrap_or_else(|error| panic!("{section:?} must be valid: {error}"));
    }

    let reloaded = load_settings(&db).await.expect("load");
    assert_eq!(reloaded, settings);
}
