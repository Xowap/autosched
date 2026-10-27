//! Building the clients Autosched talks to (`docs/spec/12-application.md` §2).
//!
//! The Settings window's **Test** buttons and the background jobs of spec 12
//! §5 talk to the same services, so they build their clients here: one place
//! per service, and one place to change when an endpoint moves. Everything is
//! built from the *stored* settings and the *injected* secret store — no
//! client here reads the environment or the keyring itself.

use anyhow::{Context as _, Result};
use autosched_db::settings::Backup;
use object_store::aws::AmazonS3Builder;

/// The Linear GraphQL client of an account.
///
/// `base_url` is the account's endpoint: the production one, or the mock
/// server a test points the account at (`docs/spec/02-linear-sync.md`
/// §Testability).
pub fn linear(base_url: &str, api_key: &str) -> Result<autosched_linear::LinearClient> {
    autosched_linear::LinearClient::new(base_url, api_key)
        .with_context(|| format!("Linear client for {base_url}"))
}

/// The OpenRouter client of the estimation pipeline (chat + embeddings).
pub fn openrouter(base_url: &str, api_key: &str) -> Result<autosched_estimate::OpenRouterClient> {
    autosched_estimate::OpenRouterClient::new(base_url, api_key)
        .with_context(|| format!("OpenRouter client for {base_url}"))
}

/// The S3 store of a configured backup (`docs/spec/07-replication.md`: path
/// style requests, so a self-hosted S3 gateway works too).
///
/// Both the WAL shipper and the Settings window's **Test** listing use it.
pub fn s3(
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
