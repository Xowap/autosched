//! `Seaweed`: a local SeaweedFS S3 gateway in a container
//! (`docs/spec/10-e2e.md`).
//!
//! S3 is **not** faked: the replication of `docs/spec/07-replication.md` talks
//! to a real S3 API, so the e2e scenario runs a real gateway — the
//! `chrislusf/seaweedfs` image — publishes its S3 port on `127.0.0.1` and
//! creates the bucket through the S3 API itself, with the credentials the app
//! is configured with. The container has a name of its own and is removed by
//! name in [`Seaweed::stop`], never by a pattern.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};

/// The image the gateway comes from.
const IMAGE: &str = "chrislusf/seaweedfs";

/// The container's S3 port (`weed server -s3`).
const CONTAINER_PORT: &str = "8333";

/// How long the gateway may take to answer.
const READY_TIMEOUT: Duration = Duration::from_secs(60);

/// A running SeaweedFS S3 gateway.
pub struct Seaweed {
    container: String,
    endpoint: String,
    bucket: String,
    access_key: String,
    secret_key: String,
    stopped: bool,
}

impl Seaweed {
    /// Start the gateway for a scenario, creating its bucket through the S3
    /// API. `dir` holds the container's configuration and is never shared with
    /// another scenario.
    pub fn start(dir: &Path, name: &str) -> Result<Self> {
        let mut gateway = Self {
            container: format!("autosched-e2e-{name}-{}", std::process::id()),
            endpoint: String::new(),
            bucket: "autosched-e2e".to_owned(),
            access_key: "autosched-e2e-key".to_owned(),
            secret_key: "autosched-e2e-secret".to_owned(),
            stopped: false,
        };
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        gateway.write_identity(dir)?;
        gateway.remove_container();

        let dir = dir.display().to_string();
        let spec = format!("{dir}:/etc/seaweedfs:ro");
        docker(&[
            "run",
            "--rm",
            "-d",
            "--name",
            &gateway.container,
            "-p",
            &format!("127.0.0.1::{CONTAINER_PORT}"),
            "-v",
            &spec,
            IMAGE,
            "server",
            "-s3",
            "-s3.config=/etc/seaweedfs/s3.json",
        ])
        .context("starting the SeaweedFS container")?;

        gateway.endpoint = gateway.published_endpoint()?;
        gateway.wait_ready()?;
        gateway.create_bucket()?;
        Ok(gateway)
    }

    /// The S3 endpoint the app's Backup settings point at.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The bucket, created through the S3 API.
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// Every event a machine uploaded under `prefix`, read back from the bucket
    /// (spec 05 §1, §3a): the live objects the plugin's uploader wrote, as the
    /// JSONL contract of the plugin.
    pub fn live_events(&self, prefix: &str, machine: &str) -> Result<Vec<serde_json::Value>> {
        use futures::TryStreamExt as _;
        use object_store::path::Path as ObjectPath;
        use object_store::{ObjectStore as _, ObjectStoreExt as _};

        let store = object_store::aws::AmazonS3Builder::new()
            .with_endpoint(&self.endpoint)
            .with_region("us-east-1")
            .with_bucket_name(&self.bucket)
            .with_virtual_hosted_style_request(false)
            .with_allow_http(true)
            .with_access_key_id(&self.access_key)
            .with_secret_access_key(&self.secret_key)
            .build()
            .context("building the S3 client of the scenario bucket")?;

        let runtime =
            tokio::runtime::Runtime::new().context("a tokio runtime for the bucket read")?;
        runtime.block_on(async {
            let live = ObjectPath::from(format!("{prefix}/work-reports/{machine}/live"));
            let objects: Vec<object_store::ObjectMeta> =
                store.list(Some(&live)).try_collect().await?;
            let mut events = Vec::new();
            for object in objects {
                let bytes = store.get(&object.location).await?.bytes().await?;
                let text = String::from_utf8_lossy(&bytes);
                for line in text.lines().filter(|line| !line.trim().is_empty()) {
                    events.push(serde_json::from_str(line)?);
                }
            }
            Ok::<_, anyhow::Error>(events)
        })
    }

    /// Wait until `machine` has uploaded at least one live event under `prefix`
    /// (spec 05 §3a: a chunk is uploaded when it is sealed, and the plugin's
    /// cleanup seals the last one when OpenCode stops).
    pub fn wait_live_events(
        &self,
        prefix: &str,
        machine: &str,
        timeout: Duration,
    ) -> Result<Vec<serde_json::Value>> {
        self.wait_live_events_until(prefix, machine, timeout, |events| !events.is_empty())
    }

    /// Wait until `accept` holds for the live events of `machine`, or `timeout`
    /// elapses — the events read when it did.
    ///
    /// The plugin uploads on a timer and on cleanup, so the object of a run may
    /// land a moment after `opencode run` returned: a caller that needs a
    /// particular ticket in the bucket waits for it, and the assertions that
    /// follow say what was missing when it never arrives.
    pub fn wait_live_events_until(
        &self,
        prefix: &str,
        machine: &str,
        timeout: Duration,
        accept: impl Fn(&[serde_json::Value]) -> bool,
    ) -> Result<Vec<serde_json::Value>> {
        let deadline = Instant::now() + timeout;
        loop {
            let events = self.live_events(prefix, machine)?;
            if accept(&events) || Instant::now() >= deadline {
                return Ok(events);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// The access key id, as `Settings › Backup` stores it.
    pub fn access_key(&self) -> &str {
        &self.access_key
    }

    /// The secret access key, as `Settings › Backup` stores it (in the
    /// keyring).
    pub fn secret_key(&self) -> &str {
        &self.secret_key
    }

    /// The container's name, for a scenario that inspects it.
    pub fn container(&self) -> &str {
        &self.container
    }

    /// The `Settings › Backup` of an app that ships into this gateway under
    /// `prefix` (`docs/spec/12-application.md` §2, `docs/spec/07-replication.md`):
    /// endpoint, region and bucket — the credentials are not settings (they
    /// belong to the keyring), so a scenario stores [`Seaweed::access_key`] and
    /// [`Seaweed::secret_key`] there itself.
    pub fn backup_settings(&self, prefix: &str) -> autosched_db::settings::Backup {
        autosched_db::settings::Backup {
            enabled: true,
            endpoint: self.endpoint.clone(),
            region: "us-east-1".to_owned(),
            bucket: self.bucket.clone(),
            prefix: prefix.to_owned(),
        }
    }

    /// Remove the container (idempotent).
    fn stop(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        self.remove_container();
        Ok(())
    }

    /// The identity configuration of the gateway: one user with the rights the
    /// app needs, and nothing else (`-s3.config`).
    fn write_identity(&self, dir: &Path) -> Result<()> {
        let config = serde_json::json!({
            "identities": [ {
                "name": "autosched-e2e",
                "credentials": [ {
                    "accessKey": self.access_key,
                    "secretKey": self.secret_key,
                } ],
                "actions": [ "Admin", "Read", "Write", "List", "Tagging" ],
            } ],
        });
        let path = dir.join("s3.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&config)?)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    /// The host endpoint of the published S3 port.
    fn published_endpoint(&self) -> Result<String> {
        let out = docker(&["port", &self.container, CONTAINER_PORT])?;
        let address = out
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("127.0.0.1:"))
            .with_context(|| format!("docker published no S3 port: {out:?}"))?;
        Ok(format!("http://{address}"))
    }

    /// Wait until the gateway answers HTTP at all.
    fn wait_ready(&self) -> Result<()> {
        let deadline = Instant::now() + READY_TIMEOUT;
        let mut last = String::from("no answer");
        while Instant::now() < deadline {
            match http_code(&format!("{}/", self.endpoint)) {
                Ok(code) if code != "000" => return Ok(()),
                Ok(code) => last = format!("HTTP {code}"),
                Err(error) => last = format!("{error:#}"),
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        bail!(
            "the SeaweedFS gateway at {} did not answer within {:?} ({last})",
            self.endpoint,
            READY_TIMEOUT
        )
    }

    /// Create the bucket through the S3 API, with a signed request.
    fn create_bucket(&self) -> Result<()> {
        let url = format!("{}/{}", self.endpoint, self.bucket);
        let out = Command::new("curl")
            .args([
                "-s",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                "--aws-sigv4",
                "aws:amz:us-east-1:s3",
                "--user",
                &format!("{}:{}", self.access_key, self.secret_key),
                "-X",
                "PUT",
                &url,
            ])
            .output()
            .context("creating the S3 bucket")?;
        let code = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if code != "200" {
            bail!("PUT {url} answered HTTP {code} (bucket creation through the S3 API)");
        }
        Ok(())
    }

    /// Remove the container of this scenario, by name.
    fn remove_container(&self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.container])
            .output();
    }
}

impl Drop for Seaweed {
    fn drop(&mut self) {
        // A leaked container would keep a port and 500 MB of the user's
        // machine; the name is the one this fixture chose.
        let _ = self.stop();
    }
}

/// Run a docker command, failing with its stderr.
fn docker(args: &[&str]) -> Result<String> {
    let out = Command::new("docker")
        .args(args)
        .output()
        .context("running docker")?;
    if !out.status.success() {
        bail!(
            "docker {} failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The HTTP status of a plain GET, `000` when nothing answered.
fn http_code(url: &str) -> Result<String> {
    let out = Command::new("curl")
        .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", url])
        .output()
        .with_context(|| format!("GET {url}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
