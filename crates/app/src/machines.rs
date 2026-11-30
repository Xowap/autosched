//! The machines the work-report actions run on
//! (`docs/spec/05-work-reports.md` §3, §4): this one, and every
//! `config.work_reports.remote` entry.
//!
//! Installing the plugin and importing the history are the same operation on
//! every machine, so they take one [`Machine`] and a [`Shell`] — the real one
//! ([`live_shell`]) or, in a test, a [`FakeMachines`] whose shells answer the
//! commands without running anything.
//!
//! Everything here is *paths and shells*: the library
//! (`autosched_worklog::install_plugin`, `…::run_backfill`) owns what the
//! commands are, this module owns where each machine keeps things (its config
//! directory, its data directory, its work-report directory).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use autosched_db::settings::RemoteMachine;
use autosched_worklog::{
    BackfillCommand, LocalShell, PluginOptions, REMOTE_BACKFILL_ROOT, Shell, ShellFuture, SshShell,
    backfill_root, backfill_script, plugin_backup_root, plugin_dir, work_reports_root,
};

/// One machine a work-report action runs on.
#[derive(Clone, Debug, PartialEq)]
pub enum Machine {
    /// This machine.
    Local,
    /// A `config.work_reports.remote` entry.
    Remote(RemoteMachine),
}

impl Machine {
    /// The name the interface shows.
    pub fn label(&self) -> String {
        match self {
            Machine::Local => "this machine".to_owned(),
            Machine::Remote(remote) => remote.name.clone(),
        }
    }

    /// The directory the plugin is configured in on this machine
    /// (spec 05 §3): the OpenCode config directory.
    pub fn config_dir(&self, config_dir: &Path) -> String {
        match self {
            Machine::Local => config_dir.join("opencode").display().to_string(),
            // A remote machine keeps its own home, so its path goes through
            // that machine's shell unexpanded.
            Machine::Remote(_) => "~/.config/opencode".to_owned(),
        }
    }

    /// The name the plugin writes into every event (spec 05 §3 option
    /// `machine`): the name of this machine in Settings, or the remote entry's.
    pub fn machine_name<'a>(&'a self, local: &'a str) -> &'a str {
        match self {
            Machine::Local => local,
            Machine::Remote(remote) => &remote.name,
        }
    }

    /// The directory the plugin is installed into on this machine
    /// (spec 05 §3).
    ///
    /// Only the old installer wrote it; the current one backs it up and removes
    /// it, and the status row reads it as the upgrade state.
    pub fn plugin_dir(&self, config_dir: &Path) -> String {
        match self {
            Machine::Local => plugin_dir(config_dir).display().to_string(),
            Machine::Remote(_) => autosched_worklog::REMOTE_PLUGIN_DIR.to_owned(),
        }
    }

    /// Where the history backfill's sources are written on this machine
    /// (spec 05 §4).
    pub fn backfill_dir(&self, data_dir: &Path, version: &str) -> String {
        match self {
            Machine::Local => backfill_root(data_dir).join(version).display().to_string(),
            Machine::Remote(_) => format!("{REMOTE_BACKFILL_ROOT}/{version}"),
        }
    }

    /// Where an installation this machine replaces is kept (spec 05 §3).
    pub fn plugin_backup_root(&self, data_dir: &Path) -> String {
        match self {
            Machine::Local => plugin_backup_root(data_dir).display().to_string(),
            Machine::Remote(_) => autosched_worklog::REMOTE_PLUGIN_BACKUP_ROOT.to_owned(),
        }
    }

    /// The history backfill of this machine (spec 05 §4).
    ///
    /// The OpenCode database is not passed: the script reads it where OpenCode
    /// puts it, on the machine it runs on (its documented default,
    /// `plugins/work-report/README.md`), so the command is the same on every
    /// machine.
    pub fn backfill(&self, data_dir: &Path, version: &str, machine: &str) -> BackfillCommand {
        BackfillCommand {
            script: backfill_script(Path::new(&self.backfill_dir(data_dir, version))),
            db_path: None,
            out_dir: Some(PathBuf::from(self.reports_root(data_dir, machine))),
            since: None,
            machine: Some(machine.to_owned()),
        }
    }

    /// The options the OpenCode config hands the plugin on this machine
    /// (spec 05 §3): the machine name, its report directory, and its upload
    /// credentials of §3a.
    pub fn plugin_options(
        &self,
        config_dir: &Path,
        data_dir: &Path,
        machine: &str,
    ) -> PluginOptions {
        PluginOptions {
            machine: machine.to_owned(),
            dir: self.reports_root(data_dir, machine),
            credentials: self.upload_credentials_path(config_dir),
        }
    }

    /// The directory this machine's work reports live in (spec 05 §1): the tree
    /// under the data directory on this machine, or the directory a remote
    /// entry names. It is where the backfill writes, where ingestion reads, and
    /// where the loaded plugin writes its heartbeat (spec 05 §3).
    pub fn reports_root(&self, data_dir: &Path, machine: &str) -> String {
        match self {
            Machine::Local => work_reports_root(data_dir, machine).display().to_string(),
            Machine::Remote(remote) => remote.path.clone(),
        }
    }

    /// The file the plugin's upload credentials go into on this machine
    /// (spec 05 §3a): `~/.config/autosched/work-report-upload.json` on a
    /// remote, the local config directory on this one.
    pub fn upload_credentials_path(&self, config_dir: &Path) -> String {
        match self {
            Machine::Local => autosched_worklog::upload_credentials_path(config_dir)
                .display()
                .to_string(),
            Machine::Remote(_) => autosched_worklog::REMOTE_UPLOAD_CREDENTIALS_PATH.to_owned(),
        }
    }
}

/// The shell of `machine`: this one through `sh`, a remote one through `ssh`.
pub fn live_shell(machine: &Machine) -> Arc<dyn Shell> {
    match machine {
        Machine::Local => Arc::new(LocalShell::new()),
        Machine::Remote(remote) => Arc::new(SshShell::for_remote(remote)),
    }
}

/// The shell of `--demo`: a demo runs *no* command on a machine
/// (`docs/spec/09-testing.md` §Demo dataset).
///
/// A demo is a fixture — a throwaway database, a throwaway keyring, its own
/// temporary reports directory — and the one thing it must never do is run a
/// program on the machine it is shown on: a `bun run backfill` there reads the
/// user's *real* OpenCode history and would write reports for tickets the demo
/// has never seen, and an install would reach the user's config directory.
/// Every such command fails, loudly, naming the program it refused to run.
///
/// The demo's machine groups are not drawn either (spec 12 §2): a control that
/// can only fail is not a control (AGENTS.md, "No fake UI").
pub struct DemoShell;

impl Shell for DemoShell {
    fn run(&self, command: &str) -> ShellFuture<'_> {
        // The program the command would run, and nothing else: a work-report
        // command carries the plugin's own source text in its arguments, and an
        // error message is not a place to dump it.
        let program = command
            .split_whitespace()
            .next()
            .unwrap_or("a command")
            .to_owned();
        Box::pin(async move {
            Err(autosched_worklog::RemoteFailure::new(
                program,
                "a demo runs no command on a machine",
            ))
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
mod fake {
    use super::*;

    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::Mutex;

    use autosched_worklog::{CommandOutput, ShellFuture};

    /// The home directory the fake machines expand `"$HOME"` against: the
    /// resolved form of every `~` path of the work-report actions.
    pub const FAKE_HOME: &str = "/home/fake";

    /// The summary the fake `bun run backfill.ts` prints when a test does not
    /// stage one (the shape of `plugins/work-report/src/backfill.ts`).
    pub const SUMMARY: &str = "autosched work-report backfill
  db:            /home/fake/.local/share/opencode/opencode.db
  source:        v2
  out:           /home/fake/.local/share/autosched/work-reports/zbook
  sessions:      42 of 42
  messages:      1200
  markers:       96
  by source:     user_intent=60 linear_tool=36
  files:         12
  top tickets:
    KFF-129      18
    FAH-84       9
";

    /// A machine that runs the work-report commands against a tree it holds in
    /// memory: no `sh`, no `ssh`, no `bun`.
    ///
    /// It answers the two commands the library reads an *answer* from — the
    /// version probe and the file write of the installer — and the rest by
    /// their first words. That is what makes it worth having: a test asserts
    /// the exact command sequence *and* sees the machine's state change (an
    /// install really writes its `package.json` here, so the version read back
    /// is the installed one).
    pub struct FakeShell {
        files: Mutex<BTreeMap<String, Vec<u8>>>,
        /// Every command, in order.
        commands: Mutex<Vec<String>>,
        /// When set, every command fails with this (an unreachable machine).
        unreachable: Mutex<Option<String>>,
        /// The process ids this machine runs (spec 05 §3): what the liveness
        /// probe `read_plugin` asks about answers for them.
        processes: Mutex<BTreeSet<i64>>,
    }

    impl Default for FakeShell {
        fn default() -> Self {
            Self::new()
        }
    }

    impl FakeShell {
        /// An empty machine.
        pub fn new() -> Self {
            Self {
                files: Mutex::new(BTreeMap::new()),
                commands: Mutex::new(Vec::new()),
                unreachable: Mutex::new(None),
                processes: Mutex::new(BTreeSet::new()),
            }
        }

        /// Put `contents` at `path`, as an installation or a report file would.
        pub fn write(&self, path: &str, contents: &[u8]) {
            self.files
                .lock()
                .expect("fake machine files")
                .insert(path.to_owned(), contents.to_vec());
        }

        /// Record that this machine runs the process `pid`, so the liveness
        /// probe of `read_plugin` answers for it (spec 05 §3).
        pub fn runs(&self, pid: i64) {
            self.processes
                .lock()
                .expect("fake machine processes")
                .insert(pid);
        }

        /// What is at `path` right now.
        pub fn read(&self, path: &str) -> Option<Vec<u8>> {
            self.files
                .lock()
                .expect("fake machine files")
                .get(path)
                .cloned()
        }

        /// Copy the file or directory at `from` to `to` (the installer's
        /// `cp`/`cp -r`).
        fn copy_prefix(&self, from: &str, to: &str) {
            let prefix = format!("{from}/");
            let copies: Vec<(String, Vec<u8>)> = {
                let files = self.files.lock().expect("fake machine files");
                files
                    .iter()
                    .filter(|(path, _)| *path == from || path.starts_with(&prefix))
                    .map(|(path, bytes)| (format!("{to}{}", &path[from.len()..]), bytes.clone()))
                    .collect()
            };
            let mut files = self.files.lock().expect("fake machine files");
            for (path, bytes) in copies {
                files.insert(path, bytes);
            }
        }

        /// Remove the file or directory at `path` (the installer's
        /// `rm -rf`).
        fn remove_prefix(&self, path: &str) {
            let prefix = format!("{path}/");
            self.files
                .lock()
                .expect("fake machine files")
                .retain(|candidate, _| candidate != path && !candidate.starts_with(&prefix));
        }

        /// Every command the machine was asked to run, in order.
        pub fn commands(&self) -> Vec<String> {
            self.commands.lock().expect("fake machine commands").clone()
        }

        /// Make every command fail: the machine cannot be reached.
        pub fn unreachable(&self, message: &str) {
            *self.unreachable.lock().expect("fake machine unreachable") = Some(message.to_owned());
        }

        /// What one command answered.
        fn respond(&self, command: &str) -> CommandOutput {
            self.commands
                .lock()
                .expect("fake machine commands")
                .push(command.to_owned());

            if let Some(message) = self.unreachable.lock().expect("fake machine").clone() {
                return CommandOutput::new(
                    Some(255),
                    Vec::new(),
                    format!("ssh: {message}").into_bytes(),
                );
            }
            match self.interpret(command) {
                Ok(output) => output,
                Err(message) => CommandOutput::new(Some(1), Vec::new(), message.into_bytes()),
            }
        }

        /// The machine's answer to one command.
        ///
        /// A command it does not know is an error the caller sees as a failed
        /// command: a machine that answered something unexpected silently would
        /// let a test pass on a command nobody runs any more.
        fn interpret(&self, command: &str) -> Result<CommandOutput, String> {
            // The atomic write of the OpenCode config: the text goes to a
            // temporary file, then the move replaces the config. Both halves
            // are paths the machine models like any other file.
            if let Some(rest) = command.strip_prefix("mv ") {
                let (from, rest) = word(rest).ok_or("the mv has no source")?;
                let (to, _) = word(&rest).ok_or("the mv has no destination")?;
                let contents = self
                    .read(&from)
                    .ok_or_else(|| format!("the mv source {from} does not exist"))?;
                self.remove_prefix(&from);
                self.write(&to, &contents);
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            // `[ -e <backup> ] || cp [-r] <source> <destination>`: the guard
            // the installer puts around what it keeps (spec 05 §3).
            if let Some(rest) = command.strip_prefix("[ -e ") {
                let (guarded, rest) = word(rest).ok_or("the guard has no path")?;
                let rest = rest
                    .trim_start()
                    .strip_prefix("] || cp ")
                    .ok_or("the guard is not followed by a cp")?;
                let rest = rest.strip_prefix("-r ").unwrap_or(rest);
                let (from, rest) = word(rest).ok_or("the cp has no source")?;
                let (to, _) = word(&rest).ok_or("the cp has no destination")?;
                if self.read(&guarded).is_none() {
                    self.copy_prefix(&from, &to);
                }
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            if let Some(rest) = command.strip_prefix("rm -rf ") {
                let (path, _) = word(rest).ok_or("the rm has no path")?;
                self.remove_prefix(&path);
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            if command.starts_with("chmod 600 ") {
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            if let Some(rest) = command.strip_prefix("cat ") {
                let (path, _) = word(rest).ok_or("the cat argument is empty")?;
                return Ok(match self.read(&path) {
                    Some(contents) => CommandOutput::ok_text(contents),
                    // The protocol of the plugin probes (spec 05 §3): a machine
                    // that holds nothing prints the marker the command asked
                    // for (`installed_plugin_version`'s, or the heartbeat's).
                    None => CommandOutput::ok_text(
                        marker(command)
                            .ok_or("the cat command has no `|| printf %s <marker>` fallback")?
                            .into_bytes(),
                    ),
                });
            }
            if let Some(payload) = command.strip_prefix("printf %s ") {
                let (text, rest) = quoted(payload).ok_or("the written text is not quoted")?;
                let rest = rest
                    .trim_start()
                    .strip_prefix("> ")
                    .ok_or("the write has no destination")?;
                let (path, _) = word(rest).ok_or("the write has no destination")?;
                self.write(&path, text.as_bytes());
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            if command.starts_with("mkdir -p ") {
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            // The upload credentials the installer writes (spec 05 §3a): one
            // multi-line script, `umask 077`, a temporary file and a `mv`. The
            // machine records the JSON at the final path, so a test sees what
            // was written.
            if command.starts_with("umask 077") {
                let printf = command
                    .lines()
                    .find(|line| line.starts_with("printf %s "))
                    .ok_or("the credentials script has no printf")?;
                let (payload, _) = quoted(printf.trim_start_matches("printf %s "))
                    .ok_or("the credentials payload is not quoted")?;
                let mv = command
                    .lines()
                    .find(|line| line.starts_with("mv "))
                    .ok_or("the credentials script has no mv")?;
                // `mv <source> <destination>`: the destination is the second
                // word (the source is the temporary file the machine does not
                // model).
                let (_, rest) = word(mv.trim_start_matches("mv ")).ok_or("the mv has no source")?;
                let (target, _) = word(&rest).ok_or("the mv has no destination")?;
                self.write(&target, payload.as_bytes());
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            // The liveness probe of `plugin_running` (spec 05 §3): a machine
            // answers for the pids a test staged as running, and says nothing
            // at all while one of them is there — `kill -0` prints nothing.
            if let Some(rest) = command.strip_prefix("kill -0 ") {
                let (pid, _) = word(rest).ok_or("the kill argument is empty")?;
                let pid: i64 = pid.parse().map_err(|_| format!("not a pid: {pid}"))?;
                let runs = self
                    .processes
                    .lock()
                    .expect("fake machine processes")
                    .contains(&pid);
                let answer = match runs {
                    true => Vec::new(),
                    false => autosched_worklog::PLUGIN_GONE_MARKER.as_bytes().to_vec(),
                };
                return Ok(CommandOutput::ok_text(answer));
            }
            if command.starts_with("bun run ") {
                return Ok(CommandOutput::ok_text(SUMMARY));
            }
            Err(format!("unexpected command: {command}"))
        }
    }

    impl Shell for FakeShell {
        fn run(&self, command: &str) -> ShellFuture<'_> {
            let output = self.respond(command);
            Box::pin(async move { Ok(output) })
        }
    }

    /// A shell word: single-quoted (with `'\''` escapes), `"$HOME"/'…'`, or
    /// bare. Returns it and what follows.
    fn word(input: &str) -> Option<(String, String)> {
        let input = input.trim_start();
        if let Some(rest) = input.strip_prefix("\"$HOME\"") {
            let rest = rest.strip_prefix('/').unwrap_or(rest);
            if rest.is_empty() || rest.starts_with(' ') {
                return Some((FAKE_HOME.to_owned(), rest.to_owned()));
            }
            let (tail, rest) = word(rest)?;
            return Some((format!("{FAKE_HOME}/{tail}"), rest));
        }
        if let Some((value, rest)) = quoted(input) {
            return Some((value, rest));
        }
        let end = input.find(char::is_whitespace).unwrap_or(input.len());
        Some((input[..end].to_owned(), input[end..].to_owned()))
    }

    /// The text a `… || printf %s '<marker>'` fallback prints: the protocol of
    /// the two plugin probes (spec 05 §3).
    fn marker(command: &str) -> Option<String> {
        let (_, after) = command.split_once("|| printf %s ")?;
        quoted(after).map(|(text, _)| text)
    }

    /// A single-quoted shell word, when `input` starts with one.
    fn quoted(input: &str) -> Option<(String, String)> {
        let mut out = String::new();
        let mut rest = input.strip_prefix('\'')?;
        loop {
            let end = rest.find('\'')?;
            out.push_str(&rest[..end]);
            rest = &rest[end + 1..];
            match rest.strip_prefix("\\''") {
                Some(after) => {
                    out.push('\'');
                    rest = after;
                }
                None => return Some((out, rest.to_owned())),
            }
        }
    }

    /// The shells of the fake machines of one test.
    ///
    /// One machine per label ("this machine", a remote's name), created on
    /// first use, so a test can stage a state and then assert on it.
    pub struct FakeMachines {
        shells: Mutex<HashMap<String, Arc<FakeShell>>>,
    }

    impl Default for FakeMachines {
        fn default() -> Self {
            Self::new()
        }
    }

    impl FakeMachines {
        /// Machines that hold nothing.
        pub fn new() -> Self {
            Self {
                shells: Mutex::new(HashMap::new()),
            }
        }

        /// The machines of the demo dataset
        /// (`docs/spec/09-testing.md`): this machine already has the plugin
        /// enabled, so the Settings window shows a real configured state — the
        /// same entry the installer would write.
        pub fn demo(config_dir: &Path) -> Self {
            let machines = Self::new();
            let shell = machines.shell(&Machine::Local);
            let dir = Machine::Local.config_dir(config_dir);
            let config = serde_json::json!({
                "plugins": [{
                    "package": autosched_worklog::PLUGIN_PACKAGE,
                    "options": {},
                }],
            });
            shell.write(
                &format!("{dir}/{}", autosched_worklog::CONFIG_FILE),
                &serde_json::to_vec_pretty(&config).expect("the demo config serialises"),
            );
            machines
        }

        /// The shell of `machine`.
        pub fn shell(&self, machine: &Machine) -> Arc<FakeShell> {
            self.shells
                .lock()
                .expect("fake machines")
                .entry(machine.label())
                .or_default()
                .clone()
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use fake::{FAKE_HOME, FakeMachines, FakeShell};

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::{Path, PathBuf};

    use autosched_worklog::BackfillCommand;

    use super::*;

    /// The commands a demo's work-report actions would run: the installer's
    /// config and source writes, and the history backfill.
    #[tokio::test]
    async fn a_demo_runs_no_command_on_a_machine() {
        let shell = DemoShell;
        let backfill = BackfillCommand {
            script: backfill_script(Path::new(
                "/home/someone/.local/share/autosched/backfill/1.2.3",
            )),
            db_path: None,
            out_dir: Some(PathBuf::from(
                "/home/someone/.local/share/autosched/work-reports",
            )),
            since: None,
            machine: Some("zbook".to_owned()),
        };
        for command in [
            // The one that would run a program on the machine: `bun` reads the
            // user's own OpenCode database.
            autosched_worklog::backfill_command_line(&backfill).as_str(),
            // And the file operations: a demo writes nothing anywhere, not even
            // in the directories its settings name.
            "mkdir -p /home/someone/.config/opencode",
            "printf %s '{\"plugins\":[]}' > /home/someone/.config/opencode/opencode.json",
            "cat /home/someone/.config/opencode/opencode.json 2>/dev/null \
             || printf %s autosched-no-opencode-config",
        ] {
            let failure = shell
                .run(command)
                .await
                .expect_err("a demo runs nothing, and says so");
            assert!(
                failure
                    .message
                    .contains("a demo runs no command on a machine"),
                "{failure}"
            );
            assert!(
                !failure.command.contains("opencode.json") && !command.contains("secret"),
                "the failure names the program, never the command's arguments: {failure}"
            );
        }
    }

    /// The failure names the program the command would have run — and never the
    /// command itself, whose arguments carry the plugin's whole source text.
    #[tokio::test]
    async fn the_refusal_names_the_program_and_not_the_command() {
        let source = "printf %s 'a very long plugin source: bun, ssh, ...' > /tmp/x";
        let failure = DemoShell.run(source).await.expect_err("refused");
        assert_eq!(failure.command, "printf");
        assert!(
            !failure.to_string().contains("very long plugin source"),
            "{failure}"
        );
    }
}
