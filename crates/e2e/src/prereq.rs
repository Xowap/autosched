//! Prerequisites of the end-to-end suite (`docs/spec/10-e2e.md`).
//!
//! The suite needs real machinery: a private display, a private D-Bus session
//! with AT-SPI, an accessibility client, Docker for SeaweedFS. A missing one is
//! a **failure with a clear message**, never a silent skip — a scenario that
//! quietly proves nothing is worse than no scenario at all.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, bail};

/// The repository root, from this crate's manifest directory.
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/e2e is two levels under the repository root")
        .to_path_buf()
}

/// The session script the private display comes from.
pub fn session_script() -> PathBuf {
    repo_root().join("scripts/lib/private-session.sh")
}

/// The built `autosched` binary the scenarios launch.
pub fn autosched_binary() -> PathBuf {
    cargo_profile_dir().join("autosched")
}

/// The directory cargo builds into, honouring `CARGO_TARGET_DIR`.
pub fn cargo_profile_dir() -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => PathBuf::from(dir).join("debug"),
        None => repo_root().join("target/debug"),
    }
}

/// Where the artifacts of the scenarios go (`target/e2e/<scenario>/`).
pub fn artifacts_root() -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => PathBuf::from(dir).join("e2e"),
        None => repo_root().join("target/e2e"),
    }
}

/// `true` when `program` is on `PATH`.
fn has_program(program: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {program} >/dev/null 2>&1"))
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Fail unless every prerequisite of `needs` is available.
///
/// The message names what is missing and why the suite needs it, so a failure
/// here is actionable instead of a mysterious hang later.
pub fn require(needs: &[Need]) -> Result<()> {
    let missing: Vec<String> = needs
        .iter()
        .filter(|need| !need.available)
        .map(|need| format!("{}: {}", need.name, need.why))
        .collect();
    if !missing.is_empty() {
        bail!(
            "the end-to-end suite cannot run here:\n  - {}",
            missing.join("\n  - ")
        );
    }
    Ok(())
}

/// One prerequisite: what it is, why the suite needs it, and whether it is
/// there.
pub struct Need {
    /// Short name, as the failure message shows it.
    name: &'static str,
    /// Why the suite cannot run without it.
    why: &'static str,
    /// The answer of the check, taken when the list is built.
    available: bool,
}

impl Need {
    /// A prerequisite that is a program on `PATH`.
    fn program(program: &'static str, why: &'static str) -> Self {
        Self {
            name: program,
            why,
            available: has_program(program),
        }
    }

    /// A prerequisite with a name of its own, checked by `available`.
    fn checked(name: &'static str, why: &'static str, available: bool) -> Self {
        Self {
            name,
            why,
            available,
        }
    }
}

/// The private display, its D-Bus session and the accessibility tree: every
/// scenario needs these, so they are checked by name before the suite starts.
pub fn display_and_accessibility() -> Vec<Need> {
    vec![
        Need::program(
            "Xvfb",
            "the scenarios run the real window on a private X display",
        ),
        Need::program(
            "dbus-launch",
            "each scenario needs its own D-Bus session and AT-SPI bus",
        ),
        Need::program(
            "xdotool",
            "the X window id of a window and its title come from xdotool",
        ),
        Need::program("import", "screenshots of the real window (ImageMagick)"),
        Need::program(
            "dconf",
            "the private session turns accessibility on in its own home",
        ),
        Need::checked(
            "/usr/libexec/at-spi-bus-launcher",
            "GPUI exposes its widgets through AccessKit on the AT-SPI bus",
            Path::new("/usr/libexec/at-spi-bus-launcher").exists(),
        ),
        Need::checked(
            "python3 with pyatspi",
            "install python3-pyatspi: the UI driver reads the AT-SPI tree",
            Command::new("python3")
                .args(["-c", "import pyatspi; pyatspi.Registry"])
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false),
        ),
    ]
}

/// The tools the conversation scenarios need (`docs/spec/10-e2e.md` §E2E-1):
/// the real `opencode` with the real plugin, its package manager, `git` (a
/// scenario runs in a repository) and a user-level `sshd` on a private port.
pub fn conversations() -> Vec<Need> {
    vec![
        Need::program(
            "opencode",
            "E2E-1 runs the real OpenCode with the real work-report plugin",
        ),
        Need::program(
            "bun",
            "the work-report plugin is TypeScript; `bun install` fetches its dependency",
        ),
        Need::program("git", "an OpenCode run works in a temporary git repository"),
        Need::program(
            "ssh",
            "remote work reports are read with the system ssh (spec 05 §5)",
        ),
        Need::program(
            "ssh-keygen",
            "the sshd fixture makes throwaway host and client keys",
        ),
        Need::checked(
            "/usr/sbin/sshd",
            "E2E-1 serves a remote machine with a user-level sshd on a private port",
            Path::new("/usr/sbin/sshd").exists(),
        ),
    ]
}

/// Docker and the SeaweedFS image: only the S3 scenario needs them.
pub fn docker() -> Vec<Need> {
    vec![
        Need::program("docker", "S3 is a real API: a local SeaweedFS container"),
        Need::program(
            "curl",
            "the S3 bucket of the container is created through the S3 API (--aws-sigv4)",
        ),
        Need::checked(
            "chrislusf/seaweedfs image",
            "docker pull chrislusf/seaweedfs",
            Command::new("docker")
                .args(["image", "inspect", "chrislusf/seaweedfs"])
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false),
        ),
    ]
}

/// The real `autosched` binary, which `scripts/e2e.sh` builds first.
pub fn built_binary() -> Result<PathBuf> {
    let binary = autosched_binary();
    if !binary.is_file() {
        bail!(
            "{} is not built: run scripts/e2e.sh (or `cargo build -p autosched-app`) first",
            binary.display()
        );
    }
    Ok(binary)
}
