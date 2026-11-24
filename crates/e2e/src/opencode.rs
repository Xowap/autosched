//! Real `opencode` in an isolated home (`docs/spec/10-e2e.md`, E1).
//!
//! The `OpenCode` fixture runs the **real** `opencode` binary, not a stub: a
//! private [`TempHome`], a provider pointing at [`FakeLlm`](crate::fake::llm)
//! (the only fake a scenario is allowed for inference), and the **real**
//! work-report plugin of `plugins/work-report` installed into that home.
//!
//! What a run produces is therefore what a user's machine produces: the plugin
//! writes its JSONL under the home's `XDG_DATA_HOME` (or under the `dir` the
//! scenario gave it), and the ingestion of `autosched-worklog` reads it — the
//! E2E-1 path of conversations → work reports → Work log.
//!
//! Nothing here reaches the network beyond `FakeLlm`, and nothing touches the
//! user's OpenCode configuration, database or state: `HOME`, `XDG_CONFIG_HOME`,
//! `XDG_DATA_HOME`, `XDG_STATE_HOME` and `XDG_CACHE_HOME` all point inside the
//! fixture's own directory.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};

use crate::home::TempHome;
use crate::prereq;

/// How long one `opencode run` may take before the fixture kills it.
const RUN_TIMEOUT: Duration = Duration::from_secs(240);

/// The environment variable the fake provider reads its (meaningless) API key
/// from: `providers.<id>.env` of the OpenCode configuration.
const PROVIDER_KEY: &str = "FAKE_LLM_KEY";

/// The provider and model id the fixture configures.
const PROVIDER_ID: &str = "fake";
const MODEL_ID: &str = "model";

/// What the plugin uploads its live events with (spec 05 §3a), as the fixture
/// writes it: the bucket's credentials and the flush interval.
#[derive(Clone, Debug)]
pub struct UploadOptions {
    /// S3 endpoint.
    pub endpoint: String,
    /// S3 region.
    pub region: String,
    /// Bucket.
    pub bucket: String,
    /// Object key prefix (the backup's).
    pub prefix: String,
    /// Upload key id.
    pub access_key_id: String,
    /// Upload key secret.
    pub secret_access_key: String,
    /// `flushSeconds` plugin option (spec 05 §3a): the e2e sets it low — a
    /// fraction of a second, so a short `opencode run` still flushes its chunk
    /// before the process exits.
    pub flush_seconds: f64,
}

/// One machine's OpenCode: its home, its repository, its plugin options.
pub struct OpenCode {
    dir: PathBuf,
    home: TempHome,
    repo: PathBuf,
    reports: PathBuf,
    runs: std::cell::Cell<u32>,
}

impl OpenCode {
    /// A machine called `machine` whose work reports go to `reports`, talking
    /// to the inference endpoint `llm_base_url` (an OpenAI-compatible
    /// `…/v1` root).
    ///
    /// The fixture owns its own home and git repository under `parent`; the
    /// reports directory is created when it does not exist, so two machines
    /// can share a scenario's artifact directory.
    pub fn new(
        parent: &Path,
        name: &str,
        machine: &str,
        reports: &Path,
        llm_base_url: &str,
    ) -> Result<Self> {
        Self::new_with(parent, name, machine, reports, llm_base_url, None)
    }

    /// The same machine, with the plugin's **upload credentials** written into
    /// its home and `flushSeconds` set low (spec 05 §3a): the live events then
    /// go to `upload`'s bucket, which is what E2E-1 reads.
    pub fn with_upload(
        parent: &Path,
        name: &str,
        machine: &str,
        reports: &Path,
        llm_base_url: &str,
        upload: &UploadOptions,
    ) -> Result<Self> {
        Self::new_with(parent, name, machine, reports, llm_base_url, Some(upload))
    }

    fn new_with(
        parent: &Path,
        name: &str,
        machine: &str,
        reports: &Path,
        llm_base_url: &str,
        upload: Option<&UploadOptions>,
    ) -> Result<Self> {
        let dir = parent.join(format!("opencode-{name}"));
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let home = TempHome::create(&dir)?;
        let repo = dir.join("repo");
        git_repo(&repo)?;
        std::fs::create_dir_all(reports)
            .with_context(|| format!("creating {}", reports.display()))?;

        let plugin = install_plugin(&home)?;
        if let Some(upload) = upload {
            write_upload_credentials(&home, upload)?;
        }
        write_config(&home, machine, reports, llm_base_url, &plugin, upload)?;

        Ok(Self {
            dir,
            home,
            repo,
            reports: reports.to_path_buf(),
            runs: std::cell::Cell::new(0),
        })
    }

    /// The temporary git repository a run works in.
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// The plugin's heartbeat (`plugin.json`, spec 05 §3): what the **real**
    /// OpenCode wrote in the machine directory when it loaded the plugin. A run
    /// that leaves none did not load the plugin, whatever the files on disk say.
    pub fn heartbeat(&self) -> Result<serde_json::Value> {
        let path = self.reports.join("plugin.json");
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}: was the plugin loaded?", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("{}: {text:?}", path.display()))
    }

    /// Every line the plugin wrote, as the JSONL contract of spec 05 §1.
    pub fn events(&self) -> Result<Vec<serde_json::Value>> {
        let mut events = Vec::new();
        for file in jsonl_files(&self.reports)? {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                events.push(
                    serde_json::from_str(line)
                        .with_context(|| format!("{}: {line:?}", file.display()))?,
                );
            }
        }
        Ok(events)
    }

    /// Run `prompt` through the real binary, in its repository, and wait for
    /// it to finish. The transcript (stdout) and the diagnostics (stderr, where
    /// the plugin's `console.error` lines land) are kept beside the fixture.
    ///
    /// A run that fails is a failure of the scenario: the exit status and the
    /// tail of the log are part of the error.
    pub fn run(&self, prompt: &str) -> Result<()> {
        let index = self.runs.get() + 1;
        self.runs.set(index);
        let out_path = self.dir.join(format!("run-{index}.out"));
        let err_path = self.dir.join(format!("run-{index}.err"));
        let out = std::fs::File::create(&out_path)
            .with_context(|| format!("creating {}", out_path.display()))?;
        let err = std::fs::File::create(&err_path)
            .with_context(|| format!("creating {}", err_path.display()))?;

        let mut command = Command::new("opencode");
        command
            .args(["run", "--standalone", "--auto", "--format", "json"])
            .arg(prompt)
            .current_dir(&self.repo)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .env(
                "PATH",
                std::env::var("PATH").context("the harness has no PATH")?,
            )
            .env(PROVIDER_KEY, "fake-key");
        for (name, value) in self.home.env() {
            command.env(name, value);
        }
        // OpenCode keeps state and cache beside the configuration; both stay
        // inside the fixture's home rather than in the user's.
        let base = self.home.path().join(".local");
        command
            .env("XDG_STATE_HOME", base.join("state").display().to_string())
            .env("XDG_CACHE_HOME", base.join("cache").display().to_string());

        let mut child = command
            .spawn()
            .context("spawning the real opencode (is it on PATH?)")?;
        let status = wait(&mut child, RUN_TIMEOUT).with_context(|| {
            format!(
                "the opencode run {index} of {} never ended; its log is {}",
                self.repo.display(),
                err_path.display()
            )
        })?;
        if !status.success() {
            bail!(
                "the opencode run {index} failed ({status}): {}",
                tail(&err_path)?.unwrap_or_default()
            );
        }
        Ok(())
    }
}

/// The last lines of a file, for an error message.
fn tail(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().rev().take(20).collect();
            Ok(Some(lines.into_iter().rev().collect::<Vec<_>>().join("\n")))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// The `*.jsonl` files under `root`, oldest first.
fn jsonl_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))?
        {
            let path = entry
                .with_context(|| format!("reading {}", dir.display()))?
                .path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// A temporary git repository with one commit, so `git switch -c <branch>`
/// (what [`FakeLlm::push_shell_call`](crate::fake::llm::FakeLlm::push_shell_call)
/// makes a run do) has something to branch from.
fn git_repo(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    let git = |args: &[&str]| -> Result<()> {
        let out = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .with_context(|| format!("running git {}", args.join(" ")))?;
        if !out.status.success() {
            bail!(
                "git {} in {} failed ({}): {}",
                args.join(" "),
                path.display(),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    };
    git(&["init", "-q"])?;
    git(&["config", "user.email", "e2e@autosched.test"])?;
    git(&["config", "user.name", "Autosched e2e"])?;
    // A fixture directory survives a previous run: a repository that already
    // has its commit is ready, and committing again would fail on "nothing to
    // commit".
    let head = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .with_context(|| format!("reading the HEAD of {}", path.display()))?;
    if head.status.success() {
        return Ok(());
    }
    std::fs::write(path.join("README.md"), "# scenario repository\n")
        .with_context(|| format!("writing {}", path.display()))?;
    git(&["add", "-A"])?;
    git(&["commit", "-qm", "scenario: initial commit"])?;
    Ok(())
}

/// Install the real work-report plugin of `plugins/work-report` and return its
/// directory.
///
/// `docs/spec/05-work-reports.md` §3 documents the install: the plugin
/// directory is copied into the OpenCode config directory and its dependencies
/// are installed there. T16 builds the UI for it; until then a scenario does
/// what the README documents by hand — this is the same operation, run by the
/// fixture, on the fixture's own home.
fn install_plugin(home: &TempHome) -> Result<PathBuf> {
    let source = prereq::repo_root().join("plugins/work-report");
    let target = home
        .config_home()
        .join("opencode/plugins/autosched-work-report");
    copy_tree(&source, &target)?;
    let deps = target.join("node_modules/@opencode/plugin");
    if !deps.is_dir() {
        let out = Command::new("bun")
            .args(["install"])
            .current_dir(&target)
            .output()
            .context("running `bun install` for the work-report plugin")?;
        if !out.status.success() {
            bail!(
                "`bun install` in {} failed ({}): {}",
                target.display(),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        if !deps.is_dir() {
            bail!(
                "`bun install` in {} left no @opencode/plugin dependency",
                target.display()
            );
        }
    }
    Ok(target)
}

/// Copy the directory `from` to `to` (the plugin sources and its manifest —
/// `node_modules` is installed, not copied).
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    if !from.is_dir() {
        bail!("the work-report plugin is missing at {}", from.display());
    }
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry.with_context(|| format!("reading {}", from.display()))?;
        let name = entry.file_name();
        let source = entry.path();
        let target = to.join(&name);
        if source.is_dir() {
            if name == "node_modules" {
                continue;
            }
            copy_tree(&source, &target)?;
        } else {
            std::fs::copy(&source, &target)
                .with_context(|| format!("copying {} to {}", source.display(), target.display()))?;
        }
    }
    Ok(())
}

/// Write the OpenCode configuration of one machine: the fake provider, the
/// plugin with its options (`machine`, `dir`, and — with an upload key — the
/// `credentials` path and a low `flushSeconds`, spec 05 §3a) and the fake
/// model.
fn write_config(
    home: &TempHome,
    machine: &str,
    reports: &Path,
    llm_base_url: &str,
    plugin: &Path,
    upload: Option<&UploadOptions>,
) -> Result<()> {
    let mut options = serde_json::json!({
        "machine": machine,
        "dir": reports.display().to_string(),
    });
    if let Some(upload) = upload {
        let credentials = home.config_home().join("autosched/work-report-upload.json");
        options["credentials"] = serde_json::json!(credentials.display().to_string());
        options["flushSeconds"] = serde_json::json!(upload.flush_seconds);
    }
    let config = serde_json::json!({
        "$schema": "https://opencode.ai/config.json",
        "model": format!("{PROVIDER_ID}/{MODEL_ID}"),
        "providers": {
            PROVIDER_ID: {
                "name": "Fake LLM",
                "env": [PROVIDER_KEY],
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": { "baseURL": llm_base_url },
                "models": {
                    MODEL_ID: {
                        "modelID": format!("{PROVIDER_ID}/{MODEL_ID}"),
                        "name": "Fake model",
                        "capabilities": { "tools": true },
                    },
                },
            },
        },
        "plugins": [ {
            "package": plugin.display().to_string(),
            "options": options,
        } ],
    });
    let dir = home.config_home().join("opencode");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("opencode.json");
    std::fs::write(&path, serde_json::to_string_pretty(&config)?)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Write the plugin's upload credentials into `home` (spec 05 §3a), at the
/// plugin's documented default path and with the modes it enforces: `0600` in a
/// `0700` directory.
fn write_upload_credentials(home: &TempHome, upload: &UploadOptions) -> Result<()> {
    let dir = home.config_home().join("autosched");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let credentials = serde_json::json!({
        "endpoint": upload.endpoint,
        "region": upload.region,
        "bucket": upload.bucket,
        "prefix": upload.prefix,
        "access_key_id": upload.access_key_id,
        "secret_access_key": upload.secret_access_key,
    });
    let path = dir.join("work-report-upload.json");
    std::fs::write(&path, serde_json::to_vec(&credentials)?)
        .with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("setting the mode of {}", dir.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting the mode of {}", path.display()))?;
    }
    Ok(())
}

/// Wait for `child`, killing it when it outlives `timeout`.
fn wait(child: &mut Child, timeout: Duration) -> Result<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().context("waiting for opencode")? {
            Some(status) => return Ok(status),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("opencode did not finish within {timeout:?}");
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}
