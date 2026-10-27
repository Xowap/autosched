//! `Config`: defaults, the example TOML of docs/spec/00-overview.md and the
//! `~` expansion / core-`GraphConfig` bridges. Path and secret resolution
//! from the environment belongs to the composition root, not to this crate.

use std::path::Path;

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
base_url = "https://api.linear.app/graphql"
api_key_env = "LINEAR_API_KEY"
hard_deadline_label = "Hard Deadline"
review_state_names = ["In Review", "Review", "To be tested", "QA"]

[openrouter]
base_url = "https://openrouter.ai/api/v1"
api_key_env = "OPENROUTER_API_KEY"
max_calls_per_run = 500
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
exclude_directories = ["~/offworld-nexus/autosched", "~/dev/scratch"]   # sessions under these dirs are not work on tickets
[[worklog.remote]]             # zero or more
name = "laptop"
ssh = "remys@laptop.local"     # passed to the `ssh` binary
path = "~/.local/share/autosched/work-reports"
ssh_args = ["-p", "2222"]      # extra args for ssh, e.g. ["-p", "2222"]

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
    assert_eq!(config.linear.base_url, "https://api.linear.app/graphql");
    assert_eq!(config.linear.api_key_env, "LINEAR_API_KEY");
    assert_eq!(config.linear.hard_deadline_label, "Hard Deadline");
    assert_eq!(
        config.linear.review_state_names,
        vec!["In Review", "Review", "To be tested", "QA"]
    );
    assert_eq!(config.openrouter.base_url, "https://openrouter.ai/api/v1");
    assert_eq!(config.openrouter.api_key_env, "OPENROUTER_API_KEY");
    assert_eq!(config.openrouter.chat_model, "deepseek/deepseek-v4.1-flash");
    assert_eq!(config.openrouter.embedding_model, "qwen/qwen3-embedding-8b");
    assert_eq!(config.openrouter.max_calls_per_run, 500);
    assert_eq!(
        config.work_hours.days,
        vec!["mon", "tue", "wed", "thu", "fri"]
    );
    assert_eq!(config.work_hours.start, "09:00");
    assert_eq!(config.work_hours.end, "18:00");
    assert_eq!(config.work_hours.meeting_fraction, 0.5);
    assert_eq!(config.worklog.idle_gap_minutes, 20);
    assert_eq!(config.worklog.trailing_pad_minutes, 5);
    assert_eq!(
        config.worklog.exclude_directories,
        vec!["~/offworld-nexus/autosched", "~/dev/scratch"]
    );
    assert_eq!(config.worklog.remote.len(), 1);
    assert_eq!(config.worklog.remote[0].name, "laptop");
    assert_eq!(config.worklog.remote[0].ssh, "remys@laptop.local");
    assert_eq!(
        config.worklog.remote[0].path,
        "~/.local/share/autosched/work-reports"
    );
    assert_eq!(config.worklog.remote[0].ssh_args, vec!["-p", "2222"]);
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
    assert_eq!(default.linear.base_url, "https://api.linear.app/graphql");
    assert_eq!(default.linear.hard_deadline_label, "Hard Deadline");
    assert_eq!(
        default.linear.review_state_names,
        vec!["In Review", "Review", "To be tested", "QA"]
    );
    assert_eq!(
        default.openrouter.embedding_model,
        "qwen/qwen3-embedding-8b"
    );
    assert_eq!(default.openrouter.base_url, "https://openrouter.ai/api/v1");
    assert_eq!(default.openrouter.max_calls_per_run, 500);
    assert_eq!(
        default.work_hours.days,
        vec!["mon", "tue", "wed", "thu", "fri"]
    );
    assert_eq!(default.work_hours.meeting_fraction, 0.5);
    assert_eq!(default.worklog.idle_gap_minutes, 20);
    assert_eq!(default.worklog.trailing_pad_minutes, 5);
    assert_eq!(
        default.worklog.exclude_directories,
        vec!["~/offworld-nexus/autosched"],
        "the Autosched checkout is excluded by default (spec 00 §Configuration)"
    );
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
fn tilde_is_expanded_against_the_injected_home() {
    let home = Path::new("/home/remys");
    assert_eq!(
        config::expand_path("~/.config/autosched", home),
        home.join(".config/autosched")
    );
    assert_eq!(config::expand_path("~", home), home);
    assert_eq!(
        config::expand_path("/etc/autosched.toml", home),
        std::path::PathBuf::from("/etc/autosched.toml")
    );
    assert_eq!(
        config::expand_path("relative.toml", home),
        std::path::PathBuf::from("relative.toml")
    );
}

#[test]
fn database_path_expands_the_default_and_the_configured_value() {
    let home = Path::new("/home/remys");
    assert_eq!(
        Config::default().database_path(home),
        home.join(".local/share/autosched/autosched.db")
    );
    let config =
        Config::from_toml_str("[paths]\ndatabase = \"/tmp/elsewhere.db\"\n").expect("config");
    assert_eq!(
        config.database_path(home),
        std::path::PathBuf::from("/tmp/elsewhere.db")
    );
}

#[test]
fn graph_config_takes_the_fields_core_needs() {
    let config = Config::from_toml_str(
        "[user]\nlinear_user_id = \"user-me\"\n\
         [linear]\nhard_deadline_label = \"Urgent\"\nreview_state_names = [\"QA\"]\n",
    )
    .expect("config");

    let graph = config.graph_config();
    assert_eq!(graph.me, "user-me");
    assert_eq!(graph.hard_deadline_label, "Urgent");
    assert_eq!(graph.review_state_names, vec!["QA".to_owned()]);
    assert!(graph.is_review_state("qa"), "case-insensitive, per spec 03");
    assert!(graph.is_hard_deadline_label("urgent"));
}

#[test]
fn remote_ssh_args_default_to_empty() {
    let config = Config::from_toml_str(
        "[[worklog.remote]]\nname = \"laptop\"\nssh = \"remys@laptop.local\"\npath = \"~/wr\"\n",
    )
    .expect("remote entry without ssh_args");
    assert_eq!(config.worklog.remote.len(), 1);
    assert!(config.worklog.remote[0].ssh_args.is_empty());
}
