//! `Config`: defaults, the example TOML of docs/spec/00-overview.md and the
//! path/secret resolution rules.

// `std::env::set_var` is `unsafe` in edition 2024 because the environment is
// process-wide. Tests are the only place we mutate it, on variables no other
// test touches.
#![allow(unsafe_code)]

use autosched_db::config::{self, Config};

/// The example configuration of docs/spec/00-overview.md §Configuration,
/// verbatim.
const SPEC_TOML: &str = r#"
[user]
linear_user_id = ""            # auto-detected via `viewer` query when empty
timezone = "Europe/Madrid"

[paths]
database = "~/.local/share/autosched/autosched.db"   # env AUTOSCHED_DB overrides

[linear]
api_key_env = "LINEAR_API_KEY"
hard_deadline_label = "Hard Deadline"
review_state_names = ["In Review", "Review", "To be tested", "QA"]

[openrouter]
api_key_env = "OPENROUTER_API_KEY"
chat_model = "deepseek/deepseek-v4.1-flash"
embedding_model = "qwen/qwen3-embedding-8b"

[work_hours]                   # used by urgency computation
days = ["mon", "tue", "wed", "thu", "fri"]
start = "09:00"
end = "18:00"
meeting_fraction = 0.5

[worklog]
idle_gap_minutes = 20
trailing_pad_minutes = 5
[[worklog.remote]]             # zero or more
name = "laptop"
ssh = "remys@laptop.local"     # passed to the `ssh` binary
path = "~/.local/share/autosched/work-reports"

[replication]
enabled = false
endpoint = "https://ams3.digitaloceanspaces.com"
region = "ams3"
bucket = ""
prefix = "autosched"
access_key_env = "DO_SPACES_KEY"
secret_key_env = "DO_SPACES_SECRET"
"#;

#[test]
fn parses_the_spec_example() {
    let config = Config::from_toml_str(SPEC_TOML).expect("spec example parses");

    assert_eq!(config.user.linear_user_id, "");
    assert_eq!(config.user.timezone, "Europe/Madrid");
    assert_eq!(
        config.paths.database,
        "~/.local/share/autosched/autosched.db"
    );
    assert_eq!(config.linear.api_key_env, "LINEAR_API_KEY");
    assert_eq!(config.linear.hard_deadline_label, "Hard Deadline");
    assert_eq!(
        config.linear.review_state_names,
        vec!["In Review", "Review", "To be tested", "QA"]
    );
    assert_eq!(config.openrouter.api_key_env, "OPENROUTER_API_KEY");
    assert_eq!(config.openrouter.chat_model, "deepseek/deepseek-v4.1-flash");
    assert_eq!(config.openrouter.embedding_model, "qwen/qwen3-embedding-8b");
    assert_eq!(
        config.work_hours.days,
        vec!["mon", "tue", "wed", "thu", "fri"]
    );
    assert_eq!(config.work_hours.start, "09:00");
    assert_eq!(config.work_hours.end, "18:00");
    assert_eq!(config.work_hours.meeting_fraction, 0.5);
    assert_eq!(config.worklog.idle_gap_minutes, 20);
    assert_eq!(config.worklog.trailing_pad_minutes, 5);
    assert_eq!(config.worklog.remote.len(), 1);
    assert_eq!(config.worklog.remote[0].name, "laptop");
    assert_eq!(config.worklog.remote[0].ssh, "remys@laptop.local");
    assert_eq!(
        config.worklog.remote[0].path,
        "~/.local/share/autosched/work-reports"
    );
    assert!(!config.replication.enabled);
    assert_eq!(
        config.replication.endpoint,
        "https://ams3.digitaloceanspaces.com"
    );
    assert_eq!(config.replication.region, "ams3");
    assert_eq!(config.replication.bucket, "");
    assert_eq!(config.replication.prefix, "autosched");
    assert_eq!(config.replication.access_key_env, "DO_SPACES_KEY");
    assert_eq!(config.replication.secret_key_env, "DO_SPACES_SECRET");
}

#[test]
fn empty_toml_gives_the_spec_defaults() {
    let config = Config::from_toml_str("").expect("empty config");
    assert_eq!(config, Config::default());
    let default = Config::default();
    assert_eq!(default.user.timezone, "Europe/Madrid");
    assert_eq!(
        default.paths.database,
        "~/.local/share/autosched/autosched.db"
    );
    assert_eq!(default.linear.hard_deadline_label, "Hard Deadline");
    assert_eq!(
        default.linear.review_state_names,
        vec!["In Review", "Review", "To be tested", "QA"]
    );
    assert_eq!(
        default.openrouter.embedding_model,
        "qwen/qwen3-embedding-8b"
    );
    assert_eq!(
        default.work_hours.days,
        vec!["mon", "tue", "wed", "thu", "fri"]
    );
    assert_eq!(default.work_hours.meeting_fraction, 0.5);
    assert_eq!(default.worklog.idle_gap_minutes, 20);
    assert_eq!(default.worklog.trailing_pad_minutes, 5);
    assert!(default.worklog.remote.is_empty());
    assert!(!default.replication.enabled);
    assert_eq!(default.replication.region, "ams3");
}

#[test]
fn partial_config_keeps_other_defaults() {
    let config = Config::from_toml_str("[worklog]\nidle_gap_minutes = 45\n").expect("partial");
    assert_eq!(config.worklog.idle_gap_minutes, 45);
    assert_eq!(config.worklog.trailing_pad_minutes, 5);
    assert_eq!(config.user.timezone, "Europe/Madrid");
    assert!(config.worklog.remote.is_empty());
}

#[test]
fn unknown_sections_and_keys_are_tolerated() {
    let config = Config::from_toml_str("[future]\nflag = true\n\n[user]\nother = 1\n")
        .expect("unknown keys do not break loading");
    assert_eq!(config.user.timezone, "Europe/Madrid");
}

#[test]
fn invalid_toml_is_an_error() {
    let error = Config::from_toml_str("this is not toml").expect_err("must fail");
    assert!(matches!(error, autosched_db::Error::ConfigParse(_)));
    let error = Config::from_toml_str("[worklog]\nidle_gap_minutes = \"soon\"\n")
        .expect_err("wrong type must fail");
    assert!(matches!(error, autosched_db::Error::ConfigParse(_)));
}

#[test]
fn missing_file_means_defaults() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("does-not-exist.toml");
    assert_eq!(
        Config::load_from(&path).expect("missing file is not an error"),
        Config::default()
    );
}

#[test]
fn loads_from_a_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[user]\ntimezone = \"UTC\"\n").expect("write config");
    let config = Config::load_from(&path).expect("load config");
    assert_eq!(config.user.timezone, "UTC");
    assert_eq!(config.openrouter.chat_model, "deepseek/deepseek-v4.1-flash");
}

#[test]
fn unreadable_file_is_an_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    // A directory cannot be read as a file.
    let error = Config::load_from(dir.path()).expect_err("directory is an io error");
    assert!(matches!(error, autosched_db::Error::Io { .. }));
}

#[test]
fn tilde_is_expanded() {
    let home = config::home_dir();
    assert_eq!(
        config::expand_path("~/.config/autosched"),
        home.join(".config/autosched")
    );
    assert_eq!(config::expand_path("~"), home);
    assert_eq!(
        config::expand_path("/etc/autosched.toml"),
        std::path::PathBuf::from("/etc/autosched.toml")
    );
    assert_eq!(
        config::expand_path("relative.toml"),
        std::path::PathBuf::from("relative.toml")
    );
}

#[test]
fn autosched_config_overrides_the_config_path() {
    // Only this test touches `AUTOSCHED_CONFIG`, so it cannot race with the
    // other tests in this binary.
    assert!(config::config_path().ends_with(".config/autosched/config.toml"));

    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("elsewhere.toml");
    unsafe { std::env::set_var("AUTOSCHED_CONFIG", path.to_str().expect("utf8 path")) };
    // Through the env var, the path is not tilde-expanded.
    assert_eq!(config::config_path(), path);
    unsafe { std::env::remove_var("AUTOSCHED_CONFIG") };

    // `~` in the variable is expanded.
    unsafe { std::env::set_var("AUTOSCHED_CONFIG", "~/autosched-test.toml") };
    assert_eq!(
        config::config_path(),
        config::home_dir().join("autosched-test.toml")
    );
    unsafe { std::env::remove_var("AUTOSCHED_CONFIG") };
}

#[test]
fn database_path_expands_the_default_and_honours_autosched_db() {
    let default = Config::default();
    assert_eq!(
        default.database_path(),
        config::home_dir().join(".local/share/autosched/autosched.db")
    );

    // The env override is process-wide; keep it inside this test only.
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("autosched.db");
    unsafe { std::env::set_var("AUTOSCHED_DB", db_path.to_str().expect("utf8 path")) };
    let from_config = Config::from_toml_str("[paths]\ndatabase = \"/tmp/ignored.db\"\n")
        .expect("config")
        .database_path();
    unsafe { std::env::remove_var("AUTOSCHED_DB") };
    assert_eq!(from_config, db_path);
}

#[test]
fn secrets_are_read_from_the_named_env_vars() {
    let config = Config::from_toml_str(
        "[linear]\napi_key_env = \"AUTOSCHED_TEST_LINEAR_KEY\"\n\
         [openrouter]\napi_key_env = \"AUTOSCHED_TEST_OPENROUTER_KEY\"\n",
    )
    .expect("config");

    assert_eq!(config.linear_api_key(), None);
    unsafe { std::env::set_var("AUTOSCHED_TEST_LINEAR_KEY", "lin_secret") };
    unsafe { std::env::set_var("AUTOSCHED_TEST_OPENROUTER_KEY", "   ") };
    assert_eq!(config.linear_api_key().as_deref(), Some("lin_secret"));
    assert_eq!(
        config.openrouter_api_key(),
        None,
        "blank env var means unset"
    );
    unsafe { std::env::remove_var("AUTOSCHED_TEST_LINEAR_KEY") };
    unsafe { std::env::remove_var("AUTOSCHED_TEST_OPENROUTER_KEY") };
}

#[test]
fn replication_secrets_use_the_named_env_vars() {
    let config = Config::default();
    assert_eq!(config.replication_access_key(), None);
    unsafe { std::env::set_var("DO_SPACES_KEY", "key") };
    unsafe { std::env::set_var("DO_SPACES_SECRET", "secret") };
    assert_eq!(config.replication_access_key().as_deref(), Some("key"));
    assert_eq!(config.replication_secret_key().as_deref(), Some("secret"));
    unsafe { std::env::remove_var("DO_SPACES_KEY") };
    unsafe { std::env::remove_var("DO_SPACES_SECRET") };
}
