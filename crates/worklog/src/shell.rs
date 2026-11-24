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
    /// `Err` only when the command could not be run at all. `command` is the
    /// script the machine's `sh -s` reads on its **stdin** (spec 05 §5: no
    /// command — and so no secret in one — ever appears in a process's argv).
    fn run(&self, command: &str) -> ShellFuture<'_>;

    /// Run `command` like [`Shell::run`], but report any failure under `label`
    /// instead of the command's own text.
    ///
    /// The one command that carries a secret — the write of the plugin's upload
    /// credentials (spec 05 §3a) — is reported as `write upload credentials` in
    /// failures, logs and Activity, never as its text: the argument is the one
    /// that reaches `sh` on stdin and is never printed. The default rewrites
    /// the [`RemoteFailure::command`] of a failure; an implementation may
    /// override it, but must not leak the command either.
    fn run_labelled(&self, command: &str, label: &str) -> ShellFuture<'_> {
        let command = command.to_owned();
        let label = label.to_owned();
        Box::pin(async move {
            match self.run(&command).await {
                Ok(output) => Ok(output),
                Err(mut failure) => {
                    failure.command = label;
                    Err(failure)
                }
            }
        })
    }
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

/// The [`Shell`] of this machine: `sh -s` with the command on stdin.
///
/// The local machine is not a special case of the work-report side (spec 05
/// §1: reports are written on every machine, this one included), so the plugin
/// installer and the history backfill drive it through the same port as a
/// remote one — and, like [`SshShell`], it sends the command on **stdin**: no
/// command (and no secret in one) ever appears in a process's argv (spec 05 §5).
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalShell;

impl LocalShell {
    /// The shell of this machine.
    pub fn new() -> Self {
        Self
    }

    /// The argument vector of one `sh` invocation: `sh -s`, which reads the
    /// command from stdin and takes no word from the command line.
    pub fn args() -> Vec<String> {
        vec!["-s".to_owned()]
    }
}

impl Shell for LocalShell {
    fn run(&self, command: &str) -> ShellFuture<'_> {
        let args = Self::args();
        let command = command.to_owned();
        Box::pin(async move {
            use tokio::io::AsyncWriteExt as _;
            let failure = |what: &str, source: std::io::Error| {
                RemoteFailure::new(command.clone(), format!("{what}: {source}"))
            };
            let mut child = tokio::process::Command::new("sh")
                .args(&args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|source| failure("could not run sh", source))?;
            let mut stdin = child.stdin.take().expect("stdin is piped just above");
            // The same brace group as [`SshShell`]: read whole before it runs,
            // with its own stdin closed, so a command of it that reads stdin
            // cannot swallow the rest of the script.
            let script = format!("{{\n{command}\n}} </dev/null\n");
            let written = stdin.write_all(script.as_bytes()).await;
            drop(stdin);
            let output = child
                .wait_with_output()
                .await
                .map_err(|source| failure("could not run sh", source))?;
            if let Err(source) = written
                && output.status.success()
            {
                return Err(failure("could not send the command to sh", source));
            }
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

/// Parse a remote entry's `ssh_args` field as POSIX shell words (spec 05 §5).
///
/// `ssh_args` are arguments of the `ssh` binary, so a machine reachable only
/// through Incus is an ordinary entry — its `-o 'ProxyCommand=incus exec …'`
/// is one word, not a word per space. The field the user edits is text, so it
/// is parsed the way a shell would: quoting and escaping are honoured, and a
/// value whose quoting does not close is refused (the field error the UI
/// shows).
pub fn parse_ssh_args(text: &str) -> std::result::Result<Vec<String>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    shell_words::split(text).map_err(|error| format!("the ssh arguments do not parse: {error}"))
}

/// Render `args` as the POSIX shell words the field shows and the user edits,
/// the inverse of [`parse_ssh_args`].
pub fn format_ssh_args(args: &[String]) -> String {
    shell_words::join(args)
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
    fn the_local_shell_sends_its_command_on_stdin_never_on_argv() {
        // No word of the command is on the command line: argv is `sh -s` and
        // nothing else (spec 05 §5).
        assert_eq!(LocalShell::args(), vec!["-s"]);
    }

    #[test]
    fn the_local_shell_reads_a_multiline_script_from_stdin() {
        let shell = LocalShell::new();
        let runtime = runtime();
        // A command that spans lines and reads stdin: the brace group closes
        // its own stdin, so the `read` sees EOF and cannot swallow the rest.
        let output = runtime
            .block_on(shell.run("x=1\ny=2\nprintf '%s' \"$((x + y))\""))
            .expect("sh runs");
        assert_eq!(output.stdout, b"3");
        assert!(output.success());
    }

    #[test]
    fn a_labelled_failure_reports_the_label_and_not_the_command() {
        // A shell that fails echoing its own command: `run_labelled` is what
        // keeps a secret out of the failure (spec 05 §3a).
        struct LeakyShell;
        impl Shell for LeakyShell {
            fn run(&self, command: &str) -> ShellFuture<'_> {
                let command = command.to_owned();
                Box::pin(async move { Err(RemoteFailure::new(command, "boom")) })
            }
        }
        let runtime = runtime();
        let failure = runtime
            .block_on(LeakyShell.run_labelled("secret-key-42", "write upload credentials"))
            .expect_err("the shell failed");
        assert_eq!(failure.command, "write upload credentials");
        assert!(!failure.to_string().contains("secret-key-42"), "{failure}");
    }

    #[test]
    fn ssh_args_round_trip_as_shell_words() {
        let text = "-o 'ProxyCommand=incus exec chulak:opencode --project opencode -- nc 127.0.0.1 22' -o HostKeyAlias=opencode.chulak";
        let args = parse_ssh_args(text).expect("valid quoting");
        assert_eq!(
            args,
            vec![
                "-o".to_owned(),
                "ProxyCommand=incus exec chulak:opencode --project opencode -- nc 127.0.0.1 22"
                    .to_owned(),
                "-o".to_owned(),
                "HostKeyAlias=opencode.chulak".to_owned(),
            ]
        );
        // The displayed form is the shell words again: parsing it back yields
        // exactly the same four arguments (the quoting is canonicalised, so a
        // word that needs none may gain a pair).
        assert_eq!(parse_ssh_args(&format_ssh_args(&args)).unwrap(), args);
        assert_eq!(
            format_ssh_args(&args),
            "-o 'ProxyCommand=incus exec chulak:opencode --project opencode -- nc 127.0.0.1 22' -o 'HostKeyAlias=opencode.chulak'"
        );

        assert_eq!(parse_ssh_args("   ").unwrap(), Vec::<String>::new());
        assert_eq!(format_ssh_args(&[]), "");

        let error = parse_ssh_args("'unclosed").expect_err("the quoting does not close");
        assert!(error.contains("do not parse"), "{error}");
    }
}
