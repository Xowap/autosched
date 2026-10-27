//! A user-level `sshd` on a private port (`docs/spec/10-e2e.md`, E1).
//!
//! E2E-1 needs a **real** remote machine to read work reports from: the ssh
//! path of `docs/spec/05-work-reports.md` §5 must run the real `ssh` binary
//! against a real daemon. This fixture starts `/usr/sbin/sshd` on
//! `127.0.0.1:<free port>` with everything of its own inside the scenario
//! directory: a throwaway host key, a throwaway client key, and an
//! `AuthorizedKeysFile` pointing at that client key. The user's `~/.ssh`
//! configuration and keys are never read (the client always passes
//! `-F /dev/null`) and never written (the known-hosts file is the fixture's).
//!
//! The daemon runs as the current user and serves the current user's own
//! filesystem, exactly like an ssh login to this machine would; the fixture
//! only owns the port, the keys and the configuration, and kills the PID it
//! started when the scenario ends.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};

use crate::prereq;

/// How long the daemon may take to accept a connection.
const READY_TIMEOUT: Duration = Duration::from_secs(20);

/// A real sshd on a private port.
pub struct Sshd {
    dir: PathBuf,
    port: u16,
    user: String,
    child: Child,
}

impl Sshd {
    /// Start a daemon whose keys, configuration and logs live under `parent`.
    pub fn start(parent: &Path) -> Result<Self> {
        prereq::require(&prereq::conversations())?;
        let dir = parent.join("sshd");
        // The fixture owns this directory: a previous run's keys would make
        // `ssh-keygen` refuse to write new ones, and they are worthless anyway.
        if dir.exists() {
            std::fs::remove_dir_all(&dir).with_context(|| format!("clearing {}", dir.display()))?;
        }
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;

        let host_key = dir.join("host_key");
        let client_key = dir.join("client_key");
        keypair(&host_key)?;
        keypair(&client_key)?;
        let authorized = dir.join("authorized_keys");
        std::fs::copy(client_key.with_extension("pub"), &authorized)
            .with_context(|| format!("writing {}", authorized.display()))?;
        std::fs::set_permissions(&authorized, permissions(0o600))?;
        std::fs::set_permissions(&host_key, permissions(0o600))?;

        let user = user_name()?;
        let port = free_port()?;
        let config = dir.join("sshd_config");
        std::fs::write(
            &config,
            config_text(&dir, &host_key, &authorized, port, &user),
        )
        .with_context(|| format!("writing {}", config.display()))?;

        let log = dir.join("sshd.log");
        let err =
            std::fs::File::create(&log).with_context(|| format!("creating {}", log.display()))?;
        let child = Command::new("/usr/sbin/sshd")
            .arg("-D")
            .arg("-f")
            .arg(&config)
            .arg("-E")
            .arg(&log)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(err))
            .spawn()
            .context("starting the scenario's sshd")?;

        let fixture = Self {
            dir,
            port,
            user,
            child,
        };
        fixture.await_ready()?;
        Ok(fixture)
    }

    /// The ssh destination of this daemon (`user@127.0.0.1`).
    pub fn destination(&self) -> String {
        format!("{}@127.0.0.1", self.user)
    }

    /// The extra `ssh` arguments a `work_reports.remote` entry needs to reach
    /// this daemon: the private port, the throwaway key, no user
    /// configuration, and the fixture's own known-hosts file.
    ///
    /// `docs/spec/05-work-reports.md` §5 adds `-o BatchMode=yes
    /// -o ConnectTimeout=10` itself ([`autosched_worklog::SshShell`]).
    pub fn ssh_args(&self) -> Vec<String> {
        let mut args = vec!["-F".to_owned(), "/dev/null".to_owned()];
        args.extend(["-p".to_owned(), self.port.to_string()]);
        args.extend([
            "-i".to_owned(),
            self.dir.join("client_key").display().to_string(),
        ]);
        args.extend([
            "-o".to_owned(),
            format!(
                "UserKnownHostsFile={}",
                self.dir.join("known_hosts").display()
            ),
        ]);
        // The daemon's host key is made for this run; trusting it is the point
        // of the fixture, and the file it is remembered in is the fixture's.
        args.extend([
            "-o".to_owned(),
            "StrictHostKeyChecking=accept-new".to_owned(),
        ]);
        args
    }

    /// Run one command through the real `ssh` binary and return its stdout.
    pub fn run(&self, command: &str) -> Result<String> {
        let mut args = vec!["-o".to_owned(), "BatchMode=yes".to_owned()];
        args.extend(["-o".to_owned(), "ConnectTimeout=10".to_owned()]);
        args.extend(self.ssh_args());
        args.push(self.destination());
        args.push(command.to_owned());

        let out = Command::new("ssh")
            .args(&args)
            .output()
            .context("running the scenario's ssh")?;
        if !out.status.success() {
            bail!(
                "ssh {command:?} failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Wait until the daemon answers a real `ssh` call.
    fn await_ready(&self) -> Result<()> {
        let deadline = Instant::now() + READY_TIMEOUT;
        let log = self.dir.join("sshd.log");
        loop {
            match self.run("true") {
                Ok(_) => return Ok(()),
                Err(error) if Instant::now() >= deadline => {
                    bail!(
                        "the scenario's sshd on port {} never answered: {error}; its log is {}",
                        self.port,
                        log.display()
                    );
                }
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        // Only the daemon this fixture started: sshd -D is a single process
        // (no re-exec), and it removes nothing of the scenario's.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The configuration of one scenario daemon.
fn config_text(dir: &Path, host_key: &Path, authorized: &Path, port: u16, user: &str) -> String {
    let mut config = String::new();
    for (key, value) in [
        ("Port", port.to_string()),
        ("ListenAddress", "127.0.0.1".to_owned()),
        ("HostKey", host_key.display().to_string()),
        ("PidFile", dir.join("sshd.pid").display().to_string()),
        ("AuthorizedKeysFile", authorized.display().to_string()),
        ("StrictModes", "no".to_owned()),
        ("PasswordAuthentication", "no".to_owned()),
        ("KbdInteractiveAuthentication", "no".to_owned()),
        ("PubkeyAuthentication", "yes".to_owned()),
        ("UsePAM", "no".to_owned()),
        ("PermitRootLogin", "no".to_owned()),
        ("AllowUsers", user.to_owned()),
        ("LogLevel", "VERBOSE".to_owned()),
    ] {
        config.push_str(&format!("{key} {value}\n"));
    }
    config
}

/// Generate a throwaway ed25519 key pair with the real `ssh-keygen`.
fn keypair(path: &Path) -> Result<()> {
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "autosched-e2e"])
        .arg("-f")
        .arg(path)
        .output()
        .context("running ssh-keygen")?;
    if !out.status.success() {
        bail!(
            "ssh-keygen for {} failed ({}): {}",
            path.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The login name of the current user.
fn user_name() -> Result<String> {
    let out = Command::new("id")
        .arg("-un")
        .output()
        .context("running id")?;
    if !out.status.success() {
        bail!("`id -un` failed ({})", out.status);
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if name.is_empty() {
        bail!("`id -un` gave no user name");
    }
    Ok(name)
}

/// A port that is free right now on the loopback interface.
fn free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("asking for a free port")?;
    Ok(listener.local_addr().context("reading the port")?.port())
}

/// `std::fs::Permissions` for a mode.
fn permissions(mode: u32) -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::Permissions::from_mode(mode)
}
