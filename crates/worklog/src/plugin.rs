//! Enabling the OpenCode work-report plugin on a machine
//! (`docs/spec/05-work-reports.md` §3).
//!
//! Settings › Work reports › **Install plugin** does not copy files and runs
//! no package manager: the plugin is a public package, and OpenCode installs
//! and updates the packages its `plugins` array names. The installer therefore
//! only
//!
//! * adds the plugin entry to the machine's global `opencode.json(c)` —
//!   [`crate::opencode_config`] edits the text so everything the user wrote
//!   stays byte for byte;
//! * writes the **backfill** sources (spec 05 §4) to this application's own data
//!   directory, where `bun run` finds them without a `node_modules`;
//! * keeps and removes the directory the old installer copied the plugin into,
//!   so OpenCode does not load two copies of it.
//!
//! Everything goes through [`Shell`], so the local machine and a remote one
//! take exactly the same path — and a test can watch the commands.
//!
//! Two answers describe a machine (spec 05 §3): the plugin entry in its OpenCode
//! config says *enabled*, and the heartbeat the loaded plugin writes in its
//! work-report root ([`read_plugin`], [`read_heartbeat`]) says *loaded*. An
//! OpenCode process discovers plugins when it starts, so an entry that is added
//! under a running `opencode serve` is never discovered by it: the two answers
//! differ exactly then, which is what makes them worth reading. The heartbeat
//! names the process that wrote it, and [`plugin_running`] asks the same machine
//! whether it still runs — *loaded* and *capturing now* are two different
//! questions, and only the second one is what a user wants to know.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::opencode_config::{self, PluginOptions};
use crate::shell::{Shell, quote, shell_path};

/// The name of the directory the old installer copied the plugin into
/// (`<config dir>/opencode/plugins/autosched-work-report`). No new install
/// writes it; the installer only backs it up and removes it.
pub const PLUGIN_DIR_NAME: &str = "autosched-work-report";

/// The old installer's plugin directory of a machine whose config directory is
/// `config_dir` (spec 05 §3).
pub fn plugin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("opencode/plugins").join(PLUGIN_DIR_NAME)
}

/// Where the installs we replace are kept: `<data dir>/autosched/plugin-backups`
/// (outside the config directory, so OpenCode never loads a backup as a plugin).
pub fn plugin_backup_root(data_dir: &Path) -> PathBuf {
    data_dir.join("autosched/plugin-backups")
}

/// The old installer's plugin directory of a remote machine (spec 05 §3); `~`
/// is expanded by that machine's shell, which is the only one that knows its
/// home.
pub const REMOTE_PLUGIN_DIR: &str = "~/.config/opencode/plugins/autosched-work-report";

/// [`plugin_backup_root`] of a remote machine, with its `~` unexpanded.
pub const REMOTE_PLUGIN_BACKUP_ROOT: &str = "~/.local/share/autosched/plugin-backups";

/// Where the backfill sources go on this machine, inside the data directory
/// (spec 05 §4): `<data dir>/autosched/backfill/<version>/`.
pub fn backfill_root(data_dir: &Path) -> PathBuf {
    data_dir.join("autosched/backfill")
}

/// [`backfill_root`] of a remote machine (its documented XDG default).
pub const REMOTE_BACKFILL_ROOT: &str = "~/.local/share/autosched/backfill";

/// The OpenCode configuration file of a config directory (spec 05 §3).
pub const CONFIG_FILE: &str = "opencode.json";

/// The JSONC form OpenCode also reads; it is edited too, but only while it holds
/// no comments (a JSONC file with comments is refused, with the entry to paste).
pub const CONFIG_FILE_JSONC: &str = "opencode.jsonc";

/// Printed by the config probe when a machine holds no OpenCode config.
const NO_CONFIG_MARKER: &str = "autosched-no-opencode-config";

/// Printed by [`installed_plugin_version`] when a machine holds no plugin:
/// the one answer that is neither a version nor a failure.
pub const NO_PLUGIN_MARKER: &str = "autosched-no-plugin";

/// The files of one plugin build: path relative to the plugin directory, and
/// the bytes of that file (spec 05 §3).
///
/// The application carries one with [`PluginSource::bundled`]; the backfill
/// writes it to the machine's data directory. A test builds a small one.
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

    /// The plugin sources the application carries (spec 05 §3): the runtime
    /// files of `plugins/work-report`, embedded at build time.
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

/// What one install did (spec 05 §3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallReport {
    /// The plugin version this application carries.
    pub version: String,
    /// Backfill files written.
    pub files: usize,
    /// The OpenCode config file that was written.
    pub config: String,
    /// Where the config was kept before this install first changed it, when it
    /// existed.
    pub config_backup: Option<String>,
    /// Where the old copied installation was kept, when there was one.
    pub legacy_backup: Option<String>,
}

/// Enable the plugin in `config_dir` on the machine behind `shell` (spec 05 §3).
///
/// `backfill_dir` is where the sources of the history backfill go (spec 05 §4),
/// `backup_root` where an installation or config this one replaces is kept, and
/// `legacy_dir` the directory the old installer copied the plugin into (backed
/// up and removed — OpenCode would otherwise load two copies).
///
/// Fails when the machine cannot be reached, when its config is not plain JSON
/// (the message carries the entry to add by hand), or when a file cannot be
/// written.
pub async fn install_plugin(
    shell: &dyn Shell,
    config_dir: &str,
    backfill_dir: &str,
    source: &PluginSource,
    options: &PluginOptions,
    backup_root: &str,
    legacy_dir: &str,
) -> Result<InstallReport> {
    let (config, current) = read_config(shell, config_dir).await?;
    let (updated, changed) =
        opencode_config::upsert_plugin(current.as_deref().unwrap_or("{}"), options)?;

    let config_backup = match (changed, &current) {
        (true, Some(_)) => backup_config(shell, &config, backup_root).await?,
        _ => None,
    };
    if changed {
        write_config(shell, &config, &updated).await?;
    }

    let files = write_sources(shell, backfill_dir, source).await?;
    let legacy_backup = remove_legacy_install(shell, legacy_dir, backup_root).await?;

    Ok(InstallReport {
        version: source.version()?,
        files,
        config,
        config_backup,
        legacy_backup,
    })
}

/// The plugin package the OpenCode config of `config_dir` enables, when it
/// enables ours (spec 05 §3, spec 12 §2).
///
/// Fails when the machine cannot be asked, or when its config is not plain
/// JSON: an unreadable config is a fact about the machine, never "no plugin".
pub async fn configured_plugin(shell: &dyn Shell, config_dir: &str) -> Result<Option<String>> {
    let (_, text) = read_config(shell, config_dir).await?;
    match text {
        Some(text) => opencode_config::configured_plugin(&text),
        None => Ok(None),
    }
}

/// The OpenCode config file of `config_dir` and its text, when the machine has
/// one (spec 05 §3).
///
/// `opencode.json` wins over `opencode.jsonc` when a machine has both: it is
/// the file the installer writes when it creates one, and OpenCode reads either.
async fn read_config(shell: &dyn Shell, config_dir: &str) -> Result<(String, Option<String>)> {
    let dir = config_dir.trim_end_matches('/');
    let json = format!("{dir}/{CONFIG_FILE}");
    if let Some(text) = read_or_marker(shell, &json, NO_CONFIG_MARKER).await? {
        return Ok((json, Some(text)));
    }
    let jsonc = format!("{dir}/{CONFIG_FILE_JSONC}");
    if let Some(text) = read_or_marker(shell, &jsonc, NO_CONFIG_MARKER).await? {
        return Ok((jsonc, Some(text)));
    }
    Ok((json, None))
}

/// Keep the config this install first changes (spec 05 §3), once: later
/// installs update the entry they wrote, and the valuable copy is the one from
/// before the application touched the file.
async fn backup_config(
    shell: &dyn Shell,
    config: &str,
    backup_root: &str,
) -> Result<Option<String>> {
    let name = config.rsplit('/').next().unwrap_or(CONFIG_FILE);
    let backup = format!("{backup_root}/{name}.autosched");
    run(shell, &format!("mkdir -p {}", shell_path(backup_root))).await?;
    let command = format!(
        "[ -e {backup} ] || cp {config} {backup}",
        backup = shell_path(&backup),
        config = shell_path(config),
    );
    run(shell, &command).await?;
    // The config may hold the user's tokens: its backup is private too.
    run(shell, &format!("chmod 600 {}", shell_path(&backup))).await?;
    Ok(Some(backup))
}

/// Write `text` to the config `path` on the machine behind `shell`, atomically.
///
/// The command carries the whole config, which may hold the user's tokens, so
/// every failure is reported under a label and never as the command's text
/// (spec 05 §5: no secret in a failure, a log or Activity).
async fn write_config(shell: &dyn Shell, path: &str, text: &str) -> Result<()> {
    let parent = path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or(".");
    run(shell, &format!("mkdir -p {}", shell_path(parent))).await?;
    let temp = format!("{path}.autosched-tmp");
    const LABEL: &str = "write the OpenCode config";
    // The config may hold the user's MCP tokens: the temporary file is private
    // before it replaces the old one, so the new config is never more readable
    // than the data in it (spec 05 §3).
    let command = format!(
        "printf %s {text} > {temp} && chmod 600 {temp}",
        text = quote(text),
        temp = shell_path(&temp),
    );
    let output = shell.run_labelled(&command, LABEL).await?;
    output.ok(LABEL)?;
    run(
        shell,
        &format!(
            "mv {temp} {path}",
            temp = shell_path(&temp),
            path = shell_path(path)
        ),
    )
    .await?;
    Ok(())
}

/// Write the plugin's sources to `dir` on the machine behind `shell`, and
/// return how many files there are (spec 05 §3, §4).
///
/// This is the history backfill's copy, not an installation: the backfill
/// resolves every import from its own directory and the Bun runtime, so it
/// needs no `node_modules` and no package manager.
pub async fn write_sources(shell: &dyn Shell, dir: &str, source: &PluginSource) -> Result<usize> {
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
    Ok(source.files().len())
}

/// Back up and remove the plugin directory the old installer wrote, when the
/// machine still has one (spec 05 §3).
///
/// OpenCode auto-discovers package directories under its `plugins/`, so leaving
/// it there would load the plugin twice — once from the directory and once from
/// the config entry.
async fn remove_legacy_install(
    shell: &dyn Shell,
    dir: &str,
    backup_root: &str,
) -> Result<Option<String>> {
    let Some(version) = installed_plugin_version(shell, dir).await? else {
        return Ok(None);
    };
    let backup = format!("{backup_root}/{PLUGIN_DIR_NAME}-{version}");
    run(shell, &format!("mkdir -p {}", shell_path(backup_root))).await?;
    let command = format!(
        "[ -e {backup} ] || cp -r {dir} {backup}",
        backup = shell_path(&backup),
        dir = shell_path(dir),
    );
    run(shell, &command).await?;
    run(shell, &format!("rm -rf {}", shell_path(dir))).await?;
    Ok(Some(backup))
}

/// The version of the plugin the old installer copied to `dir`, or `None` when
/// the machine holds none (spec 05 §3, spec 12 §2).
///
/// Only the upgrade path and the status row use it now: the install itself is
/// the config entry, and what OpenCode really loaded is the heartbeat.
///
/// Fails when the machine cannot be asked (an ssh that does not connect is a
/// failure, never "no plugin"), or when what is there is not a plugin.
pub async fn installed_plugin_version(shell: &dyn Shell, dir: &str) -> Result<Option<String>> {
    let path = format!("{dir}/package.json");
    match read_or_marker(shell, &path, NO_PLUGIN_MARKER).await? {
        Some(package) => Ok(Some(package_version(package.as_bytes())?)),
        None => Ok(None),
    }
}

/// Run `command` and return its stdout as text, failing with what the command
/// said when it did not succeed.
async fn run(shell: &dyn Shell, command: &str) -> Result<String> {
    let output = shell.run(command).await?;
    Ok(output.text(command)?)
}

/// What one machine holds as the work-report plugin (spec 05 §3): the config
/// entry that enables it, the old copied installation when one is left, and the
/// OpenCode process that loaded it — with whether that process still runs.
///
/// The answers are different questions — "is it enabled?" (the config) and "did
/// an OpenCode really load it, which version, and is it capturing now?" (the
/// heartbeat) — because a plugin that lands while `opencode serve` is already
/// running is never discovered by it: the machine looks configured and captures
/// nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginStatus {
    /// The package the OpenCode config enables, when it enables ours.
    pub configured: Option<String>,
    /// The version the old installer left on the machine, when it did.
    pub legacy: Option<String>,
    /// The OpenCode process that loaded it, when one did.
    pub loaded: Option<LoadedPlugin>,
}

/// The OpenCode process that loaded a machine's plugin, and whether it is still
/// there (spec 05 §3).
///
/// This is what tells *loaded* from *capturing*: an OpenCode that loaded the
/// plugin and then stopped keeps its heartbeat, and the age of `last_seen`
/// alone cannot say whether nothing was captured because nothing happened or
/// because nothing is running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedPlugin {
    /// What the plugin wrote when OpenCode loaded it.
    pub heartbeat: Heartbeat,
    /// Whether the process the heartbeat names still runs, as that machine
    /// answered [`plugin_running`].
    pub running: bool,
}

/// What a loaded plugin writes at `<machine dir>/plugin.json` (spec 05 §3).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Heartbeat {
    /// The version of the plugin the OpenCode process loaded.
    pub version: String,
    /// When OpenCode loaded it.
    pub loaded_at: DateTime<Utc>,
    /// When the plugin last saw an event (refreshed while events flow).
    pub last_seen: DateTime<Utc>,
    /// The process id of that OpenCode.
    pub pid: i64,
    /// What the plugin's S3 uploads are doing (spec 05 §3a), when it writes the
    /// block: a plugin older than 0.2.0 has none, and a missing block appends
    /// nothing to the row.
    #[serde(default)]
    pub upload: Option<UploadStatus>,
}

/// The `upload` block of a heartbeat (spec 05 §3a): the last successful upload,
/// the last failure, and how many chunks wait in the outbox.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UploadStatus {
    /// When the plugin last uploaded a chunk, or `None` when it never has.
    #[serde(default)]
    pub last_ok: Option<DateTime<Utc>>,
    /// What the last upload failed with, or `None` when the last one succeeded.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Chunks waiting in the outbox.
    #[serde(default)]
    pub pending: u64,
}

/// Name of the heartbeat inside a machine's work-report directory (spec 05 §1).
pub const HEARTBEAT_FILE: &str = "plugin.json";

/// Printed by [`read_heartbeat`] when a machine holds no heartbeat: no OpenCode
/// has loaded the plugin there.
pub const NO_HEARTBEAT_MARKER: &str = "autosched-no-heartbeat";

/// Printed by [`plugin_running`] once the OpenCode process of a heartbeat is
/// gone; an empty answer means that process is still there (spec 05 §3).
pub const PLUGIN_GONE_MARKER: &str = "autosched-plugin-gone";

/// What the OpenCode config and the heartbeat of one machine say about its
/// plugin (spec 05 §3): `config_dir` is its OpenCode config directory, `dir`
/// the old copied installation's directory and `root` the machine's work-report
/// root ([`crate::work_reports_root`] or a remote entry's path).
///
/// The heartbeat is only read when the plugin is configured (or the old copy is
/// still there): the plugin is what writes it, so a machine without one cannot
/// hold it. The process it names is probed right after, so the answer says both
/// *loaded* and *capturing now*. Fails when the machine cannot be asked (an ssh
/// that does not connect is a failure, never "no plugin"), or when what is
/// there is not a config or not a heartbeat.
pub async fn read_plugin(
    shell: &dyn Shell,
    config_dir: &str,
    legacy_dir: &str,
    root: &str,
) -> Result<PluginStatus> {
    let configured = configured_plugin(shell, config_dir).await?;
    let legacy = match configured.is_none() {
        true => installed_plugin_version(shell, legacy_dir).await?,
        false => None,
    };
    let mut loaded = None;
    if (configured.is_some() || legacy.is_some())
        && let Some(heartbeat) = read_heartbeat(shell, root).await?
    {
        let running = plugin_running(shell, heartbeat.pid).await?;
        loaded = Some(LoadedPlugin { heartbeat, running });
    }
    Ok(PluginStatus {
        configured,
        legacy,
        loaded,
    })
}

/// The heartbeat the OpenCode running on the machine behind `shell` wrote in
/// its work-report root, or `None` when it wrote none (spec 05 §3).
///
/// Fails when the machine cannot be asked, or when the file is not the record
/// [`Heartbeat`] documents: a heartbeat nobody can read is a fact about the
/// machine (an older, hand-edited or truncated file), not something to guess
/// around.
pub async fn read_heartbeat(shell: &dyn Shell, root: &str) -> Result<Option<Heartbeat>> {
    let path = format!("{root}/{HEARTBEAT_FILE}");
    let Some(text) = read_or_marker(shell, &path, NO_HEARTBEAT_MARKER).await? else {
        return Ok(None);
    };
    let heartbeat: Heartbeat = serde_json::from_str(&text).map_err(|error| {
        Error::Plugin(format!("the plugin heartbeat {path} is invalid: {error}"))
    })?;
    Ok(Some(heartbeat))
}

/// Whether the OpenCode process `pid` still runs on the machine behind `shell`
/// (spec 05 §3).
///
/// `kill -0` sends no signal: it fails exactly when no process of that id is
/// left *for this user*, which is when this answers `false`. The heartbeat is
/// written by the OpenCode process that loaded the plugin into this user's
/// report root, so the probe runs with the identity that wrote it. A pid a
/// newer process has recycled reads as running — the probe can only ever add
/// "it stopped", never claim a capture.
///
/// An answer that is neither empty nor [`PLUGIN_GONE_MARKER`] is an error: a
/// probe nobody can read is not evidence that the process is there.
pub async fn plugin_running(shell: &dyn Shell, pid: i64) -> Result<bool> {
    let command = format!(
        "kill -0 {pid} 2>/dev/null || printf %s {}",
        quote(PLUGIN_GONE_MARKER)
    );
    let output = run(shell, &command).await?;
    match output.trim() {
        "" => Ok(true),
        PLUGIN_GONE_MARKER => Ok(false),
        other => Err(Error::Plugin(format!(
            "the liveness probe of the OpenCode process {pid} answered {other:?}"
        ))),
    }
}

/// What `path` holds on the machine behind `shell`, or `None` when the machine
/// holds no such file: the `cat … || printf %s <marker>` probe the plugin reads
/// of spec 05 §3 share.
async fn read_or_marker(shell: &dyn Shell, path: &str, marker: &str) -> Result<Option<String>> {
    let command = format!(
        "cat {file} 2>/dev/null || printf %s {marker}",
        file = shell_path(path),
        marker = quote(marker),
    );
    let output = run(shell, &command).await?;
    match output == marker {
        true => Ok(None),
        false => Ok(Some(output)),
    }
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

        fn run_labelled(&self, command: &str, label: &str) -> crate::shell::ShellFuture<'_> {
            self.commands
                .lock()
                .expect("the recorder is not poisoned")
                .push(label.to_owned());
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
            (
                "src/backfill.ts".to_owned(),
                b"import { ok } from \"./index.ts\";\n".to_vec(),
            ),
        ])
        .expect("a valid source")
    }

    fn options(machine: &str) -> PluginOptions {
        PluginOptions {
            machine: machine.to_owned(),
            dir: format!("/reports/{machine}"),
            credentials: "/home/remys/.config/autosched/work-report-upload.json".to_owned(),
        }
    }

    /// A recording shell and the four directories one install touches.
    struct Fixture {
        shell: Arc<RecordingShell>,
        root: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                shell: Arc::new(RecordingShell {
                    commands: Mutex::new(Vec::new()),
                }),
                root: tempfile::TempDir::new().expect("a temp dir"),
            }
        }

        fn config_dir(&self) -> String {
            self.root.path().join("opencode").display().to_string()
        }

        fn backfill_dir(&self) -> String {
            self.root
                .path()
                .join("data/autosched/backfill/1.2.3")
                .display()
                .to_string()
        }

        fn legacy_dir(&self) -> String {
            self.root
                .path()
                .join("opencode/plugins")
                .join(PLUGIN_DIR_NAME)
                .display()
                .to_string()
        }

        fn backup_root(&self) -> String {
            self.root.path().join("backups").display().to_string()
        }

        fn config(&self) -> PathBuf {
            self.root.path().join("opencode").join(CONFIG_FILE)
        }

        async fn install(&self, machine: &str) -> Result<InstallReport> {
            install_plugin(
                self.shell.as_ref(),
                &self.config_dir(),
                &self.backfill_dir(),
                &source("1.2.3"),
                &options(machine),
                &self.backup_root(),
                &self.legacy_dir(),
            )
            .await
        }

        fn commands(&self) -> Vec<String> {
            self.shell
                .commands
                .lock()
                .expect("the recorder is not poisoned")
                .clone()
        }
    }

    #[tokio::test]
    async fn installing_enables_the_package_and_writes_the_backfill() {
        let fixture = Fixture::new();

        let report = fixture
            .install("zbook")
            .await
            .expect("the install succeeds");

        assert_eq!(report.version, "1.2.3");
        assert_eq!(report.files, 3);
        assert_eq!(report.config_backup, None, "there was no config to keep");
        assert_eq!(report.legacy_backup, None);
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fixture.config()).unwrap()).unwrap();
        assert_eq!(
            config["plugins"][0]["package"],
            opencode_config::PLUGIN_PACKAGE
        );
        assert_eq!(config["plugins"][0]["options"]["machine"], "zbook");
        assert_eq!(config["plugins"][0]["options"]["dir"], "/reports/zbook");

        // The backfill sources are the application's copy, not an installation:
        // `bun run` finds them without a package manager.
        let backfill = PathBuf::from(fixture.backfill_dir());
        assert_eq!(
            std::fs::read_to_string(backfill.join("src/backfill.ts")).unwrap(),
            "import { ok } from \"./index.ts\";\n"
        );
        assert!(backfill.join("package.json").is_file());

        let commands = fixture.commands();
        assert!(
            commands
                .iter()
                .all(|command| !command.contains("bun install")),
            "the application runs no package manager: {commands:?}"
        );
        assert!(
            commands.iter().any(|command| command.contains("opencode")),
            "{commands:?}"
        );
        // The config carries the user's tokens, so its write is reported under
        // a label and never as the command.
        assert!(
            commands
                .iter()
                .any(|command| command == "write the OpenCode config"),
            "{commands:?}"
        );
    }

    #[tokio::test]
    async fn the_users_own_config_survives_the_install() {
        let fixture = Fixture::new();
        std::fs::create_dir_all(fixture.config_dir()).unwrap();
        let original = "{\n  \"model\": \"digitalocean/deepseek-v4-flash-0731\",\n  \
                        \"mcp\": {\"sentry\": {\"token\": \"sntryu_secret\"}}\n}\n";
        std::fs::write(fixture.config(), original).unwrap();

        let report = fixture.install("zbook").await.unwrap();

        let updated = std::fs::read_to_string(fixture.config()).unwrap();
        assert!(updated.contains("\"model\": \"digitalocean/deepseek-v4-flash-0731\""));
        assert!(updated.contains("\"token\": \"sntryu_secret\""));
        let config: serde_json::Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(
            config["plugins"][0]["package"],
            opencode_config::PLUGIN_PACKAGE
        );

        // The config from before the application touched it is kept, once.
        let backup = report.config_backup.expect("the config was kept");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        fixture.install("zbook").await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            original,
            "a second install does not overwrite the first backup"
        );
    }

    #[tokio::test]
    async fn installing_twice_updates_the_same_entry() {
        let fixture = Fixture::new();
        fixture.install("zbook").await.unwrap();
        fixture.install("laptop").await.unwrap();

        let updated = std::fs::read_to_string(fixture.config()).unwrap();
        let config: serde_json::Value = serde_json::from_str(&updated).unwrap();
        let plugins = config["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0]["options"]["machine"], "laptop");
        assert_eq!(plugins[0]["options"]["dir"], "/reports/laptop");
    }

    #[tokio::test]
    async fn a_config_with_comments_is_refused_and_nothing_is_written() {
        let fixture = Fixture::new();
        std::fs::create_dir_all(fixture.config_dir()).unwrap();
        let jsonc = format!("{}/{}", fixture.config_dir(), CONFIG_FILE_JSONC);
        std::fs::write(&jsonc, "{\n  // the model\n  \"model\": \"a\"\n}\n").unwrap();

        let error = fixture
            .install("zbook")
            .await
            .expect_err("JSONC is refused");
        let message = error.to_string();
        assert!(
            message.contains("add this plugin entry by hand"),
            "{message}"
        );
        assert!(
            message.contains(opencode_config::PLUGIN_PACKAGE),
            "{message}"
        );
        assert!(
            PathBuf::from(fixture.backfill_dir()).read_dir().is_err(),
            "nothing is written when the install cannot enable the plugin"
        );
    }

    #[tokio::test]
    async fn the_old_copied_installation_is_backed_up_and_removed() {
        let fixture = Fixture::new();
        let legacy = PathBuf::from(fixture.legacy_dir());
        std::fs::create_dir_all(legacy.join("src")).unwrap();
        std::fs::write(
            legacy.join("package.json"),
            b"{\"name\":\"autosched-work-report\",\"version\":\"0.2.0\"}\n",
        )
        .unwrap();
        std::fs::write(legacy.join("src/index.ts"), b"old\n").unwrap();

        let report = fixture.install("zbook").await.unwrap();

        let backup = report.legacy_backup.expect("the old install was kept");
        assert_eq!(
            std::fs::read_to_string(Path::new(&backup).join("package.json")).unwrap(),
            "{\"name\":\"autosched-work-report\",\"version\":\"0.2.0\"}\n"
        );
        assert!(Path::new(&backup).join("src/index.ts").is_file());
        assert!(
            !legacy.exists(),
            "OpenCode must not discover the plugin twice"
        );

        // Installing again has nothing left to remove.
        assert_eq!(fixture.install("zbook").await.unwrap().legacy_backup, None);
    }

    #[tokio::test]
    async fn nothing_outside_the_config_the_backfill_and_the_backups_is_written() {
        let fixture = Fixture::new();
        fixture.install("zbook").await.unwrap();
        let written: Vec<String> = walk(fixture.root.path())
            .into_iter()
            .map(|path| {
                path.strip_prefix(fixture.root.path())
                    .unwrap()
                    .display()
                    .to_string()
            })
            .collect();
        assert!(
            written.iter().all(|path| {
                path.starts_with("opencode/") || path.starts_with("data/autosched/backfill/")
            }),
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

        // The same holds for the config, the heartbeat, and the pair (spec 05 §3).
        let error = configured_plugin(&unreachable, "/somewhere")
            .await
            .expect_err("an unreachable machine has no config to read");
        assert!(error.to_string().contains("Connection refused"), "{error}");
        let error = read_heartbeat(&unreachable, "/somewhere")
            .await
            .expect_err("an unreachable machine has no heartbeat to read");
        assert!(error.to_string().contains("Connection refused"), "{error}");
        let error = read_plugin(&unreachable, "/somewhere", "/elsewhere", "/third")
            .await
            .expect_err("an unreachable machine cannot be asked about the plugin");
        assert!(error.to_string().contains("Connection refused"), "{error}");
    }

    /// The heartbeat a machine's OpenCode writes, as it writes it
    /// (`plugins/work-report/src/heartbeat.ts`): `pid` is the process the
    /// liveness probe is asked about.
    fn heartbeat(pid: i64) -> String {
        format!(
            "{{\"version\":\"0.1.0\",\"loaded_at\":\"2026-10-28T08:51:00.000Z\",\
             \"last_seen\":\"2026-10-28T09:12:03.120Z\",\"pid\":{pid}}}\n"
        )
    }

    /// A process id nothing runs under any more: a child that has been reaped.
    fn reaped_pid() -> i64 {
        let mut child = std::process::Command::new("true")
            .spawn()
            .expect("`true` starts");
        let pid = i64::from(child.id());
        child.wait().expect("`true` ends");
        pid
    }

    /// The machine is configured, and when `heartbeat` is given, the OpenCode
    /// process it names wrote one (spec 05 §3).
    async fn machine_with_plugin(fixture: &Fixture, heartbeat: Option<&str>) -> (String, String) {
        fixture.install("zbook").await.unwrap();
        let root = fixture.root.path().join("data/work-reports/zbook");
        if let Some(heartbeat) = heartbeat {
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(HEARTBEAT_FILE), heartbeat).unwrap();
        }
        (fixture.config_dir(), root.display().to_string())
    }

    #[tokio::test]
    async fn a_loaded_plugin_reports_the_version_the_heartbeat_names() {
        let fixture = Fixture::new();
        let heartbeat = heartbeat(i64::from(std::process::id()));
        let (config, reports) = machine_with_plugin(&fixture, Some(&heartbeat)).await;

        let status = read_plugin(
            fixture.shell.as_ref(),
            &config,
            &fixture.legacy_dir(),
            &reports,
        )
        .await
        .unwrap();

        assert_eq!(
            status.configured.as_deref(),
            Some(opencode_config::PLUGIN_PACKAGE)
        );
        assert_eq!(status.legacy, None);
        let loaded = status.loaded.expect("OpenCode loaded the plugin");
        assert_eq!(loaded.heartbeat.version, "0.1.0");
        assert_eq!(loaded.heartbeat.pid, i64::from(std::process::id()));
        assert_eq!(
            loaded.heartbeat.loaded_at,
            "2026-10-28T08:51:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert!(loaded.heartbeat.last_seen > loaded.heartbeat.loaded_at);
        assert!(
            loaded.running,
            "the probe runs on a real machine: this test's own process is there"
        );
    }

    #[tokio::test]
    async fn the_process_of_a_heartbeat_that_stopped_is_not_running() {
        let fixture = Fixture::new();
        let heartbeat = heartbeat(reaped_pid());
        let (config, reports) = machine_with_plugin(&fixture, Some(&heartbeat)).await;

        let status = read_plugin(
            fixture.shell.as_ref(),
            &config,
            &fixture.legacy_dir(),
            &reports,
        )
        .await
        .unwrap();

        let loaded = status.loaded.expect("the heartbeat is still there");
        assert_eq!(loaded.heartbeat.version, "0.1.0");
        assert!(
            !loaded.running,
            "a process that is gone is the one thing the probe can prove"
        );
    }

    #[tokio::test]
    async fn a_probe_that_answers_something_else_is_an_error() {
        // `kill -0` says nothing while the process is there: an answer this
        // side does not know is not evidence that it is.
        let odd = FixedShell(CommandOutput::ok_text("maybe-gone\n"));
        let error = plugin_running(&odd, 42)
            .await
            .expect_err("a probe with an unreadable answer is a failure");
        assert!(error.to_string().contains("liveness probe"), "{error}");

        let quiet = FixedShell(CommandOutput::ok_text(Vec::new()));
        assert!(plugin_running(&quiet, 42).await.unwrap());

        // A probe that never ran (an ssh that does not connect) says nothing at
        // all about the process: it is a failure, never "it stopped".
        let unreachable = FixedShell(CommandOutput::new(
            Some(255),
            Vec::new(),
            b"ssh: connect to host laptop: Connection refused".to_vec(),
        ));
        let error = plugin_running(&unreachable, 42)
            .await
            .expect_err("an unreachable machine cannot answer for the process");
        assert!(error.to_string().contains("Connection refused"), "{error}");
    }

    #[tokio::test]
    async fn a_configured_plugin_nobody_loaded_has_no_heartbeat() {
        let fixture = Fixture::new();
        let (config, reports) = machine_with_plugin(&fixture, None).await;

        let status = read_plugin(
            fixture.shell.as_ref(),
            &config,
            &fixture.legacy_dir(),
            &reports,
        )
        .await
        .unwrap();

        assert_eq!(
            status.configured.as_deref(),
            Some(opencode_config::PLUGIN_PACKAGE)
        );
        assert_eq!(status.loaded, None, "no OpenCode has loaded it yet");
    }

    #[tokio::test]
    async fn an_old_installation_is_read_as_legacy_until_it_is_replaced() {
        let fixture = Fixture::new();
        let legacy = PathBuf::from(fixture.legacy_dir());
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join("package.json"),
            b"{\"name\":\"autosched-work-report\",\"version\":\"0.2.0\"}\n",
        )
        .unwrap();

        let status = read_plugin(
            fixture.shell.as_ref(),
            &fixture.config_dir(),
            &fixture.legacy_dir(),
            &fixture.root.path().join("reports").display().to_string(),
        )
        .await
        .unwrap();

        assert_eq!(status.configured, None);
        assert_eq!(status.legacy.as_deref(), Some("0.2.0"));
    }

    #[tokio::test]
    async fn a_machine_without_the_plugin_is_not_asked_for_a_heartbeat() {
        let fixture = Fixture::new();
        let reports = fixture.root.path().join("reports");

        let status = read_plugin(
            fixture.shell.as_ref(),
            &fixture.config_dir(),
            &fixture.legacy_dir(),
            &reports.display().to_string(),
        )
        .await
        .unwrap();
        assert_eq!(status.configured, None);
        assert_eq!(status.legacy, None);
        assert_eq!(status.loaded, None);

        let commands = fixture.commands();
        assert!(
            commands
                .iter()
                .all(|command| !command.contains(HEARTBEAT_FILE) && !command.starts_with("kill ")),
            "a machine that holds no plugin is not asked about its heartbeat: {commands:?}"
        );
    }

    #[tokio::test]
    async fn a_heartbeat_nobody_can_read_is_an_error() {
        let fixture = Fixture::new();
        let reports = fixture.root.path().join("reports");
        std::fs::create_dir_all(&reports).unwrap();
        std::fs::write(reports.join(HEARTBEAT_FILE), b"{not json").unwrap();

        let error = read_heartbeat(fixture.shell.as_ref(), &reports.display().to_string())
            .await
            .expect_err("an unreadable heartbeat is a fact about the machine");
        assert!(error.to_string().contains("is invalid"), "{error}");
    }

    #[tokio::test]
    async fn the_plugin_probes_are_the_commands_a_machine_understands() {
        let fixture = Fixture::new();

        // A file the machine does not hold: the marker, never an empty answer
        // (which is what `plugin_running` reads as "the process is there"). The
        // path is a `~` one: only the machine's own shell expands a home.
        assert_eq!(
            read_or_marker(
                fixture.shell.as_ref(),
                "~/.autosched-not-there",
                NO_PLUGIN_MARKER
            )
            .await
            .unwrap(),
            None
        );

        // The liveness probe, on a real machine: `kill -0` sends no signal and
        // says nothing while the process is there.
        let alive = i64::from(std::process::id());
        let gone = reaped_pid();
        assert!(plugin_running(fixture.shell.as_ref(), alive).await.unwrap());
        assert!(!plugin_running(fixture.shell.as_ref(), gone).await.unwrap());

        assert_eq!(
            fixture.commands(),
            vec![
                "cat \"$HOME\"/'.autosched-not-there' 2>/dev/null \
                 || printf %s 'autosched-no-plugin'"
                    .to_owned(),
                format!("kill -0 {alive} 2>/dev/null || printf %s 'autosched-plugin-gone'"),
                format!("kill -0 {gone} 2>/dev/null || printf %s 'autosched-plugin-gone'"),
            ]
        );
    }

    /// The bundled plugin writes the heartbeat the app reads (spec 05 §3): the
    /// two halves of the contract are pinned against each other here, because
    /// nothing else makes the TypeScript side and this crate agree on the field
    /// names.
    #[test]
    fn the_bundled_plugin_writes_this_heartbeat() {
        let source = PluginSource::bundled();
        let text = String::from_utf8(
            source
                .file("src/heartbeat.ts")
                .expect("the bundled plugin carries its heartbeat writer")
                .to_vec(),
        )
        .unwrap();
        for field in ["version", "loaded_at", "last_seen", "pid"] {
            assert!(
                text.contains(field),
                "the plugin's heartbeat no longer carries {field}"
            );
        }
        assert!(
            text.contains(HEARTBEAT_FILE),
            "the plugin writes {HEARTBEAT_FILE}, the file this crate reads"
        );
    }

    #[test]
    fn the_bundled_plugin_is_what_this_workspace_has() {
        let source = PluginSource::bundled();
        assert_eq!(source.version().unwrap(), read_package_version());
        assert!(source.file("src/index.ts").is_some());
        assert!(source.file("src/backfill.ts").is_some());
        assert!(
            source.file("README.md").is_none() && source.file("test/helpers.ts").is_none(),
            "only the files a machine needs at runtime are installed"
        );
    }

    #[test]
    fn the_bundled_plugin_has_no_runtime_dependency() {
        // OpenCode installs a Git package's dependencies itself; the plugin
        // importing `@opencode/plugin` at runtime would drag its whole
        // ecosystem onto every machine for a plugin whose only use of it was
        // the identity function `Plugin.define` (spec 05 §3).
        let source = PluginSource::bundled();
        let index = String::from_utf8(
            source
                .file("src/index.ts")
                .expect("the bundled plugin carries its entry point")
                .to_vec(),
        )
        .unwrap();
        assert!(
            index.contains("import type { Plugin }"),
            "the plugin's only import of @opencode/plugin is a type"
        );
        let package: serde_json::Value =
            serde_json::from_slice(source.file("package.json").unwrap()).unwrap();
        assert!(
            package.get("dependencies").is_none(),
            "the plugin declares no runtime dependency: {package}"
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
    fn a_heartbeat_may_carry_an_upload_block() {
        // Plugin >= 0.2.0 (spec 05 §3a): the row reads `last_ok`, `last_error`
        // and `pending` from it. `last_error` is null on success.
        let json = "{\"version\":\"0.2.0\",\"loaded_at\":\"2026-10-28T08:51:00Z\",\
                    \"last_seen\":\"2026-10-28T09:12:03Z\",\"pid\":42,\
                    \"upload\":{\"last_ok\":\"2026-10-28T09:12:00Z\",\"last_error\":null,\"pending\":2}}";
        let heartbeat: Heartbeat = serde_json::from_str(json).expect("it parses");
        let upload = heartbeat.upload.expect("the block is there");
        assert_eq!(upload.pending, 2);
        assert!(upload.last_ok.is_some());
        assert_eq!(upload.last_error, None);

        let failing = "{\"version\":\"0.2.0\",\"loaded_at\":\"2026-10-28T08:51:00Z\",\
                       \"last_seen\":\"2026-10-28T09:12:03Z\",\"pid\":42,\
                       \"upload\":{\"last_ok\":null,\"last_error\":\"403 Forbidden\",\"pending\":5}}";
        let heartbeat: Heartbeat = serde_json::from_str(failing).expect("it parses");
        let upload = heartbeat.upload.expect("the block is there");
        assert_eq!(upload.last_error.as_deref(), Some("403 Forbidden"));
        assert_eq!(upload.pending, 5);

        // An older plugin writes none: it parses with no block and nothing is
        // appended to the row.
        let old = "{\"version\":\"0.1.0\",\"loaded_at\":\"2026-10-28T08:51:00Z\",\
                   \"last_seen\":\"2026-10-28T09:12:03Z\",\"pid\":42}";
        let heartbeat: Heartbeat = serde_json::from_str(old).expect("it parses");
        assert_eq!(heartbeat.upload, None);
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
            backfill_root(Path::new("/home/remys/.local/share")),
            PathBuf::from("/home/remys/.local/share/autosched/backfill")
        );
        assert_eq!(
            REMOTE_PLUGIN_DIR,
            "~/.config/opencode/plugins/autosched-work-report"
        );
        assert_eq!(REMOTE_BACKFILL_ROOT, "~/.local/share/autosched/backfill");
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
