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
    BackfillCommand, LocalShell, Shell, SshShell, backfill_script, plugin_backup_root, plugin_dir,
    work_reports_root,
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

    /// The directory the plugin is installed into on this machine
    /// (spec 05 §3).
    pub fn plugin_dir(&self, config_dir: &Path) -> String {
        match self {
            Machine::Local => plugin_dir(config_dir).display().to_string(),
            // A remote machine keeps its own home, so its path goes through
            // that machine's shell unexpanded.
            Machine::Remote(_) => autosched_worklog::REMOTE_PLUGIN_DIR.to_owned(),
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
    pub fn backfill(&self, config_dir: &Path, data_dir: &Path, machine: &str) -> BackfillCommand {
        let out_dir = match self {
            Machine::Local => work_reports_root(data_dir, machine).display().to_string(),
            // A remote entry names the directory its reports live in.
            Machine::Remote(remote) => remote.path.clone(),
        };
        BackfillCommand {
            script: backfill_script(Path::new(&self.plugin_dir(config_dir))),
            db_path: None,
            out_dir: Some(PathBuf::from(out_dir)),
            since: None,
            machine: Some(machine.to_owned()),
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

#[cfg(any(test, feature = "test-support"))]
mod fake {
    use super::*;

    use std::collections::{BTreeMap, HashMap};
    use std::sync::Mutex;

    use autosched_worklog::{CommandOutput, ShellFuture};

    /// The answer of a machine that holds no plugin (the protocol of
    /// `autosched_worklog::installed_plugin_version`).
    const NO_PLUGIN: &str = autosched_worklog::NO_PLUGIN_MARKER;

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
    /// It knows the commands `autosched_worklog` builds — that is what makes
    /// it worth having: a test asserts the exact sequence *and* sees the
    /// machine's state change (an install really writes its `package.json`
    /// here, so the version read back is the installed one).
    pub struct FakeShell {
        files: Mutex<BTreeMap<String, Vec<u8>>>,
        /// Every command, in order.
        commands: Mutex<Vec<String>>,
        /// The summary `bun run backfill.ts` prints.
        summary: Mutex<String>,
        /// When set, every command fails with this (an unreachable machine).
        unreachable: Mutex<Option<String>>,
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
                summary: Mutex::new(SUMMARY.to_owned()),
                unreachable: Mutex::new(None),
            }
        }

        /// Put `contents` at `path`, as an installation or a report file would.
        pub fn write(&self, path: &str, contents: &[u8]) {
            self.files
                .lock()
                .expect("fake machine files")
                .insert(path.to_owned(), contents.to_vec());
        }

        /// What is at `path` right now.
        pub fn read(&self, path: &str) -> Option<Vec<u8>> {
            self.files
                .lock()
                .expect("fake machine files")
                .get(path)
                .cloned()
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
        fn interpret(&self, command: &str) -> Result<CommandOutput, String> {
            if let Some(rest) = command.strip_prefix("cat ") {
                let (path, _) = word(rest).ok_or("the cat argument is empty")?;
                return Ok(match self.read(&path) {
                    Some(contents) => CommandOutput::ok_text(contents),
                    // The protocol of `installed_plugin_version`: a machine
                    // without the plugin prints the marker (the `printf` of
                    // the `||` succeeds, so the command exits 0).
                    None => CommandOutput::ok_text(NO_PLUGIN.as_bytes().to_vec()),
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
            if let Some((dir, backup)) = backup_command(command) {
                if !self.has_prefix(&backup) {
                    self.copy_tree(&format!("{dir}/"), &format!("{backup}/"));
                }
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            if command.starts_with("mkdir -p ") {
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            if command.starts_with("bun run ") {
                let summary = self.summary.lock().expect("fake machine summary").clone();
                return Ok(CommandOutput::ok_text(summary));
            }
            if command.starts_with("cd ") && command.ends_with(" && bun install") {
                return Ok(CommandOutput::ok_text(Vec::new()));
            }
            Err(format!("unexpected command: {command}"))
        }

        /// Whether anything in the machine starts with `prefix`.
        fn has_prefix(&self, prefix: &str) -> bool {
            self.files
                .lock()
                .expect("fake machine files")
                .keys()
                .any(|path| path.starts_with(prefix))
        }

        /// Copy every file under `from` to `to`.
        fn copy_tree(&self, from: &str, to: &str) {
            let copied: Vec<(String, Vec<u8>)> = self
                .files
                .lock()
                .expect("fake machine files")
                .iter()
                .filter_map(|(path, contents)| {
                    path.strip_prefix(from)
                        .map(|rest| (format!("{to}{rest}"), contents.clone()))
                })
                .collect();
            let mut files = self.files.lock().expect("fake machine files");
            for (path, contents) in copied {
                files.insert(path, contents);
            }
        }
    }

    impl Shell for FakeShell {
        fn run(&self, command: &str) -> ShellFuture<'_> {
            let output = self.respond(command);
            Box::pin(async move { Ok(output) })
        }
    }

    /// The `mkdir -p … && { [ -e … ] || cp -r … …; }` of the installer:
    /// `(the directory copied from, its backup)`.
    fn backup_command(command: &str) -> Option<(String, String)> {
        let rest = command.split_once("|| cp -r ")?.1;
        let (from, rest) = word(rest)?;
        let (to, _) = word(&rest)?;
        Some((from, to))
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
        /// (`docs/spec/09-testing.md`): this machine already holds the plugin
        /// this build installs, so the Settings window shows a real installed
        /// state — the *same* files the installer would write.
        pub fn demo(config_dir: &Path) -> Self {
            let machines = Self::new();
            let shell = machines.shell(&Machine::Local);
            let dir = Machine::Local.plugin_dir(config_dir);
            for (path, bytes) in autosched_worklog::PluginSource::bundled().files() {
                shell.write(&format!("{dir}/{path}"), bytes);
            }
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
