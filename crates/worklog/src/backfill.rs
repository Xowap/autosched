//! Command line of the history backfill script (spec 05 §4) and running it on
//! a machine.
//!
//! Settings › Work reports › **Import history** runs
//! `plugins/work-report/src/backfill.ts` with `bun` on this machine and through
//! ssh on every configured remote, from the machine's own copy of the sources
//! (`<data dir>/autosched/backfill/<version>/`, spec 05 §3), then ingests what
//! it wrote. This module builds the argument vector, renders it as one shell
//! command, runs it through the [`Shell`] port and reads back the summary the
//! script prints.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use crate::error::{Error, Result};
use crate::shell::{Shell, quote, shell_path};

/// Path of the backfill script inside the machine's copy of the sources
/// (spec 05 §4).
const BACKFILL_SCRIPT: &str = "src/backfill.ts";

/// The line the script prints before the top-ticket list (its `formatSummary`).
const TOP_TICKETS: &str = "top tickets:";

/// Everything `autosched worklog backfill` can pass to the script
/// (spec 05 §4 flags).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackfillCommand {
    /// `<backfill dir>/src/backfill.ts` of the sources to run.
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

/// The script path of the backfill sources at `dir`.
pub fn backfill_script(dir: &Path) -> PathBuf {
    dir.join(BACKFILL_SCRIPT)
}

/// One shell command that runs the backfill on a machine (spec 05 §4).
///
/// The program and its subcommand are literal words; everything after them is
/// data — the script path, the flags, and the values of the flags — and every
/// path goes through [`shell_path`], so a `~` is expanded by the machine that
/// owns it and nothing else in the command is.
pub fn backfill_command_line(command: &BackfillCommand) -> String {
    let argv = backfill_command(command);
    let mut args = argv.into_iter();
    let program = args.next().expect("the argv names the program");
    let subcommand = args.next().expect("the invocation names the subcommand");
    let script = args.next().expect("the invocation names the script");
    let mut line = format!("{program} {subcommand} {}", shell_path(&script));
    let mut expect_value = false;
    for arg in args {
        line.push(' ');
        if expect_value {
            expect_value = false;
            line.push_str(&shell_path(&arg));
            continue;
        }
        if arg.starts_with("--") {
            expect_value = true;
            // The flag itself is a literal word the script parses.
            line.push_str(&arg);
            continue;
        }
        line.push_str(&quote(&arg));
    }
    line
}

/// What one backfill run did, as the script reports it (spec 05 §4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackfillRun {
    /// Sessions that yielded at least one message.
    pub sessions: usize,
    /// Sessions the database holds.
    pub total_sessions: usize,
    /// Messages read.
    pub messages: usize,
    /// Markers emitted.
    pub markers: usize,
    /// Backfill files written.
    pub files: usize,
    /// Sessions that could not be read (never fatal, spec 05 §4).
    pub skipped: usize,
    /// The tickets the run saw most, most frequent first.
    pub top_tickets: Vec<(String, usize)>,
    /// The whole summary the script printed, for the run's log.
    pub summary: String,
}

/// Run the backfill script on the machine behind `shell` (spec 05 §4).
///
/// The script copies the OpenCode database before reading it, so this never
/// touches a running OpenCode service. A command that fails is an error
/// carrying what the script said (`Error::Remote`), never an empty summary.
pub async fn run_backfill(shell: &dyn Shell, command: &BackfillCommand) -> Result<BackfillRun> {
    let line = backfill_command_line(command);
    let output = shell.run(&line).await?;
    let text = output.text(&line)?;
    if !text.contains(TOP_TICKETS) {
        let said = text.lines().next().unwrap_or_default().trim().to_owned();
        return Err(Error::Backfill(format!(
            "the script printed no summary: {said:?}"
        )));
    }
    parse_summary(&text)
}

/// Read the summary `formatSummary` printed (spec 05 §4).
fn parse_summary(text: &str) -> Result<BackfillRun> {
    let mut run = BackfillRun {
        summary: text.trim_end().to_owned(),
        ..BackfillRun::default()
    };
    let mut in_top = false;
    for line in text.lines() {
        let line = line.trim_end();
        if let Some(rest) = line.trim_start().strip_prefix(TOP_TICKETS) {
            in_top = rest.trim().is_empty();
            continue;
        }
        if in_top {
            let entry = line.trim();
            if let Some((ticket, count)) = entry.rsplit_once(' ') {
                let count: usize = count.trim().parse().map_err(|error| {
                    Error::Backfill(format!(
                        "the backfill's top tickets hold {entry:?}: {error}"
                    ))
                })?;
                run.top_tickets.push((ticket.trim().to_owned(), count));
                continue;
            }
            // The list ends at the first line that is not an entry (`(none)`
            // is one line of its own).
            if entry == "(none)" {
                in_top = false;
                continue;
            }
            in_top = false;
        }
        let Some((label, value)) = line.trim_start().split_once(':') else {
            continue;
        };
        let value = value.trim();
        let number = || -> Result<usize> {
            value.parse().map_err(|error| {
                Error::Backfill(format!("the backfill's {label} is not a number: {error}"))
            })
        };
        match label.trim() {
            "sessions" => {
                // `sessions: <n> of <total>`.
                let (sessions, total) = value.split_once(" of ").ok_or_else(|| {
                    Error::Backfill(format!("the backfill's sessions are {value:?}"))
                })?;
                run.sessions = sessions.trim().parse().map_err(|error| {
                    Error::Backfill(format!("the backfill's sessions are {value:?}: {error}"))
                })?;
                run.total_sessions = total.trim().parse().map_err(|error| {
                    Error::Backfill(format!("the backfill's sessions are {value:?}: {error}"))
                })?;
            }
            "messages" => run.messages = number()?,
            "markers" => run.markers = number()?,
            "files" => run.files = number()?,
            "skipped" => {
                run.skipped = value
                    .split_whitespace()
                    .next()
                    .unwrap_or("0")
                    .parse()
                    .map_err(|error| {
                        Error::Backfill(format!(
                            "the backfill's skipped count is {value:?}: {error}"
                        ))
                    })?;
            }
            _ => {}
        }
    }
    Ok(run)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::shell::CommandOutput;
    use std::sync::{Arc, Mutex};

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    /// The summary `plugins/work-report/src/backfill.ts` prints.
    const SUMMARY: &str = "autosched work-report backfill
  db:            /home/remys/.local/share/opencode/opencode.db
  source:        v2
  out:           /home/remys/.local/share/autosched/work-reports/zbook
  sessions:      128 of 130
  messages:      4312
  markers:       356
  by source:     user_intent=210 linear_tool=90 commit=40 git_branch=16
  files:         24
  skipped:       2 unreadable session(s): ses_a, ses_b
  top tickets:
    KFF-129      42
    FAH-84       31
    LOG-12       7
";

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
        assert_eq!(
            backfill_command_line(&command),
            "bun run '/home/remys/.config/opencode/plugins/autosched-work-report/src/backfill.ts'"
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
    fn a_tilde_out_directory_is_expanded_by_the_machine() {
        let command = BackfillCommand {
            script: PathBuf::from("/plugins/autosched-work-report/src/backfill.ts"),
            out_dir: Some(PathBuf::from(
                "~/.local/share/autosched/work-reports/laptop",
            )),
            machine: Some("laptop".to_owned()),
            ..BackfillCommand::new("/plugins/autosched-work-report/src/backfill.ts")
        };
        assert_eq!(
            backfill_command_line(&command),
            "bun run '/plugins/autosched-work-report/src/backfill.ts' \
             --out \"$HOME\"/'.local/share/autosched/work-reports/laptop' \
             --machine 'laptop'"
        );
    }

    #[test]
    fn a_tilde_script_path_is_expanded_by_the_machine() {
        // A remote machine's backfill copy lives under its own home, which only
        // that machine's shell can expand (spec 05 §4).
        let command =
            BackfillCommand::new("~/.local/share/autosched/backfill/0.3.0/src/backfill.ts");
        assert_eq!(
            backfill_command_line(&command),
            "bun run \"$HOME\"/'.local/share/autosched/backfill/0.3.0/src/backfill.ts'"
        );
    }

    #[test]
    fn the_script_is_inside_the_sources() {
        assert_eq!(
            backfill_script(Path::new(
                "/home/remys/.local/share/autosched/backfill/0.3.0"
            )),
            PathBuf::from("/home/remys/.local/share/autosched/backfill/0.3.0/src/backfill.ts")
        );
    }

    #[test]
    fn the_summary_of_the_script_is_read_back() {
        let run = parse_summary(SUMMARY).unwrap();
        assert_eq!(run.sessions, 128);
        assert_eq!(run.total_sessions, 130);
        assert_eq!(run.messages, 4312);
        assert_eq!(run.markers, 356);
        assert_eq!(run.files, 24);
        assert_eq!(run.skipped, 2);
        assert_eq!(
            run.top_tickets,
            vec![
                ("KFF-129".to_owned(), 42),
                ("FAH-84".to_owned(), 31),
                ("LOG-12".to_owned(), 7)
            ]
        );
        assert!(run.summary.starts_with("autosched work-report backfill"));
    }

    #[test]
    fn a_summary_without_top_tickets_is_read_too() {
        let text = "autosched work-report backfill\n  sessions:      0 of 0\n  \
                    messages:      0\n  markers:       0\n  files:         0\n  top tickets:\n    (none)\n";
        let run = parse_summary(text).unwrap();
        assert_eq!(run.messages, 0);
        assert!(run.top_tickets.is_empty());
    }

    #[test]
    fn a_summary_that_does_not_parse_is_an_error() {
        let error = parse_summary("autosched work-report backfill\n  messages: many\n")
            .expect_err("a count is a number");
        assert!(error.to_string().contains("not a number"), "{error}");
        let error = parse_summary("autosched work-report backfill\n  sessions: 3\n")
            .expect_err("the sessions line carries the total");
        assert!(error.to_string().contains("sessions"), "{error}");
    }

    /// A shell that answers every command with `answer`, recording the last
    /// command it was given.
    struct StubShell {
        answer: CommandOutput,
        last: Mutex<String>,
    }

    impl Shell for StubShell {
        fn run(&self, command: &str) -> crate::shell::ShellFuture<'_> {
            *self.last.lock().unwrap() = command.to_owned();
            let answer = self.answer.clone();
            Box::pin(async move { Ok(answer) })
        }
    }

    fn stub(code: Option<i32>, stdout: &str) -> Arc<StubShell> {
        Arc::new(StubShell {
            answer: CommandOutput::new(code, stdout.as_bytes().to_vec(), Vec::new()),
            last: Mutex::new(String::new()),
        })
    }

    #[tokio::test]
    async fn running_the_backfill_reads_the_summary_it_prints() {
        let shell = stub(Some(0), SUMMARY);
        let command = BackfillCommand {
            machine: Some("zbook".to_owned()),
            out_dir: Some(PathBuf::from("/wr/zbook")),
            ..BackfillCommand::new("/plugins/autosched-work-report/src/backfill.ts")
        };

        let run = run_backfill(shell.as_ref(), &command)
            .await
            .expect("the run succeeds");

        assert_eq!(run.markers, 356);
        assert_eq!(
            *shell.last.lock().unwrap(),
            "bun run '/plugins/autosched-work-report/src/backfill.ts' --out '/wr/zbook' --machine 'zbook'"
        );
    }

    #[tokio::test]
    async fn a_backfill_that_failed_is_an_error_that_keeps_its_message() {
        let shell = stub(Some(1), "error: database not found: /nope/opencode.db\n");
        let error = run_backfill(
            shell.as_ref(),
            &BackfillCommand::new("/plugins/autosched-work-report/src/backfill.ts"),
        )
        .await
        .expect_err("a failed command is an error");
        assert!(
            error.to_string().contains("exited with status 1"),
            "{error}"
        );

        // A command that succeeded but said nothing we understand is an error
        // too: no summary is never "an empty backfill".
        let shell = stub(Some(0), "starting…\n");
        let error = run_backfill(
            shell.as_ref(),
            &BackfillCommand::new("/plugins/autosched-work-report/src/backfill.ts"),
        )
        .await
        .expect_err("a run without a summary cannot be trusted");
        assert!(error.to_string().contains("no summary"), "{error}");
    }
}
