//! The clients the background jobs run against
//! (`docs/spec/12-application.md` §5).
//!
//! The jobs themselves are orchestration: they read the settings and the
//! secrets, call the library crates and record what happened. What they talk
//! *to* is this port — [`JobClients`] — so a test can run the real pipeline
//! (sync, ingestion, estimation, replication) against the local servers and
//! the in-memory object store of `docs/spec/09-testing.md` instead of Linear,
//! OpenRouter or S3.
//!
//! [`LiveJobClients`] builds the production clients through
//! [`crate::clients`], the same builders the Settings window's Test buttons
//! use.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use autosched_core::clock::Clock;
use autosched_estimate::{AspectExtractor, Embedder};
use autosched_linear::LinearClient;
use sea_orm::DatabaseConnection;

use crate::clients;
use crate::jobs::backup::{Backup, LiveBackup};

/// The estimation pipeline's two clients (spec 06 §1, §2).
pub struct Estimation {
    /// The chat client that extracts the aspects.
    pub extractor: Arc<dyn AspectExtractor>,
    /// The embedding client.
    pub embedder: Arc<dyn Embedder>,
}

/// Everything a job needs to reach the outside world.
#[async_trait]
pub trait JobClients: Send + Sync + 'static {
    /// The Linear GraphQL client of one account.
    fn linear(&self, base_url: &str, api_key: &str) -> Result<LinearClient>;

    /// The estimation clients of the configured OpenRouter endpoint.
    fn estimation(
        &self,
        base_url: &str,
        api_key: &str,
        chat_model: &str,
        embedding_model: &str,
    ) -> Result<Estimation>;

    /// The WAL shipper of one backup configuration (spec 07).
    fn backup(&self, spec: &BackupSpecRef<'_>) -> Result<Arc<dyn Backup>>;
}

/// What building a shipper needs: the configuration, the database it ships and
/// the clock its generation ids are stamped with.
pub struct BackupSpecRef<'a> {
    /// The resolved settings and keys.
    pub spec: &'a crate::jobs::backup::BackupSpec,
    /// The file the database lives in (the shipper needs the path: it reads
    /// the `-wal` file itself).
    pub database_path: &'a Path,
    /// The open connection (the shipper owns the checkpoints).
    pub database: &'a DatabaseConnection,
    /// The clock of the generation ids and the status timestamps.
    pub clock: Arc<dyn Clock>,
}

/// The production clients.
pub struct LiveJobClients;

#[async_trait]
impl JobClients for LiveJobClients {
    fn linear(&self, base_url: &str, api_key: &str) -> Result<LinearClient> {
        clients::linear(base_url, api_key)
    }

    fn estimation(
        &self,
        base_url: &str,
        api_key: &str,
        chat_model: &str,
        embedding_model: &str,
    ) -> Result<Estimation> {
        let client = clients::openrouter(base_url, api_key)?;
        Ok(Estimation {
            extractor: Arc::new(autosched_estimate::OpenRouterExtractor::new(
                client.clone(),
                chat_model,
            )),
            embedder: Arc::new(autosched_estimate::OpenRouterEmbedder::new(
                client,
                embedding_model,
            )),
        })
    }

    fn backup(&self, request: &BackupSpecRef<'_>) -> Result<Arc<dyn Backup>> {
        let settings = request.spec.settings();
        let store = Arc::new(clients::s3(
            settings,
            &request.spec.access_key(),
            &request.spec.secret_key(),
        )?);
        Ok(Arc::new(LiveBackup::new(
            request.database_path.to_path_buf(),
            request.database.clone(),
            store,
            settings.prefix.clone(),
            Arc::clone(&request.clock),
            // Spec 07 §Shipping: the WAL is inspected every second.
            Duration::from_secs(1),
        )))
    }
}

#[cfg(any(test, feature = "test-support"))]
use autosched_estimate::{FakeEmbedder, FakeExtractor};

/// A test double (only compiled for tests and the screenshot runs).
///
/// It overrides *where* the clients point, not what the jobs do: Linear goes
/// to the local mock server a test runs (spec 02 §Testability), the estimation
/// pair is the deterministic offline one unless a test points at a local
/// endpoint, and the backup is the fake shipper of [`crate::jobs::backup`].
#[cfg(any(test, feature = "test-support"))]
pub struct FakeJobClients {
    linear_base_url: String,
    openrouter_base_url: Option<String>,
    backup: Arc<dyn Backup>,
}

#[cfg(any(test, feature = "test-support"))]
impl FakeJobClients {
    /// Clients whose Linear accounts answer from `linear_base_url` and whose
    /// backup is `backup`.
    pub fn new(linear_base_url: impl Into<String>, backup: Arc<dyn Backup>) -> Self {
        Self {
            linear_base_url: linear_base_url.into(),
            openrouter_base_url: None,
            backup,
        }
    }

    /// Point the estimation pipeline at a local endpoint (a `wiremock`
    /// server), instead of the offline extractor and embedder.
    pub fn with_openrouter(mut self, base_url: impl Into<String>) -> Self {
        self.openrouter_base_url = Some(base_url.into());
        self
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl JobClients for FakeJobClients {
    fn linear(&self, _base_url: &str, api_key: &str) -> Result<LinearClient> {
        clients::linear(&self.linear_base_url, api_key)
    }

    fn estimation(
        &self,
        _base_url: &str,
        api_key: &str,
        chat_model: &str,
        embedding_model: &str,
    ) -> Result<Estimation> {
        match &self.openrouter_base_url {
            Some(base_url) => {
                let client = clients::openrouter(base_url, api_key)?;
                Ok(Estimation {
                    extractor: Arc::new(autosched_estimate::OpenRouterExtractor::new(
                        client.clone(),
                        chat_model,
                    )),
                    embedder: Arc::new(autosched_estimate::OpenRouterEmbedder::new(
                        client,
                        embedding_model,
                    )),
                })
            }
            // The offline pipeline of spec 06 §2: deterministic, no network.
            None => Ok(Estimation {
                extractor: Arc::new(FakeExtractor::new()),
                embedder: Arc::new(FakeEmbedder::new()),
            }),
        }
    }

    fn backup(&self, _request: &BackupSpecRef<'_>) -> Result<Arc<dyn Backup>> {
        Ok(Arc::clone(&self.backup))
    }
}
