//! The plugin's S3 upload credentials file (spec 05 §3a).
//!
//! The live plugin of plugin ≥ 0.2.0 uploads its events to the **backup**
//! bucket with a key of its own, the *upload key* of Settings › Work reports
//! (`work_reports/upload_access_key`, `…/upload_secret_key`). The installer
//! writes that key on each machine as
//! `~/.config/autosched/work-report-upload.json` (mode `0600` in a `0700`
//! directory) — through the machine's [`Shell`] **stdin**, never through argv,
//! so no secret ever appears in a process's command line, in a failure, in a
//! log line or in Activity: the command is reported under
//! [`WRITE_CREDENTIALS_LABEL`].
//!
//! The values are JSON-encoded ([`serde::Serialize`]) and each shell word is
//! single-quoted with [`crate::shell::quote`], so a bucket name or a prefix
//! with a space or a quote cannot break out of the command.

use serde::Serialize;

use crate::error::{Error, Result};
use crate::shell::{Shell, quote, shell_path};

/// Name of the credentials file inside its directory (spec 05 §3a).
pub const UPLOAD_CREDENTIALS_FILE: &str = "work-report-upload.json";

/// The credentials file of a remote machine (spec 05 §3a): `~` is expanded by
/// that machine's own shell, the only one that knows its home.
pub const REMOTE_UPLOAD_CREDENTIALS_PATH: &str = "~/.config/autosched/work-report-upload.json";

/// The directory of [`UPLOAD_CREDENTIALS_FILE`] inside a config directory.
pub const UPLOAD_CREDENTIALS_DIR: &str = "autosched";

/// The redacted label a failed credentials write is reported under
/// (spec 05 §3a): the command carries a secret, so its text is never shown.
pub const WRITE_CREDENTIALS_LABEL: &str = "write upload credentials";

/// What the plugin uploads its live events with (spec 05 §3a): the backup's
/// endpoint, region, bucket and prefix, and the upload key.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct UploadCredentials {
    /// S3 endpoint (e.g. `https://ams3.digitaloceanspaces.com`).
    pub endpoint: String,
    /// S3 region.
    pub region: String,
    /// Bucket the live events are uploaded to.
    pub bucket: String,
    /// Object key prefix (the backup's).
    pub prefix: String,
    /// The upload key's access key id.
    pub access_key_id: String,
    /// The upload key's secret access key (never printed).
    pub secret_access_key: String,
}

impl std::fmt::Debug for UploadCredentials {
    /// The secret is never printed, not even here.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadCredentials")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("access_key_id", &self.access_key_id)
            .finish_non_exhaustive()
    }
}

/// The file `credentials` goes into on a machine whose config directory is
/// `config_dir` (spec 05 §3a): the machine-side path, not a shell one.
pub fn upload_credentials_path(config_dir: &std::path::Path) -> std::path::PathBuf {
    config_dir
        .join(UPLOAD_CREDENTIALS_DIR)
        .join(UPLOAD_CREDENTIALS_FILE)
}

/// The `sh` script that writes `payload` at `path` (spec 05 §3a): `umask 077`,
/// the directory created, a temporary file `chmod 600` and `mv` into place, so
/// the plugin never reads a half-written file and the file is the user's own.
///
/// `path` is a shell path: a leading `~` is expanded by the machine's own
/// shell. `payload` is the JSON object, single-quoted so nothing in it is
/// expanded or split.
pub fn upload_credentials_script(path: &str, payload: &str) -> String {
    let parent = path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or(".");
    format!(
        "umask 077\n\
         dir={dir}\n\
         mkdir -p \"$dir\"\n\
         tmp=\"$dir\"/'.{file}.tmp'\n\
         printf %s {payload} > \"$tmp\"\n\
         chmod 600 \"$tmp\"\n\
         mv \"$tmp\" {file_path}\n",
        dir = shell_path(parent),
        file = UPLOAD_CREDENTIALS_FILE,
        payload = quote(payload),
        file_path = shell_path(path),
    )
}

/// Write `credentials` at `path` on the machine behind `shell` (spec 05 §3a).
///
/// The command goes through the shell's stdin ([`Shell::run_labelled`]) and any
/// failure is reported under [`WRITE_CREDENTIALS_LABEL`], never as the command
/// that carries the secret.
pub async fn write_upload_credentials(
    shell: &dyn Shell,
    path: &str,
    credentials: &UploadCredentials,
) -> Result<()> {
    let payload = serde_json::to_string(credentials)
        .map_err(|error| Error::Plugin(format!("the upload credentials: {error}")))?;
    let script = upload_credentials_script(path, &payload);
    let output = shell.run_labelled(&script, WRITE_CREDENTIALS_LABEL).await?;
    output.text(WRITE_CREDENTIALS_LABEL)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::{Arc, Mutex};

    use crate::shell::{CommandOutput, RemoteFailure, ShellFuture};

    use super::*;

    fn credentials() -> UploadCredentials {
        UploadCredentials {
            endpoint: "https://ams3.digitaloceanspaces.com".to_owned(),
            region: "ams3".to_owned(),
            bucket: "autosched-backup".to_owned(),
            prefix: "remy's autosched".to_owned(),
            access_key_id: "DO00UPLOADKEYID".to_owned(),
            secret_access_key: "s3cr3t-upload-key".to_owned(),
        }
    }

    #[test]
    fn the_script_is_the_documented_one() {
        let script = upload_credentials_script(
            "~/.config/autosched/work-report-upload.json",
            r#"{"endpoint":"https://ams3.digitaloceanspaces.com"}"#,
        );
        assert!(script.starts_with("umask 077\n"), "{script}");
        assert!(
            script.contains("dir=\"$HOME\"/'.config/autosched'"),
            "the directory is created with the machine's own home: {script}"
        );
        assert!(script.contains("mkdir -p \"$dir\""), "{script}");
        assert!(script.contains("chmod 600 \"$tmp\""), "{script}");
        assert!(
            script.contains("mv \"$tmp\" \"$HOME\"/'.config/autosched/work-report-upload.json'"),
            "{script}"
        );
        assert!(
            script.contains(
                "printf %s '{\"endpoint\":\"https://ams3.digitaloceanspaces.com\"}' > \"$tmp\""
            ),
            "{script}"
        );

        // An absolute path is used as is.
        let script = upload_credentials_script("/srv/x/upload.json", "{}");
        assert!(script.contains("dir='/srv/x'"), "{script}");
        assert!(
            script.contains("mv \"$tmp\" '/srv/x/upload.json'"),
            "{script}"
        );
    }

    /// A shell that records the label a command was run under and answers with
    /// `output`, so a test sees both what was sent and how it is reported.
    struct Recorder {
        labels: Mutex<Vec<String>>,
        output: CommandOutput,
    }

    impl Shell for Recorder {
        fn run(&self, command: &str) -> ShellFuture<'_> {
            let label = format!("ran: {}", command.lines().next().unwrap_or(""));
            self.labels.lock().unwrap().push(label);
            let output = self.output.clone();
            Box::pin(async move { Ok(output) })
        }

        fn run_labelled(&self, _command: &str, label: &str) -> ShellFuture<'_> {
            self.labels.lock().unwrap().push(label.to_owned());
            let output = self.output.clone();
            Box::pin(async move { Ok(output) })
        }
    }

    #[tokio::test]
    async fn a_failing_write_reports_the_label_and_never_the_secret() {
        let secret = credentials().secret_access_key.clone();
        let shell = Arc::new(Recorder {
            labels: Mutex::new(Vec::new()),
            output: CommandOutput::new(Some(1), "", b"mkdir: permission denied\n".to_vec()),
        });

        let error = write_upload_credentials(
            shell.as_ref(),
            "~/.config/autosched/work-report-upload.json",
            &credentials(),
        )
        .await
        .expect_err("the write failed");
        let shown = format!("{error:#}");
        assert!(
            !shown.contains(&secret),
            "the secret leaked into the failure: {shown}"
        );
        assert!(
            !shown.contains("DO00UPLOADKEYID"),
            "the access key leaked into the failure: {shown}"
        );
        assert!(shown.contains(WRITE_CREDENTIALS_LABEL), "{shown}");
        assert_eq!(
            shell.labels.lock().unwrap().as_slice(),
            [WRITE_CREDENTIALS_LABEL],
            "the command ran (and failed) under the redacted label"
        );
    }

    /// A shell whose `run` leaks the command it was given — the shape a naive
    /// implementation of the port would have: `run_labelled`'s default rewrite
    /// of the failure is what saves the secret here.
    struct LeakyShell;

    impl Shell for LeakyShell {
        fn run(&self, command: &str) -> ShellFuture<'_> {
            let command = command.to_owned();
            Box::pin(async move { Err(RemoteFailure::new(command, "the machine is gone")) })
        }
    }

    #[tokio::test]
    async fn a_default_labelled_run_rewrites_a_leaky_failure() {
        let error = write_upload_credentials(
            &LeakyShell,
            "~/.config/autosched/work-report-upload.json",
            &credentials(),
        )
        .await
        .expect_err("the machine is gone");
        let shown = format!("{error:#}");
        assert!(!shown.contains("s3cr3t-upload-key"), "{shown}");
        assert!(shown.contains(WRITE_CREDENTIALS_LABEL), "{shown}");
    }

    #[test]
    fn the_credentials_never_print_the_secret() {
        let printed = format!("{:?}", credentials());
        assert!(!printed.contains("s3cr3t-upload-key"), "{printed}");
        assert!(printed.contains("autosched-backup"), "{printed}");
    }
}
