//! Remote ingestion through the **real** `ssh` binary against a throwaway
//! user-level `sshd` on a loopback port (spec 05 §5).
//!
//! The fake shell of `tests/common` checks the command strings; this test
//! checks the other half: that [`SshShell`] with the `ssh_args` of a
//! `[[worklog.remote]]` entry really logs in, that the `find`/`tail` commands
//! survive the login shell's quoting, and that the byte offsets line up with
//! what the remote `tail -c +N` returns.
//!
//! It needs the system `sshd`, `ssh` and `ssh-keygen` binaries; on a machine
//! without them (or without loopback networking) it prints a notice and
//! returns — the e2e harness of spec 10 owns the canonical sshd fixture.

mod common;

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use autosched_db::settings::RemoteMachine;
use autosched_worklog::{SshShell, ingest_remote};
use common::{activity, append_file, at, jsonl, marker, memory_db, write_file};
use tempfile::TempDir;

const SSHD: &str = "/usr/sbin/sshd";

/// A `sshd` of our own on 127.0.0.1, killed (with its key material) on drop.
struct Sshd {
    child: Child,
    _dir: TempDir,
    port: u16,
    client_key: PathBuf,
    user: String,
}

impl Sshd {
    /// Start one, or `None` when the machine has no sshd to start.
    fn start() -> Option<Self> {
        if !Path::new(SSHD).exists() {
            eprintln!("skipping: {SSHD} is not installed");
            return None;
        }
        let dir = TempDir::new().expect("sshd temp dir");
        let path = dir.path();
        let host_key = path.join("host_ed25519");
        let client_key = path.join("client_ed25519");
        keygen(&host_key);
        keygen(&client_key);

        let authorized = path.join("authorized_keys");
        // ssh-keygen writes the public key next to the private one as `<key>.pub`.
        std::fs::copy(client_key.with_extension("pub"), &authorized).expect("authorized_keys");
        let port = free_port();
        let config = path.join("sshd_config");
        std::fs::write(
            &config,
            format!(
                "Port {port}\n\
                 ListenAddress 127.0.0.1\n\
                 HostKey {host_key}\n\
                 PidFile {pid}\n\
                 AuthorizedKeysFile {authorized}\n\
                 StrictModes no\n\
                 UsePAM no\n\
                 PasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\n\
                 PubkeyAuthentication yes\n",
                host_key = host_key.display(),
                pid = path.join("sshd.pid").display(),
                authorized = authorized.display(),
            ),
        )
        .expect("sshd config");

        let log = path.join("sshd.log");
        let child = Command::new(SSHD)
            .args(["-D", "-f"])
            .arg(&config)
            .arg("-E")
            .arg(&log)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start sshd");

        let server = Self {
            child,
            _dir: dir,
            port,
            client_key,
            user: std::env::var("USER").expect("USER"),
        };
        server.await_listening(&log);
        Some(server)
    }

    /// Wait for the port to accept connections; the log of a sshd that died on
    /// startup is part of the failure message.
    fn await_listening(&self, log: &Path) {
        let address: SocketAddr = ([127, 0, 0, 1], self.port).into();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!(
            "sshd never listened on {address}: {}",
            std::fs::read_to_string(log).unwrap_or_default()
        );
    }

    /// The `ssh` arguments the `[[worklog.remote]]` entry carries for this
    /// server: our key and port, and none of the user's own ssh config.
    fn ssh_args(&self) -> Vec<String> {
        let port = self.port.to_string();
        [
            "-F",
            "/dev/null",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-i",
            &self.client_key.display().to_string(),
            "-p",
            &port,
        ]
        .map(str::to_owned)
        .to_vec()
    }

    /// The `ssh` destination of the entry.
    fn destination(&self) -> String {
        format!("{}@127.0.0.1", self.user)
    }

    /// The `[[worklog.remote]]` entry of `root` on this server.
    fn entry(&self, name: &str, root: &Path) -> RemoteMachine {
        RemoteMachine {
            name: name.to_owned(),
            ssh: self.destination(),
            path: root.display().to_string(),
            ssh_args: self.ssh_args(),
        }
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `ssh-keygen -q -t ed25519 -N "" -f <path>`.
fn keygen(path: &Path) {
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run ssh-keygen");
    assert!(status.success(), "ssh-keygen failed for {}", path.display());
}

/// A port nobody listens on right now.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind a free port")
        .local_addr()
        .expect("local addr")
        .port()
}

/// A remote tree with one live file holding a marker and an activity.
fn tree() -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("work-report temp dir");
    let root = dir.path().join("zbook");
    write_file(
        &root.join("live/2026-10-26.jsonl"),
        &jsonl(&[
            activity("r1", "ses_r", "2026-10-26T09:00:00Z", "user", "m1"),
            marker(
                "r2",
                "ses_r",
                "2026-10-26T09:00:00Z",
                "KFF-129",
                "user_intent",
                0.8,
                "m1",
            ),
        ]),
        at("2026-10-26T10:00:00Z"),
    );
    // The heartbeat of the loaded plugin lives in the same tree (spec 05 §3):
    // the remote listing looks for `*.jsonl` only, so it is not a report file.
    write_file(
        &root.join("plugin.json"),
        &heartbeat(std::process::id()),
        at("2026-10-26T10:00:00Z"),
    );
    (dir, root)
}

/// A heartbeat as the plugin writes it (`plugins/work-report/src/heartbeat.ts`,
/// spec 05 §3), naming the process `pid`.
fn heartbeat(pid: u32) -> String {
    format!(
        "{{\"version\":\"0.1.0\",\"loaded_at\":\"2026-10-26T09:00:00Z\",\
         \"last_seen\":\"2026-10-26T10:00:00Z\",\"pid\":{pid}}}\n"
    )
}

/// A process id nothing runs under any more: a child that has been reaped.
fn reaped_pid() -> u32 {
    let mut child = std::process::Command::new("true")
        .spawn()
        .expect("`true` starts");
    let pid = child.id();
    child.wait().expect("`true` ends");
    pid
}

#[tokio::test]
async fn ssh_ingests_a_remote_tree_and_resumes_at_the_cursor() {
    let Some(sshd) = Sshd::start() else {
        return;
    };
    let (_dir, root) = tree();
    let entry = sshd.entry("laptop", &root);
    let db = memory_db().await;

    let summary = ingest_remote(
        &db,
        &SshShell::for_remote(&entry),
        &entry,
        at("2026-10-27T10:00:00Z"),
    )
    .await
    .expect("ssh ingestion");

    assert_eq!(summary.name, "laptop");
    assert_eq!(summary.files, 1);
    assert_eq!(summary.events, 2);
    assert_eq!(summary.written, 2);
    assert!(summary.failures.is_empty(), "{:?}", summary.failures);
    assert_eq!(
        autosched_db::repo::worklog::events(&db)
            .await
            .expect("events")
            .len(),
        2
    );

    // Append over the real transport: only the new bytes must come back.
    let line = activity("r3", "ses_r", "2026-10-26T09:30:00Z", "user", "m2");
    append_file(&root.join("live/2026-10-26.jsonl"), &format!("{line}\n"));

    let summary = ingest_remote(
        &db,
        &SshShell::for_remote(&entry),
        &entry,
        at("2026-10-27T10:02:00Z"),
    )
    .await
    .expect("second ssh ingestion");

    assert_eq!(summary.files, 1);
    assert_eq!(
        summary.bytes,
        (line.len() + 1) as u64,
        "only the appended line travels"
    );
    assert_eq!(summary.written, 1);
    assert!(summary.failures.is_empty(), "{:?}", summary.failures);
    assert_eq!(
        autosched_db::repo::worklog::events(&db)
            .await
            .expect("events")
            .len(),
        3
    );
}

#[tokio::test]
async fn ssh_reads_the_plugin_state_of_a_remote_machine() {
    let Some(sshd) = Sshd::start() else {
        return;
    };
    let (_dir, root) = tree();
    let entry = sshd.entry("laptop", &root);
    let dir = root.join("plugins/autosched-work-report");
    write_file(
        &dir.join("package.json"),
        "{\"version\":\"0.1.0\"}\n",
        at("2026-10-26T10:00:00Z"),
    );

    // The heartbeat the running OpenCode wrote (spec 05 §3): read through the
    // real transport, so the POSIX chain of the probe survives the login shell.
    let written = autosched_worklog::read_heartbeat(
        &SshShell::for_remote(&entry),
        root.to_str().expect("a UTF-8 path"),
    )
    .await
    .expect("the heartbeat read over ssh")
    .expect("the machine has one");
    assert_eq!(written.version, "0.1.0");
    assert_eq!(written.pid, i64::from(std::process::id()));

    // The liveness probe over the same port (spec 05 §3): the heartbeat names
    // this test's own process, which that machine — the same host, the same
    // user, another session — can see.
    let shell = SshShell::for_remote(&entry);
    assert!(
        autosched_worklog::plugin_running(&shell, i64::from(std::process::id()))
            .await
            .expect("the probe over ssh")
    );

    let status = autosched_worklog::read_plugin(
        &shell,
        root.join("config").to_str().expect("a UTF-8 path"),
        dir.to_str().expect("a UTF-8 path"),
        root.to_str().expect("a UTF-8 path"),
    )
    .await
    .expect("the plugin state read over ssh");
    assert_eq!(status.configured, None);
    assert_eq!(status.legacy.as_deref(), Some("0.1.0"));
    let loaded = status.loaded.expect("the machine loaded the plugin");
    assert_eq!(loaded.heartbeat.pid, i64::from(std::process::id()));
    assert!(loaded.running, "this test's process is right there");

    // An OpenCode that stopped keeps its heartbeat: the same read says so.
    write_file(
        &root.join("plugin.json"),
        &heartbeat(reaped_pid()),
        at("2026-10-26T10:00:00Z"),
    );
    let status = autosched_worklog::read_plugin(
        &shell,
        root.join("config").to_str().expect("a UTF-8 path"),
        dir.to_str().expect("a UTF-8 path"),
        root.to_str().expect("a UTF-8 path"),
    )
    .await
    .expect("the plugin state read over ssh");
    assert!(
        !status.loaded.expect("the heartbeat is still there").running,
        "a process that is gone is the one thing the probe can prove"
    );

    // A machine with no OpenCode loaded and no plugin enabled: two facts, in
    // one read (spec 05 §3).
    let empty = root.join("nothing-here");
    let status = autosched_worklog::read_plugin(
        &SshShell::for_remote(&entry),
        empty.to_str().expect("a UTF-8 path"),
        empty.to_str().expect("a UTF-8 path"),
        empty.to_str().expect("a UTF-8 path"),
    )
    .await
    .expect("the plugin state of a machine that holds nothing");
    assert_eq!(status.configured, None);
    assert_eq!(status.legacy, None);
    assert_eq!(status.loaded, None);
}

#[tokio::test]
async fn a_real_connection_failure_is_surfaced_not_fatal() {
    // Nothing listens on that port: the point is that a real `ssh` failure
    // comes back in the summary instead of ending the run (spec 05 §5).
    let entry = RemoteMachine {
        name: "ghost".to_owned(),
        ssh: "127.0.0.1".to_owned(),
        path: "/nonexistent/work-reports".to_owned(),
        ssh_args: vec![
            "-F".to_owned(),
            "/dev/null".to_owned(),
            "-p".to_owned(),
            free_port().to_string(),
        ],
    };
    let db = memory_db().await;

    let summary = ingest_remote(
        &db,
        &SshShell::for_remote(&entry),
        &entry,
        at("2026-10-27T10:00:00Z"),
    )
    .await
    .expect("an unreachable host is not an error");

    assert_eq!(summary.files, 0);
    assert_eq!(summary.failures.len(), 1);
    assert!(
        summary.failures[0].message.contains("exited with status"),
        "{:?}",
        summary.failures
    );
}
