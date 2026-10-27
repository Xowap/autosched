//! The connections the Settings window tests (`docs/spec/12-application.md`
//! §2).
//!
//! Every **Test** button runs the real client of the service it configures:
//! the Linear `viewer` query, the Everhour `users/me` endpoint, a chat call on
//! the configured OpenRouter model, a listing of the backup prefix, and an
//! `ssh` listing of a remote machine's work reports. That makes the button a
//! claim about the network, so the window must be able to run it against a
//! *fake* too — [`Connections`] is the port, [`LiveConnections`] the real
//! adapter and `FakeConnections` (tests only) the double.
//!
//! The checks take the values the *form* shows, not the stored ones: a Test
//! button next to a field the user just edited must test what they see.

use anyhow::{Context as _, Result};
use async_trait::async_trait;
use autosched_db::settings::{Backup, RemoteMachine};
use object_store::ObjectStore as _;
use object_store::aws::AmazonS3Builder;

/// The authenticated Linear user a Test connection reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinearViewer {
    /// Linear UUID.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Linear UUID of the workspace the viewer belongs to (spec 13).
    pub workspace_id: String,
    /// The workspace's short name in its Linear URLs; the Settings window
    /// shows it as the account's detected workspace (spec 12 §2).
    pub workspace_url_key: String,
}

/// The authenticated Everhour user a Test connection reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EverhourUser {
    /// Everhour user id.
    pub id: String,
    /// Display name.
    pub name: String,
}

/// What an `ssh` listing of one machine's work reports found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportsCheck {
    /// Report files.
    pub files: usize,
    /// Their total size in bytes.
    pub bytes: u64,
}

/// A port for the connections the Test buttons check.
#[async_trait]
pub trait Connections: Send + Sync + 'static {
    /// Run the Linear `viewer` query of an account.
    async fn linear(&self, base_url: &str, api_key: &str) -> Result<LinearViewer>;

    /// Ask an Everhour account who it is (`users/me`).
    async fn everhour(&self, base_url: &str, api_key: &str) -> Result<EverhourUser>;

    /// Send one chat call to `model` and return its raw reply.
    async fn openrouter(&self, base_url: &str, api_key: &str, model: &str) -> Result<String>;

    /// List the backup prefix and return how many objects it holds.
    async fn backup(&self, backup: &Backup, access_key: &str, secret_key: &str) -> Result<usize>;

    /// List the work reports of a remote machine over `ssh`.
    async fn reports(&self, machine: &RemoteMachine) -> Result<ReportsCheck>;
}

/// The real clients.
pub struct LiveConnections;

/// The prompt a Test connection sends: small, cheap and JSON (the client asks
/// for a JSON object), so the answer proves the model and the key work.
const PROBE_SYSTEM: &str =
    "You are a connectivity probe. Reply with exactly this JSON object: {\"ok\":true}";
const PROBE_USER: &str = "Reply now.";

#[async_trait]
impl Connections for LiveConnections {
    async fn linear(&self, base_url: &str, api_key: &str) -> Result<LinearViewer> {
        let client = autosched_linear::LinearClient::new(base_url, api_key)
            .with_context(|| format!("Linear client for {base_url}"))?;
        let viewer = client
            .viewer()
            .await
            .context("Linear `viewer` query failed")?;
        Ok(LinearViewer {
            id: viewer.id,
            name: viewer.name,
            workspace_id: viewer.organization.id,
            workspace_url_key: viewer.organization.url_key,
        })
    }

    async fn everhour(&self, base_url: &str, api_key: &str) -> Result<EverhourUser> {
        let client = autosched_everhour::EverhourClient::new(base_url, api_key)
            .with_context(|| format!("Everhour client for {base_url}"))?;
        let user = client.user().await.context("Everhour `users/me` failed")?;
        Ok(EverhourUser {
            id: user.id,
            name: user.name,
        })
    }

    async fn openrouter(&self, base_url: &str, api_key: &str, model: &str) -> Result<String> {
        let client = autosched_estimate::OpenRouterClient::new(base_url, api_key)
            .with_context(|| format!("OpenRouter client for {base_url}"))?;
        let reply = client
            .chat(
                model,
                &[
                    autosched_estimate::ChatMessage::System(PROBE_SYSTEM.to_owned()),
                    autosched_estimate::ChatMessage::User(PROBE_USER.to_owned()),
                ],
            )
            .await
            .with_context(|| format!("chat completion on {model} failed"))?;
        Ok(reply)
    }

    async fn backup(&self, backup: &Backup, access_key: &str, secret_key: &str) -> Result<usize> {
        use futures::TryStreamExt as _;

        let store = store(backup, access_key, secret_key)?;
        let prefix = object_store::path::Path::from(backup.prefix.as_str());
        let objects: Vec<_> = store
            .list(Some(&prefix))
            .try_collect()
            .await
            .with_context(|| format!("listing {}/ in bucket {}", backup.prefix, backup.bucket))?;
        Ok(objects.len())
    }

    async fn reports(&self, machine: &RemoteMachine) -> Result<ReportsCheck> {
        let shell = autosched_worklog::SshShell::for_remote(machine);
        let files = autosched_worklog::list_reports(&shell, &machine.path)
            .await
            .map_err(|failure| anyhow::anyhow!("{failure}"))
            .with_context(|| format!("listing {} on {}", machine.path, machine.ssh))?;
        Ok(ReportsCheck {
            files: files.len(),
            bytes: files.iter().map(|(_, size)| size).sum(),
        })
    }
}

/// The S3 store of a configured backup (`docs/spec/07-replication.md`: path
/// style requests, so a self-hosted S3 gateway works too).
///
/// The WAL shipper of `docs/spec/12` §5 builds its store with this as well.
pub fn store(
    backup: &Backup,
    access_key: &str,
    secret_key: &str,
) -> Result<object_store::aws::AmazonS3> {
    AmazonS3Builder::new()
        .with_endpoint(&backup.endpoint)
        .with_region(&backup.region)
        .with_bucket_name(&backup.bucket)
        .with_virtual_hosted_style_request(false)
        // A local gateway (the e2e SeaweedFS of spec 10) speaks plain HTTP.
        .with_allow_http(true)
        .with_access_key_id(access_key)
        .with_secret_access_key(secret_key)
        .build()
        .with_context(|| {
            format!(
                "S3 store for bucket {} at {}",
                backup.bucket, backup.endpoint
            )
        })
}

/// The connections the tests and the screenshot runs use: they answer without
/// a network, so a UI test never depends on a real service — and never needs
/// a real secret.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug)]
pub struct FakeConnections {
    /// What every Linear test answers.
    pub linear: std::result::Result<LinearViewer, String>,
    /// What every Everhour test answers.
    pub everhour: std::result::Result<EverhourUser, String>,
    /// What every OpenRouter test answers.
    pub openrouter: std::result::Result<String, String>,
    /// What every backup test answers.
    pub backup: std::result::Result<usize, String>,
    /// What every remote listing answers.
    pub reports: std::result::Result<ReportsCheck, String>,
}

#[cfg(any(test, feature = "test-support"))]
impl Default for FakeConnections {
    /// Every check succeeds, with values that name themselves as fakes.
    fn default() -> Self {
        Self {
            linear: Ok(LinearViewer {
                id: "viewer-fake".to_owned(),
                name: "Fake Viewer".to_owned(),
                workspace_id: "workspace-fake".to_owned(),
                workspace_url_key: "fake-workspace".to_owned(),
            }),
            everhour: Ok(EverhourUser {
                id: "9001".to_owned(),
                name: "Fake User".to_owned(),
            }),
            openrouter: Ok(r#"{"ok":true}"#.to_owned()),
            backup: Ok(3),
            reports: Ok(ReportsCheck {
                files: 2,
                bytes: 512,
            }),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl FakeConnections {
    /// The answers of the demo dataset: the demo Linear account reports its own
    /// viewer and workspace (`crate::demo::viewer`), so a screenshot of a Test
    /// connection shows the account it was seeded with — and a scenario that
    /// runs one leaves the demo database as it found it.
    pub fn demo() -> Self {
        let viewer = crate::demo::viewer();
        Self {
            linear: Ok(LinearViewer {
                id: viewer.id,
                name: viewer.name,
                workspace_id: viewer.organization.id,
                workspace_url_key: viewer.organization.url_key,
            }),
            ..Self::default()
        }
    }

    /// Every check fails with `message` — the error path of a Test button.
    pub fn failing(message: &str) -> Self {
        Self {
            linear: Err(message.to_owned()),
            everhour: Err(message.to_owned()),
            openrouter: Err(message.to_owned()),
            backup: Err(message.to_owned()),
            reports: Err(message.to_owned()),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl Connections for FakeConnections {
    async fn linear(&self, _base_url: &str, _api_key: &str) -> Result<LinearViewer> {
        fake(self.linear.clone())
    }

    async fn everhour(&self, _base_url: &str, _api_key: &str) -> Result<EverhourUser> {
        fake(self.everhour.clone())
    }

    async fn openrouter(&self, _base_url: &str, _api_key: &str, _model: &str) -> Result<String> {
        fake(self.openrouter.clone())
    }

    async fn backup(
        &self,
        _backup: &Backup,
        _access_key: &str,
        _secret_key: &str,
    ) -> Result<usize> {
        fake(self.backup.clone())
    }

    async fn reports(&self, _machine: &RemoteMachine) -> Result<ReportsCheck> {
        fake(self.reports.clone())
    }
}

/// Turn a fake answer into the result the port returns.
#[cfg(any(test, feature = "test-support"))]
fn fake<T>(answer: std::result::Result<T, String>) -> Result<T> {
    answer.map_err(|message| anyhow::anyhow!("{message}"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[tokio::test]
    async fn the_fake_answers_every_check_without_a_network() {
        let fake = FakeConnections::default();
        assert_eq!(
            fake.linear("https://a", "k").await.unwrap().name,
            "Fake Viewer"
        );
        assert_eq!(fake.everhour("https://a", "k").await.unwrap().id, "9001");
        assert_eq!(
            fake.openrouter("https://a", "k", "m").await.unwrap(),
            r#"{"ok":true}"#
        );
        assert_eq!(fake.backup(&Backup::default(), "k", "s").await.unwrap(), 3);
        assert_eq!(
            fake.reports(&RemoteMachine::default()).await.unwrap().files,
            2
        );
    }

    #[tokio::test]
    async fn the_failing_fake_reports_its_message() {
        let fake = FakeConnections::failing("invalid API key");
        let error = fake.linear("https://a", "k").await.unwrap_err();
        assert_eq!(error.to_string(), "invalid API key");
    }

    #[test]
    fn the_s3_store_of_a_backup_carries_the_spec_settings() {
        let backup = Backup {
            enabled: true,
            endpoint: "http://localhost:8333".to_owned(),
            region: "ams3".to_owned(),
            bucket: "autosched".to_owned(),
            prefix: "autosched".to_owned(),
        };
        assert!(store(&backup, "key", "secret").is_ok());
    }
}
