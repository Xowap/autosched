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
use autosched_worklog::Shell;
use sea_orm::DatabaseConnection;

use crate::machines::Machine;

use autosched_everhour::ExportApi;

use crate::clients;
use crate::jobs::backup::{Backup, LiveBackup};

/// The estimation pipeline's two clients (spec 06 §1, §2).
pub struct Estimation {
    /// The chat client that extracts the aspects.
    pub extractor: Arc<dyn AspectExtractor>,
    /// The embedding client.
    pub embedder: Arc<dyn Embedder>,
}

/// The estimation pair of an OpenRouter endpoint: the chat client that
/// extracts the aspects and the embedding client (spec 06 §1, §2).
pub(crate) fn openrouter_pair(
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

    /// The S3 object store of a configured backup (spec 05 §5): the same
    /// client the shipper uses, read here for the machines' live events.
    fn object_store(
        &self,
        backup: &autosched_db::settings::Backup,
        access_key: &str,
        secret_key: &str,
    ) -> Result<Arc<dyn object_store::ObjectStore>>;

    /// The Everhour client of one account (spec 11 §2, spec 13). The Export to
    /// Everhour preview and the export job post through it.
    fn everhour(&self, base_url: &str, api_key: &str) -> Result<Arc<dyn ExportApi>>;

    /// The shell of one machine: the plugin installer and the history backfill
    /// of spec 05 §3, §4 run through it (this machine included).
    fn machine(&self, machine: &Machine) -> Arc<dyn Shell>;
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
pub struct LiveJobClients {
    /// Whether this process is a demo: its work-report actions then run on
    /// [`DemoShell`](crate::machines::DemoShell), which runs nothing
    /// (`docs/spec/09-testing.md` §Demo dataset).
    demo: bool,
}

impl LiveJobClients {
    /// The clients of the running application: a work-report action runs on the
    /// machine's own shell ([`live_shell`](crate::machines::live_shell)).
    pub fn live() -> Self {
        Self { demo: false }
    }

    /// The clients of `--demo`: everything is the production client, except
    /// that a machine is never asked to run a command.
    pub fn demo() -> Self {
        Self { demo: true }
    }
}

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
        openrouter_pair(base_url, api_key, chat_model, embedding_model)
    }

    fn everhour(&self, base_url: &str, api_key: &str) -> Result<Arc<dyn ExportApi>> {
        Ok(Arc::new(autosched_everhour::EverhourClient::new(
            base_url, api_key,
        )?))
    }

    fn machine(&self, machine: &Machine) -> Arc<dyn Shell> {
        match self.demo {
            true => Arc::new(crate::machines::DemoShell),
            false => crate::machines::live_shell(machine),
        }
    }

    fn backup(&self, request: &BackupSpecRef<'_>) -> Result<Arc<dyn Backup>> {
        let settings = request.spec.settings();
        let store = Arc::new(clients::s3(
            settings,
            request.spec.access_key(),
            request.spec.secret_key(),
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

    fn object_store(
        &self,
        backup: &autosched_db::settings::Backup,
        access_key: &str,
        secret_key: &str,
    ) -> Result<Arc<dyn object_store::ObjectStore>> {
        Ok(Arc::new(clients::s3(backup, access_key, secret_key)?))
    }
}

#[cfg(any(test, feature = "test-support"))]
use autosched_estimate::{FakeEmbedder, FakeExtractor};

/// A test double (only compiled for tests and the screenshot runs).
///
/// It overrides *where* the clients point, not what the jobs do: by default
/// Linear goes to the local mock server a test runs (spec 02 §Testability) —
/// [`FakeJobClients::own_linear_endpoints`] leaves each account on its own
/// endpoint instead, so several accounts can run against several servers
/// (spec 13) — the estimation pair is the deterministic offline one unless a
/// test points at a local endpoint or stages its own
/// ([`FakeJobClients::with_estimation`]), and the backup is the fake shipper of
/// [`crate::jobs::backup`].
#[cfg(any(test, feature = "test-support"))]
pub struct FakeJobClients {
    linear_base_url: Option<String>,
    openrouter_base_url: Option<String>,
    estimation: Option<Estimation>,
    backup: Arc<dyn Backup>,
    everhour: Arc<dyn ExportApi>,
    machines: Arc<crate::machines::FakeMachines>,
    objects: Arc<dyn object_store::ObjectStore>,
}

#[cfg(any(test, feature = "test-support"))]
impl FakeJobClients {
    /// Clients whose Linear accounts answer from `linear_base_url` and whose
    /// backup is `backup`.
    ///
    /// Everhour answers from an empty [`FakeEverhour`](autosched_everhour::FakeEverhour)
    /// — no task, no time — until a test stages one ([`Self::with_everhour`]).
    pub fn new(linear_base_url: impl Into<String>, backup: Arc<dyn Backup>) -> Self {
        Self {
            linear_base_url: Some(linear_base_url.into()),
            openrouter_base_url: None,
            estimation: None,
            backup,
            everhour: Arc::new(autosched_everhour::FakeEverhour::new()),
            machines: Arc::new(crate::machines::FakeMachines::new()),
            objects: Arc::new(object_store::memory::InMemory::new()),
        }
    }

    /// The same clients on `machines`: the work-report actions of a test then
    /// see the state it staged.
    pub fn with_machines(mut self, machines: Arc<crate::machines::FakeMachines>) -> Self {
        self.machines = machines;
        self
    }

    /// The S3 store the work-report ingestion reads its live events from: a
    /// test stages objects there (spec 05 §5).
    pub fn with_object_store(mut self, objects: Arc<dyn object_store::ObjectStore>) -> Self {
        self.objects = objects;
        self
    }

    /// The fake machines the work-report actions of this test run on: stage a
    /// plugin there, or make one unreachable.
    pub fn machines(&self) -> Arc<crate::machines::FakeMachines> {
        Arc::clone(&self.machines)
    }

    /// Clients that use each account's own `base_url`, with no redirect at all:
    /// a test that runs several accounts against several local servers sets
    /// every account's endpoint itself (spec 13: one client per account).
    pub fn own_linear_endpoints(backup: Arc<dyn Backup>) -> Self {
        Self {
            linear_base_url: None,
            openrouter_base_url: None,
            estimation: None,
            backup,
            everhour: Arc::new(autosched_everhour::FakeEverhour::new()),
            machines: Arc::new(crate::machines::FakeMachines::new()),
            objects: Arc::new(object_store::memory::InMemory::new()),
        }
    }

    /// Answer Everhour from `everhour`: the tasks it holds, the dates that are
    /// already filled, and the records the export posts (spec 11 §4).
    pub fn with_everhour(mut self, everhour: Arc<dyn ExportApi>) -> Self {
        self.everhour = everhour;
        self
    }

    /// Point the estimation pipeline at a local endpoint (a `wiremock`
    /// server), instead of the offline extractor and embedder.
    pub fn with_openrouter(mut self, base_url: impl Into<String>) -> Self {
        self.openrouter_base_url = Some(base_url.into());
        self
    }

    /// The offline estimator of `extractor` and `embedder` (spec 06 §2), for a
    /// test that needs a corpus of its own shape.
    pub fn with_estimation(
        mut self,
        extractor: Arc<dyn autosched_estimate::AspectExtractor>,
        embedder: Arc<dyn autosched_estimate::Embedder>,
    ) -> Self {
        self.estimation = Some(Estimation {
            extractor,
            embedder,
        });
        self
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl JobClients for FakeJobClients {
    fn linear(&self, base_url: &str, api_key: &str) -> Result<LinearClient> {
        match &self.linear_base_url {
            Some(redirect) => clients::linear(redirect, api_key),
            None => clients::linear(base_url, api_key),
        }
    }

    fn estimation(
        &self,
        _base_url: &str,
        api_key: &str,
        chat_model: &str,
        embedding_model: &str,
    ) -> Result<Estimation> {
        if let Some(estimation) = &self.estimation {
            return Ok(Estimation {
                extractor: Arc::clone(&estimation.extractor),
                embedder: Arc::clone(&estimation.embedder),
            });
        }
        match &self.openrouter_base_url {
            Some(base_url) => openrouter_pair(base_url, api_key, chat_model, embedding_model),
            // The offline pipeline of spec 06 §2: deterministic, no network.
            None => Ok(Estimation {
                extractor: Arc::new(FakeExtractor::new()),
                embedder: Arc::new(FakeEmbedder::new()),
            }),
        }
    }

    fn everhour(&self, _base_url: &str, _api_key: &str) -> Result<Arc<dyn ExportApi>> {
        Ok(Arc::clone(&self.everhour))
    }

    fn backup(&self, _request: &BackupSpecRef<'_>) -> Result<Arc<dyn Backup>> {
        Ok(Arc::clone(&self.backup))
    }

    fn object_store(
        &self,
        _backup: &autosched_db::settings::Backup,
        _access_key: &str,
        _secret_key: &str,
    ) -> Result<Arc<dyn object_store::ObjectStore>> {
        Ok(Arc::clone(&self.objects))
    }

    fn machine(&self, machine: &Machine) -> Arc<dyn Shell> {
        self.machines.shell(machine)
    }
}
