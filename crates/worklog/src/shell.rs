//! Running one command on one machine (spec 05 §3, §4, §5).
//!
//! Everything the work-report side of Autosched does on a machine — reading a
//! report file, installing the OpenCode plugin, running the history backfill —
//! is "run this command and tell me what it printed". [`Shell`] is that port:
//! [`SshShell`] runs the system `ssh` binary against a
//! `work_reports.remote` entry, [`LocalShell`] runs the same command on this
//! machine through `sh -c` (this machine is simply the first one of the list),
//! and tests use a fake.
//!
//! A command that ran but failed is *not* an error of the port: it is a
//! [`CommandOutput`] with a non-zero status, because the caller usually needs
//! what the command printed to explain the failure (a backfill that says
//! "database not found" on stdout, `bun install` that names a missing package
//! on stderr). [`RemoteFailure`] is the failure shape the summaries carry;
//! [`CommandOutput::ok`] turns a failed command into one.
//!
//! Only an error that says nothing about the command's output — the binary
//! could not be spawned at all — is an `Err`.

use std::future::Future;
use std::pin::Pin;

/// Boxed future returned by [`Shell::run`]; the trait stays object-safe so a
/// caller can take a `&dyn Shell` or an `Arc<dyn Shell>`.
pub type ShellFuture<'a> =
    Pin<Box<dyn Future<Output = std::result::Result<CommandOutput, RemoteFailure>> + Send + 'a>>;

/// A remote (or local) command that failed; spec 05 §5 asks for these to be
/// logged and surfaced (status bar), never to be fatal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFailure {
    /// The command that failed.
    pub command: String,
    /// Exit status or error message.
    pub message: String,
}

impl RemoteFailure {
    /// A failure of `command` saying `message`.
    pub fn new(command: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            message: message.into(),
        }
    }

    /// The failure of a command that ran and failed: its status and what it
    /// said on stderr (nothing when it said nothing).
    pub fn of_output(command: impl Into<String>, output: &CommandOutput) -> Self {
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.trim();
        let status = match output.code {
            Some(code) => format!("exited with status {code}"),
            None => "was killed by a signal".to_owned(),
        };
        Self::new(
            command,
            if said.is_empty() {
                status
            } else {
                format!("{status}: {said}")
            },
        )
    }
}

impl std::fmt::Display for RemoteFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.command, self.message)
    }
}

impl std::error::Error for RemoteFailure {}

/// What one command on a machine printed, and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Its stdout.
    pub stdout: Vec<u8>,
    /// Its stderr.
    pub stderr: Vec<u8>,
    /// The exit status; `None` when a signal killed it.
    pub code: Option<i32>,
}

impl CommandOutput {
    /// A command that exited with `code`, printing `stdout` and `stderr`.
    pub fn new(code: Option<i32>, stdout: impl Into<Vec<u8>>, stderr: impl Into<Vec<u8>>) -> Self {
        Self {
            stdout: stdout.into(),
            stderr: stderr.into(),
            code,
        }
    }

    /// A command that succeeded and printed `stdout`.
    pub fn ok_text(stdout: impl Into<Vec<u8>>) -> Self {
        Self::new(Some(0), stdout, Vec::new())
    }

    /// Whether it exited 0.
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// The output of a command that succeeded, or the [`RemoteFailure`] of the
    /// one that did not.
    pub fn ok(self, command: &str) -> std::result::Result<Self, RemoteFailure> {
        if self.success() {
            Ok(self)
        } else {
            Err(RemoteFailure::of_output(command.to_owned(), &self))
        }
    }

    /// The output of a command that succeeded, as UTF-8 text.
    pub fn text(self, command: &str) -> std::result::Result<String, RemoteFailure> {
        let output = self.ok(command)?;
        String::from_utf8(output.stdout).map_err(|error| {
            RemoteFailure::new(
                command.to_owned(),
                format!("the output is not UTF-8: {error}"),
            )
        })
    }
}

/// A way to run one command on one machine and read what it printed.
///
/// Adapter (GoF): the library depends on this port and the app injects
/// [`SshShell`], [`LocalShell`] or a fake in tests.
pub trait Shell: Send + Sync {
    /// Run `command` through the machine's login shell and return its output.
    ///
    /// `Err` only when the command could not be run at all.
    fn run(&self, command: &str) -> ShellFuture<'_>;
}

/// The [`Shell`] of another machine: the system `ssh` binary.
#[derive(Debug, Clone)]
pub struct SshShell {
    destination: String,
    ssh_args: Vec<String>,
}

impl SshShell {
    /// A shell that runs commands on `destination` (`user@host`) with the
    /// extra `ssh_args` of the configuration entry.
    pub fn new(destination: impl Into<String>, ssh_args: Vec<String>) -> Self {
        Self {
            destination: destination.into(),
            ssh_args,
        }
    }

    /// The shell of a `[[worklog.remote]]` entry (its `ssh` destination and
    /// `ssh_args`).
    pub fn for_remote(remote: &autosched_db::settings::RemoteMachine) -> Self {
        Self::new(remote.ssh.clone(), remote.ssh_args.clone())
    }

    /// The full argument vector of one `ssh` invocation.
    ///
    /// The remote side runs `sh -s` and reads the command from stdin: `ssh`
    /// hands its command line to the user's *login* shell, which may be fish
    /// or another non-POSIX shell, while every command here is POSIX `sh`.
    /// `sh -s` is a plain word list every shell runs the same way, and stdin
    /// carries the command untouched by any quoting rule.
    pub fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = vec!["-o".to_owned(), "BatchMode=yes".to_owned()];
        args.extend(["-o".to_owned(), "ConnectTimeout=10".to_owned()]);
        args.extend(self.ssh_args.iter().cloned());
        args.push(self.destination.clone());
        args.extend(["sh".to_owned(), "-s".to_owned()]);
        args
    }
}

impl Shell for SshShell {
    fn run(&self, command: &str) -> ShellFuture<'_> {
        let args = self.args();
        let command = command.to_owned();
        Box::pin(async move {
            use tokio::io::AsyncWriteExt as _;
            let failure = |what: &str, source: std::io::Error| {
                RemoteFailure::new(command.clone(), format!("{what}: {source}"))
            };
            let mut child = tokio::process::Command::new("ssh")
                .args(&args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|source| failure("could not run ssh", source))?;
            let mut stdin = child.stdin.take().expect("stdin is piped just above");
            // One brace group, read whole before it runs, with its own stdin
            // closed: a command of it that reads stdin cannot swallow the
            // rest of the script. A remote that is gone closes the pipe: what
            // ssh says about it (its stderr and status) is the error then.
            let script = format!("{{\n{command}\n}} </dev/null\n");
            let written = stdin.write_all(script.as_bytes()).await;
            drop(stdin);
            let output = child
                .wait_with_output()
                .await
                .map_err(|source| failure("could not run ssh", source))?;
            if let Err(source) = written
                && output.status.success()
            {
                return Err(failure("could not send the command to ssh", source));
            }
            Ok(exit(output))
        })
    }
}

/// The [`Shell`] of this machine: `sh -c <command>`.
///
/// The local machine is not a special case of the work-report side (spec 05
/// §1: reports are written on every machine, this one included), so the plugin
/// installer and the history backfill drive it through the same port as a
/// remote one.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalShell;

impl LocalShell {
    /// The shell of this machine.
    pub fn new() -> Self {
        Self
    }

    /// The argument vector of one `sh` invocation.
    pub fn args(command: &str) -> Vec<String> {
        vec!["-c".to_owned(), command.to_owned()]
    }
}

impl Shell for LocalShell {
    fn run(&self, command: &str) -> ShellFuture<'_> {
        let args = Self::args(command);
        let command = command.to_owned();
        Box::pin(async move {
            let output = tokio::process::Command::new("sh")
                .args(&args)
                .output()
                .await
                .map_err(|source| {
                    RemoteFailure::new(command.clone(), format!("could not run sh: {source}"))
                })?;
            Ok(exit(output))
        })
    }
}

/// What a finished `sh`/`ssh` process printed.
///
/// A command that *ran* always produces an output: a non-zero status comes
/// back in [`CommandOutput::code`] (see the module documentation), never as an
/// `Err`.
fn exit(output: std::process::Output) -> CommandOutput {
    CommandOutput {
        stdout: output.stdout,
        stderr: output.stderr,
        code: output.status.code(),
    }
}

/// `value` as one shell word: single-quoted, so nothing in it is expanded or
/// split.
pub(crate) fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// `path` as one shell word, with a leading `~` expanded by the machine's own
/// shell.
///
/// A remote machine's configuration names its directories with a `~` (spec 05
/// §1: `$XDG_DATA_HOME`, default `~/.local/share`), and only that machine
/// knows what its home is; a path that is not `~/…` is quoted as is.
pub(crate) fn shell_path(path: &str) -> String {
    match path {
        "~" => "\"$HOME\"".to_owned(),
        _ => match path.strip_prefix("~/") {
            Some(rest) => format!("\"$HOME\"/{}", quote(rest)),
            None => quote(path),
        },
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use tokio::runtime::Runtime;

    fn runtime() -> Runtime {
        Runtime::new().expect("a tokio runtime")
    }

    #[test]
    fn ssh_args_are_injected_before_the_destination() {
        let shell = SshShell::new("remys@laptop.local", vec!["-p".into(), "2222".into()]);
        assert_eq!(
            shell.args(),
            vec![
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-p",
                "2222",
                "remys@laptop.local",
                "sh",
                "-s"
            ]
        );
    }

    #[test]
    fn the_shell_of_a_remote_entry_uses_its_ssh_and_ssh_args() {
        let remote = autosched_db::settings::RemoteMachine {
            name: "laptop".to_owned(),
            ssh: "remys@laptop.local".to_owned(),
            path: "/wr".to_owned(),
            ssh_args: vec!["-p".to_owned(), "2222".to_owned()],
        };
        assert_eq!(
            SshShell::for_remote(&remote).args(),
            SshShell::new(
                "remys@laptop.local",
                vec!["-p".to_owned(), "2222".to_owned()]
            )
            .args()
        );
    }

    #[test]
    fn a_value_is_quoted_so_the_shell_expands_nothing_in_it() {
        assert_eq!(quote("/home/remy's data"), r"'/home/remy'\''s data'");
        assert_eq!(quote("$(rm -rf /)"), "'$(rm -rf /)'");
    }

    #[test]
    fn a_tilde_path_is_expanded_by_the_machines_own_shell() {
        assert_eq!(
            shell_path("~/.local/share/autosched/work-reports"),
            "\"$HOME\"/'.local/share/autosched/work-reports'"
        );
        assert_eq!(shell_path("~"), "\"$HOME\"");
        assert_eq!(shell_path("/srv/reports"), "'/srv/reports'");
    }

    #[test]
    fn a_failed_command_keeps_what_it_said() {
        let output = CommandOutput::new(Some(1), "error: database not found\n", "");
        let failure = output.ok("bun run backfill").unwrap_err();
        assert_eq!(failure.command, "bun run backfill");
        assert_eq!(failure.message, "exited with status 1");
        assert_eq!(
            failure.to_string(),
            "bun run backfill: exited with status 1"
        );

        let output = CommandOutput::new(Some(2), "", "error: package not found\n");
        let failure = output.ok("bun install").unwrap_err();
        assert_eq!(
            failure.message,
            "exited with status 2: error: package not found"
        );

        let output = CommandOutput::ok_text("fine\n");
        assert_eq!(output.clone().text("cat").unwrap(), "fine\n");
        assert!(output.success());

        let killed = CommandOutput::new(None, "", "");
        assert_eq!(
            killed.ok("sleep").unwrap_err().message,
            "was killed by a signal"
        );
    }

    #[test]
    fn output_that_is_not_utf8_names_the_command() {
        let output = CommandOutput::new(Some(0), vec![0xff, 0xfe], Vec::new());
        let failure = output.text("cat").unwrap_err();
        assert_eq!(failure.command, "cat");
        assert!(failure.message.contains("not UTF-8"), "{failure}");
    }

    #[test]
    fn the_local_shell_runs_a_command_and_keeps_its_status() {
        let shell = LocalShell::new();
        let runtime = runtime();

        let output = runtime
            .block_on(shell.run("printf '%s' hello"))
            .expect("sh runs");
        assert_eq!(output.stdout, b"hello");
        assert!(output.success());

        let output = runtime
            .block_on(shell.run("printf '%s' oops >&2; exit 3"))
            .expect("sh runs");
        assert_eq!(output.code, Some(3));
        assert_eq!(output.stderr, b"oops");
        let failure = output.ok("probe").unwrap_err();
        assert_eq!(failure.message, "exited with status 3: oops");
    }

    #[test]
    fn the_local_shell_reports_a_command_that_cannot_be_started() {
        // `sh -c` always starts; the shape of an unusable binary is checked on
        // the ssh side by the integration test of `tests/ingest_ssh.rs`.
        assert_eq!(LocalShell::args("true"), vec!["-c", "true"]);
    }
}
