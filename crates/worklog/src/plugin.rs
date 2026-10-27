//! Installing the OpenCode work-report plugin on a machine
//! (`docs/spec/05-work-reports.md` §3).
//!
//! Settings › Work reports › **Install plugin** copies the plugin this build
//! carries onto this machine or onto one of the configured remote ones, and
//! runs `bun install` there. OpenCode discovers plugin package directories
//! under its config directory by itself (verified against the V2 documentation
//! when the plugin landed, `plugins/work-report/README.md`), so the installer
//! touches **nothing** outside
//! `<config dir>/opencode/plugins/autosched-work-report`:
//!
//! * the files it writes are the plugin's own (`package.json`, `bun.lock`,
//!   `src/**`), one shell command per file, each with the full text — so
//!   running it twice leaves the same machine in the same state;
//! * an installation it is about to replace is copied to
//!   [`plugin_backup_root`] first, once per version that was there;
//! * it never edits `opencode.json`, so there is no user file to back up and
//!   no comment-preserving JSONC editing to get wrong.
//!
//! Everything goes through [`Shell`], so the local machine and a remote one
//! take exactly the same path — and a test can watch the commands.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::shell::{Shell, quote, shell_path};

/// The plugin's directory name inside `<config dir>/opencode/plugins`
/// (spec 05 §3).
pub const PLUGIN_DIR_NAME: &str = "autosched-work-report";

/// The plugin directory of a machine whose config directory is `config_dir`.
pub fn plugin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("opencode/plugins").join(PLUGIN_DIR_NAME)
}

/// Where the installs we replace are kept: `<data dir>/autosched/plugin-backups`
/// (outside the config directory, so OpenCode never loads a backup as a plugin).
pub fn plugin_backup_root(data_dir: &Path) -> PathBuf {
    data_dir.join("autosched/plugin-backups")
}

/// The plugin directory of a remote machine (spec 05 §3); `~` is expanded by
/// that machine's shell, which is the only one that knows its home.
pub const REMOTE_PLUGIN_DIR: &str = "~/.config/opencode/plugins/autosched-work-report";

/// [`plugin_backup_root`] of a remote machine, with its `~` unexpanded.
pub const REMOTE_PLUGIN_BACKUP_ROOT: &str = "~/.local/share/autosched/plugin-backups";

/// Printed by [`installed_plugin_version`] when the machine holds no plugin:
/// the one answer that is neither a version nor a failure.
pub const NO_PLUGIN_MARKER: &str = "autosched-no-plugin";

/// The files of one plugin build: path relative to the plugin directory, and
/// the bytes of that file (spec 05 §3).
///
/// The application carries one with [`PluginSource::bundled`]; a test builds a
/// small one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginSource {
    files: Vec<(String, Vec<u8>)>,
}

impl PluginSource {
    /// A source of `files`, failing when it holds no `package.json` with a
    /// version: what is being installed has to say what it is.
    pub fn new(mut files: Vec<(String, Vec<u8>)>) -> Result<Self> {
        files.sort_by(|left, right| left.0.cmp(&right.0));
        let source = Self { files };
        source.version()?;
        Ok(source)
    }

    /// The plugin the application carries (spec 05 §3): the runtime files of
    /// `plugins/work-report`, embedded at build time.
    pub fn bundled() -> Self {
        let files = BUNDLED_FILES
            .iter()
            .map(|(path, bytes)| ((*path).to_owned(), (*bytes).to_vec()))
            .collect();
        Self::new(files).expect("the bundled plugin carries a valid package.json")
    }

    /// The plugin's own version (`package.json`).
    pub fn version(&self) -> Result<String> {
        let package = self
            .file("package.json")
            .ok_or_else(|| Error::Plugin("the plugin has no package.json".to_owned()))?;
        package_version(package)
    }

    /// The bytes of one file of the plugin.
    pub fn file(&self, path: &str) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|(name, _)| name == path)
            .map(|(_, bytes)| bytes.as_slice())
    }

    /// Every file, in path order.
    pub fn files(&self) -> &[(String, Vec<u8>)] {
        &self.files
    }

    /// The distinct directories the files go into, in path order.
    fn directories(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for (path, _) in &self.files {
            if let Some(parent) = path.rsplit_once('/').map(|(parent, _)| parent)
                && !out.contains(&parent)
            {
                out.push(parent);
            }
        }
        out
    }
}

/// What one install did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallReport {
    /// The version now installed, as the machine reports it.
    pub version: String,
    /// Files written.
    pub files: usize,
    /// Where the installation it replaced was kept, when there was one.
    pub backup: Option<String>,
}

/// Install `source` at `dir` on the machine behind `shell` (spec 05 §3).
///
/// `backup_root` is where an installation this one replaces is copied
/// ([`plugin_backup_root`], or [`REMOTE_PLUGIN_BACKUP_ROOT`] on a remote).
/// Both are shell paths: a leading `~` is expanded by the machine's own shell.
///
/// Fails when the machine cannot be reached, when a file cannot be written,
/// when `bun install` fails (its own message is kept), or when the installed
/// plugin does not report the version that was installed.
pub async fn install_plugin(
    shell: &dyn Shell,
    dir: &str,
    source: &PluginSource,
    backup_root: &str,
) -> Result<InstallReport> {
    let installed = installed_plugin_version(shell, dir).await?;
    let mut report = InstallReport {
        version: String::new(),
        files: source.files().len(),
        backup: None,
    };

    // 1. Keep the installation this one replaces — its version, once — before
    // writing over it. Re-running the installer over the same version writes
    // the same files, so there is nothing to preserve: the install is the
    // source of truth.
    if let Some(previous) = &installed
        && *previous != source.version()?
    {
        let backup = format!("{backup_root}/{PLUGIN_DIR_NAME}-{previous}");
        let command = format!(
            "mkdir -p {root} && {{ [ -e {backup} ] || cp -r {dir} {backup}; }}",
            root = shell_path(backup_root),
            backup = shell_path(&backup),
            dir = shell_path(dir),
        );
        run(shell, &command).await?;
        report.backup = Some(backup);
    }

    // 2. Write the files: the directories in one command, then one command per
    // file. A file that is already current is rewritten with the same bytes —
    // the same state, and one command less to get wrong.
    let mut mkdir = format!("mkdir -p {}", shell_path(dir));
    for directory in source.directories() {
        mkdir.push(' ');
        mkdir.push_str(&shell_path(&format!("{dir}/{directory}")));
    }
    run(shell, &mkdir).await?;

    for (path, bytes) in source.files() {
        let text = String::from_utf8(bytes.clone()).map_err(|error| {
            Error::Plugin(format!("the plugin file {path:?} is not UTF-8: {error}"))
        })?;
        let command = format!(
            "printf %s {} > {}",
            quote(&text),
            shell_path(&format!("{dir}/{path}"))
        );
        run(shell, &command).await?;
    }

    // 3. The plugin's dependency (`@opencode/plugin`) has to be installed on
    // that machine.
    let command = format!("cd {} && bun install", shell_path(dir));
    run(shell, &command).await?;

    // 4. What is installed is what the command line reports, not what we hoped.
    let source_version = source.version()?;
    match installed_plugin_version(shell, dir).await? {
        Some(version) if version == source_version => report.version = version,
        Some(version) => {
            return Err(Error::Plugin(format!(
                "{dir} reports version {version} after installing {source_version}"
            )));
        }
        None => {
            return Err(Error::Plugin(format!(
                "{dir} holds no package.json after installing {source_version}"
            )));
        }
    }
    Ok(report)
}

/// The version of the plugin installed at `dir` on the machine behind `shell`,
/// or `None` when that machine holds no plugin there (spec 05 §3, spec 12 §2).
///
/// Fails when the machine cannot be asked (an ssh that does not connect is a
/// failure, never "no plugin"), or when what is there is not a plugin.
pub async fn installed_plugin_version(shell: &dyn Shell, dir: &str) -> Result<Option<String>> {
    let command = format!(
        "cat {file} 2>/dev/null || printf %s {marker}",
        file = shell_path(&format!("{dir}/package.json")),
        marker = quote(NO_PLUGIN_MARKER),
    );
    let output = run(shell, &command).await?;
    if output == NO_PLUGIN_MARKER {
        return Ok(None);
    }
    Ok(Some(package_version(output.as_bytes())?))
}

/// Run `command` and return its stdout as text, failing with what the command
/// said when it did not succeed.
async fn run(shell: &dyn Shell, command: &str) -> Result<String> {
    let output = shell.run(command).await?;
    Ok(output.text(command)?)
}

/// The `version` of a `package.json`.
fn package_version(package: &[u8]) -> Result<String> {
    let json: serde_json::Value = serde_json::from_slice(package)
        .map_err(|error| Error::Plugin(format!("the plugin's package.json is invalid: {error}")))?;
    json.get("version")
        .and_then(serde_json::Value::as_str)
        .filter(|version| !version.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| Error::Plugin("the plugin's package.json has no version".to_owned()))
}

/// The files of the plugin this build carries (`build.rs`).
mod bundled {
    include!(concat!(env!("OUT_DIR"), "/bundled_plugin.rs"));
}
use bundled::BUNDLED_FILES;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::shell::CommandOutput;
    use std::sync::{Arc, Mutex};

    /// A shell that runs the commands it is given through `sh` and records
    /// them: the installer's real behaviour, still observable.
    struct RecordingShell {
        commands: Mutex<Vec<String>>,
    }

    impl Shell for RecordingShell {
        fn run(&self, command: &str) -> crate::shell::ShellFuture<'_> {
            self.commands
                .lock()
                .expect("the recorder is not poisoned")
                .push(command.to_owned());
            let command = command.to_owned();
            Box::pin(async move {
                let output = tokio::process::Command::new("sh")
                    .args(["-c", &command])
                    .output()
                    .await
                    .expect("sh runs");
                Ok(CommandOutput::new(
                    output.status.code(),
                    output.stdout,
                    output.stderr,
                ))
            })
        }
    }

    /// A shell that answers every command with a fixed output.
    struct FixedShell(CommandOutput);

    impl Shell for FixedShell {
        fn run(&self, _command: &str) -> crate::shell::ShellFuture<'_> {
            let output = self.0.clone();
            Box::pin(async move { Ok(output) })
        }
    }

    fn source(version: &str) -> PluginSource {
        PluginSource::new(vec![
            (
                "package.json".to_owned(),
                format!("{{\"name\":\"autosched-work-report\",\"version\":\"{version}\"}}\n")
                    .into_bytes(),
            ),
            (
                "src/index.ts".to_owned(),
                b"export const ok = \"it's $fine `here`\";\n".to_vec(),
            ),
        ])
        .expect("a valid source")
    }

    /// A recording shell and an empty directory to install into.
    fn fixture() -> (Arc<RecordingShell>, tempfile::TempDir) {
        let shell = Arc::new(RecordingShell {
            commands: Mutex::new(Vec::new()),
        });
        (shell, tempfile::TempDir::new().expect("a temp dir"))
    }

    /// The commands the shell was given, in order.
    fn commands(shell: &RecordingShell) -> Vec<String> {
        shell
            .commands
            .lock()
            .expect("the recorder is not poisoned")
            .clone()
    }

    #[tokio::test]
    async fn installing_writes_the_files_and_runs_bun_install() {
        let (shell, root) = fixture();
        let dir = root.path().join(PLUGIN_DIR_NAME);
        let backup_root = root.path().join("backups");

        let report = install_plugin(
            shell.as_ref(),
            &dir.display().to_string(),
            &source("1.2.3"),
            &backup_root.display().to_string(),
        )
        .await
        .expect("the install succeeds");

        assert_eq!(report.version, "1.2.3");
        assert_eq!(report.files, 2);
        assert_eq!(report.backup, None, "there was nothing to replace");
        assert_eq!(
            std::fs::read_to_string(dir.join("src/index.ts")).unwrap(),
            "export const ok = \"it's $fine `here`\";\n",
            "the file survived the shell"
        );

        let commands = commands(&shell);
        assert!(
            commands[0].contains("cat ") && commands[0].contains("autosched-no-plugin"),
            "the first thing it does is ask what is there: {commands:?}"
        );
        assert!(
            commands.contains(&format!("cd '{}' && bun install", dir.display())),
            "the dependencies are installed where the plugin went: {commands:?}"
        );
        assert!(
            commands
                .iter()
                .any(|command| command.starts_with("mkdir -p")),
            "{commands:?}"
        );
    }

    #[tokio::test]
    async fn installing_over_another_version_keeps_it() {
        let (shell, root) = fixture();
        let dir = root.path().join(PLUGIN_DIR_NAME);
        let backup_root = root.path().join("backups");
        let target = dir.display().to_string();

        install_plugin(
            shell.as_ref(),
            &target,
            &source("0.9.0"),
            &backup_root.display().to_string(),
        )
        .await
        .unwrap();
        // A file the new version does not carry stays where it is: the backup
        // is what says how the machine looked before.
        std::fs::write(dir.join("src/old.ts"), b"old\n").unwrap();

        let report = install_plugin(
            shell.as_ref(),
            &target,
            &source("1.0.0"),
            &backup_root.display().to_string(),
        )
        .await
        .unwrap();

        assert_eq!(report.version, "1.0.0");
        let backup = report.backup.expect("the previous install was kept");
        assert_eq!(
            std::fs::read_to_string(Path::new(&backup).join("package.json")).unwrap(),
            "{\"name\":\"autosched-work-report\",\"version\":\"0.9.0\"}\n"
        );
        assert!(
            Path::new(&backup).join("src/old.ts").is_file(),
            "the backup is the whole directory"
        );
        assert_eq!(
            installed_plugin_version(shell.as_ref(), &target)
                .await
                .unwrap()
                .as_deref(),
            Some("1.0.0")
        );

        // Installing the same version again backs nothing up: it writes the
        // same files, so there is nothing to preserve.
        let again = install_plugin(
            shell.as_ref(),
            &target,
            &source("1.0.0"),
            &backup_root.display().to_string(),
        )
        .await
        .unwrap();
        assert_eq!(again.backup, None);
        assert_eq!(
            std::fs::read_dir(&backup_root).unwrap().count(),
            1,
            "one backup per version that was replaced"
        );
    }

    #[tokio::test]
    async fn nothing_outside_the_plugin_directory_is_written() {
        let (shell, root) = fixture();
        let dir = root.path().join(PLUGIN_DIR_NAME);
        install_plugin(
            shell.as_ref(),
            &dir.display().to_string(),
            &source("1.0.0"),
            &root.path().join("backups").display().to_string(),
        )
        .await
        .unwrap();

        let written: Vec<String> = walk(root.path())
            .into_iter()
            .map(|path| {
                path.strip_prefix(root.path())
                    .unwrap()
                    .display()
                    .to_string()
            })
            .collect();
        assert!(
            written.iter().all(|path| path.starts_with(PLUGIN_DIR_NAME)),
            "the installer wrote {written:?}"
        );
    }

    #[tokio::test]
    async fn a_machine_that_cannot_be_asked_is_an_error_not_a_missing_plugin() {
        let unreachable = FixedShell(CommandOutput::new(
            Some(255),
            Vec::new(),
            b"ssh: connect to host laptop: Connection refused".to_vec(),
        ));

        let error = installed_plugin_version(&unreachable, "/somewhere")
            .await
            .expect_err("an unreachable machine is not an empty one");
        let message = error.to_string();
        assert!(message.contains("Connection refused"), "{message}");
    }

    #[test]
    fn the_bundled_plugin_is_what_this_workspace_has() {
        let source = PluginSource::bundled();
        assert_eq!(source.version().unwrap(), read_package_version());
        assert!(source.file("src/index.ts").is_some());
        assert!(source.file("src/backfill.ts").is_some());
        assert!(source.file("bun.lock").is_some());
        assert!(
            source.file("README.md").is_none() && source.file("test/helpers.ts").is_none(),
            "only the files a machine needs at runtime are installed"
        );
    }

    /// The version in `plugins/work-report/package.json`, read from the
    /// workspace (the build script embeds the same file).
    fn read_package_version() -> String {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/work-report/package.json");
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        json["version"].as_str().unwrap().to_owned()
    }

    #[test]
    fn a_source_without_a_readable_version_is_refused() {
        let error = PluginSource::new(vec![("src/index.ts".to_owned(), b"x".to_vec())])
            .expect_err("a plugin has a package.json");
        assert!(error.to_string().contains("package.json"), "{error}");

        let error = PluginSource::new(vec![("package.json".to_owned(), b"{oops".to_vec())])
            .expect_err("a package.json parses");
        assert!(error.to_string().contains("invalid"), "{error}");
    }

    #[test]
    fn the_plugin_directory_follows_the_spec() {
        assert_eq!(
            plugin_dir(Path::new("/home/remys/.config")),
            PathBuf::from("/home/remys/.config/opencode/plugins/autosched-work-report")
        );
        assert_eq!(
            plugin_backup_root(Path::new("/home/remys/.local/share")),
            PathBuf::from("/home/remys/.local/share/autosched/plugin-backups")
        );
        assert_eq!(
            REMOTE_PLUGIN_DIR,
            "~/.config/opencode/plugins/autosched-work-report"
        );
    }

    /// Every file under `dir`, recursively.
    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
        out
    }
}
