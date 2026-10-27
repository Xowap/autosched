//! Command line of the history backfill script (spec 05 §4).
//!
//! `autosched worklog backfill` runs `plugins/work-report/src/backfill.ts` with
//! `bun` (locally, or through ssh for a `[[worklog.remote]]` entry) and then
//! ingests what it wrote. This module only builds the argument vector: nothing
//! here touches the environment or runs a process, so the caller (the
//! composition root) decides where the script is installed and when to run it.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

/// Directory name of the plugin under `~/.config/opencode/plugins`
/// (spec 05 §3).
pub const PLUGIN_DIR_NAME: &str = "autosched-work-report";

/// Path of the backfill script inside the installed plugin directory.
pub const BACKFILL_SCRIPT: &str = "src/backfill.ts";

/// Everything `autosched worklog backfill` can pass to the script
/// (spec 05 §4 flags).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackfillCommand {
    /// `<plugin dir>/src/backfill.ts` of the plugin installation to run.
    pub script: PathBuf,
    /// `--db <path>`: the OpenCode database to read.
    pub db_path: Option<PathBuf>,
    /// `--out <dir>`: the machine directory
    /// (`<work-reports>/<machine>`, holding `live/` and `backfill/`).
    pub out_dir: Option<PathBuf>,
    /// `--since <iso>`: only messages at or after this instant.
    pub since: Option<DateTime<Utc>>,
    /// `--machine <name>`: machine name written into every event.
    pub machine: Option<String>,
}

impl BackfillCommand {
    /// A command for the script at `script`.
    pub fn new(script: impl Into<PathBuf>) -> Self {
        Self {
            script: script.into(),
            db_path: None,
            out_dir: None,
            since: None,
            machine: None,
        }
    }
}

/// `bun run` argument vector of a backfill run (spec 05 §4).
pub fn backfill_command(command: &BackfillCommand) -> Vec<String> {
    let mut argv = vec![
        "bun".to_owned(),
        "run".to_owned(),
        command.script.display().to_string(),
    ];
    if let Some(path) = &command.db_path {
        argv.push("--db".to_owned());
        argv.push(path.display().to_string());
    }
    if let Some(path) = &command.out_dir {
        argv.push("--out".to_owned());
        argv.push(path.display().to_string());
    }
    if let Some(since) = command.since {
        argv.push("--since".to_owned());
        argv.push(since.to_rfc3339());
    }
    if let Some(machine) = &command.machine {
        argv.push("--machine".to_owned());
        argv.push(machine.clone());
    }
    argv
}

/// The script path of a plugin installation at `plugin_dir`.
pub fn backfill_script(plugin_dir: &Path) -> PathBuf {
    plugin_dir.join(BACKFILL_SCRIPT)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn minimal_command_runs_the_script_with_bun() {
        let command = BackfillCommand::new(
            "/home/remys/.config/opencode/plugins/autosched-work-report/src/backfill.ts",
        );
        assert_eq!(
            backfill_command(&command),
            vec![
                "bun",
                "run",
                "/home/remys/.config/opencode/plugins/autosched-work-report/src/backfill.ts"
            ]
        );
    }

    #[test]
    fn every_flag_is_rendered_in_order() {
        let command = BackfillCommand {
            script: PathBuf::from("/plugins/autosched-work-report/src/backfill.ts"),
            db_path: Some(PathBuf::from(
                "/home/remys/.local/share/opencode/opencode.db",
            )),
            out_dir: Some(PathBuf::from(
                "/home/remys/.local/share/autosched/work-reports/zbook",
            )),
            since: Some(t("2026-10-01T00:00:00Z")),
            machine: Some("zbook".to_owned()),
        };
        assert_eq!(
            backfill_command(&command),
            vec![
                "bun",
                "run",
                "/plugins/autosched-work-report/src/backfill.ts",
                "--db",
                "/home/remys/.local/share/opencode/opencode.db",
                "--out",
                "/home/remys/.local/share/autosched/work-reports/zbook",
                "--since",
                "2026-10-01T00:00:00+00:00",
                "--machine",
                "zbook",
            ]
        );
    }

    #[test]
    fn script_path_is_the_installed_plugin() {
        assert_eq!(
            backfill_script(Path::new(
                "/home/remys/.config/opencode/plugins/autosched-work-report"
            )),
            PathBuf::from(
                "/home/remys/.config/opencode/plugins/autosched-work-report/src/backfill.ts"
            )
        );
    }
}
