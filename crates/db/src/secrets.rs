//! The `Secrets` seam (`docs/spec/12-application.md` §2).
//!
//! API keys never reach SQLite, the logs or a settings file: they are stored by
//! *name* ([`crate::settings::secret`]) in a [`Secrets`] store. The application
//! injects the OS keyring implementation (Secret Service, service
//! `autosched`); tests and the screenshot runs get [`MemorySecrets`] or
//! [`FileSecrets`], so nothing automated ever touches the user's keyring
//! (`docs/spec/10-e2e.md`: `AUTOSCHED_TEST_KEYRING`).
//!
//! The store is *not* the configuration: a missing secret is an ordinary state
//! ([`Secrets::get`] returns `None`), and only an unusable store is an error
//! ([`SecretError::Unavailable`]) — the settings window reports that in place
//! of a value it cannot read.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;

/// What can go wrong with a secret store.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The store cannot be used at all (no Secret Service on this bus, a
    /// locked keyring, the keyring daemon is down).
    #[error("The OS keyring (Secret Service) is not available: {0}")]
    Unavailable(String),
    /// Reading or writing the file of [`FileSecrets`].
    #[error("{path}: {source}")]
    Io {
        /// The file involved.
        path: PathBuf,
        /// The failure.
        #[source]
        source: std::io::Error,
    },
    /// The file of [`FileSecrets`] is not the JSON object it writes.
    #[error("{path}: not a secrets file: {source}")]
    Json {
        /// The file involved.
        path: PathBuf,
        /// The failure.
        #[source]
        source: serde_json::Error,
    },
}

/// Result of a [`Secrets`] operation.
pub type SecretResult<T> = std::result::Result<T, SecretError>;

/// A store of the application's secrets, looked up by name.
#[async_trait]
pub trait Secrets: Send + Sync {
    /// The secret stored under `name`, or `None` when there is none.
    async fn get(&self, name: &str) -> SecretResult<Option<String>>;

    /// Whether `name` holds a secret, without handing its value out.
    ///
    /// The Settings window shows "stored" or "not set" for a key it must not
    /// read back into a form (`docs/spec/12-application.md` §2).
    async fn has(&self, name: &str) -> SecretResult<bool> {
        Ok(self.get(name).await?.is_some())
    }

    /// Store `value` under `name`, replacing what was there.
    async fn set(&self, name: &str, value: &str) -> SecretResult<()>;

    /// Remove the secret stored under `name`. Removing a name that holds
    /// nothing is not an error.
    async fn delete(&self, name: &str) -> SecretResult<()>;

    /// Fail with [`SecretError::Unavailable`] when the store cannot be used,
    /// so a view can say so instead of failing on the first read.
    async fn check(&self) -> SecretResult<()> {
        Ok(())
    }
}

/// A secrets store held in memory: the double every test uses.
///
/// It never touches the OS keyring, so a test cannot read or write the user's
/// secrets, and it cannot fail.
#[derive(Default)]
pub struct MemorySecrets {
    values: Mutex<BTreeMap<String, String>>,
}

impl MemorySecrets {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty store with `entries` already stored, for a test that starts
    /// from a configured account.
    pub fn with(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        let store = Self::new();
        {
            let mut values = store.values.lock().expect("the store is not poisoned");
            values.extend(entries);
        }
        store
    }

    /// Every name the store holds, for a test that asserts what was written.
    pub fn names(&self) -> Vec<String> {
        self.values
            .lock()
            .expect("the store is not poisoned")
            .keys()
            .cloned()
            .collect()
    }
}

impl fmt::Debug for MemorySecrets {
    /// Never print a secret: the store describes itself by its size only.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self
            .values
            .lock()
            .map(|values| values.len())
            .unwrap_or_default();
        write!(f, "MemorySecrets({count} secrets)")
    }
}

#[async_trait]
impl Secrets for MemorySecrets {
    async fn get(&self, name: &str) -> SecretResult<Option<String>> {
        Ok(self
            .values
            .lock()
            .expect("the store is not poisoned")
            .get(name)
            .cloned())
    }

    async fn has(&self, name: &str) -> SecretResult<bool> {
        Ok(self
            .values
            .lock()
            .expect("the store is not poisoned")
            .contains_key(name))
    }

    async fn set(&self, name: &str, value: &str) -> SecretResult<()> {
        self.values
            .lock()
            .expect("the store is not poisoned")
            .insert(name.to_owned(), value.to_owned());
        Ok(())
    }

    async fn delete(&self, name: &str) -> SecretResult<()> {
        self.values
            .lock()
            .expect("the store is not poisoned")
            .remove(name);
        Ok(())
    }
}

/// A secrets store in a file: the test keyring of `docs/spec/10-e2e.md`.
///
/// The application uses it when `AUTOSCHED_TEST_KEYRING` names a file, so an
/// e2e run gets a real, persistent secret store without a Secret Service
/// daemon — and without touching the user's keyring.
pub struct FileSecrets {
    path: PathBuf,
    values: Mutex<BTreeMap<String, String>>,
}

impl FileSecrets {
    /// Open (or create) the store at `path`.
    ///
    /// A path that cannot be read as the store's own JSON is an error: a store
    /// that silently starts empty would look like "the key is gone".
    pub fn open(path: &Path) -> SecretResult<Self> {
        let values = match std::fs::read_to_string(path) {
            Ok(contents) => {
                serde_json::from_str(&contents).map_err(|source| SecretError::Json {
                    path: path.to_path_buf(),
                    source,
                })?
            }
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(source) => {
                return Err(SecretError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        Ok(Self {
            path: path.to_path_buf(),
            values: Mutex::new(values),
        })
    }

    /// Write the whole store back to its file.
    fn flush(&self) -> SecretResult<()> {
        let values = self.values.lock().expect("the store is not poisoned");
        let json = serde_json::to_string_pretty(&*values).expect("a map of strings serializes");
        std::fs::write(&self.path, json).map_err(|source| SecretError::Io {
            path: self.path.clone(),
            source,
        })
    }
}

impl fmt::Debug for FileSecrets {
    /// Never print a secret: the store describes itself by its file only.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FileSecrets({})", self.path.display())
    }
}

#[async_trait]
impl Secrets for FileSecrets {
    async fn get(&self, name: &str) -> SecretResult<Option<String>> {
        Ok(self
            .values
            .lock()
            .expect("the store is not poisoned")
            .get(name)
            .cloned())
    }

    async fn has(&self, name: &str) -> SecretResult<bool> {
        Ok(self
            .values
            .lock()
            .expect("the store is not poisoned")
            .contains_key(name))
    }

    async fn set(&self, name: &str, value: &str) -> SecretResult<()> {
        self.values
            .lock()
            .expect("the store is not poisoned")
            .insert(name.to_owned(), value.to_owned());
        self.flush()
    }

    async fn delete(&self, name: &str) -> SecretResult<()> {
        self.values
            .lock()
            .expect("the store is not poisoned")
            .remove(name);
        self.flush()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[tokio::test]
    async fn the_memory_store_round_trips_a_secret() {
        let store = MemorySecrets::new();
        assert_eq!(store.get("linear/1").await.unwrap(), None);

        store.set("linear/1", "lin_api_key").await.unwrap();
        assert_eq!(
            store.get("linear/1").await.unwrap(),
            Some("lin_api_key".to_owned())
        );
        assert_eq!(store.names(), ["linear/1"]);

        store.set("linear/1", "rotated").await.unwrap();
        assert_eq!(store.get("linear/1").await.unwrap(), Some("rotated".into()));

        store.delete("linear/1").await.unwrap();
        assert_eq!(store.get("linear/1").await.unwrap(), None);
        store.delete("linear/1").await.unwrap();
    }

    #[tokio::test]
    async fn the_memory_store_never_prints_a_secret() {
        let store =
            MemorySecrets::with([("openrouter/api_key".to_owned(), "sk-secret".to_owned())]);
        let printed = format!("{store:?}");
        assert!(!printed.contains("sk-secret"), "printed {printed}");
        assert!(printed.contains("1 secrets"), "printed {printed}");
    }

    #[tokio::test]
    async fn the_file_store_persists_between_opens() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("keyring.json");

        let store = FileSecrets::open(&path).unwrap();
        store.set("everhour/2", "ev_key").await.unwrap();

        let reopened = FileSecrets::open(&path).unwrap();
        assert_eq!(
            reopened.get("everhour/2").await.unwrap(),
            Some("ev_key".to_owned())
        );

        reopened.delete("everhour/2").await.unwrap();
        assert_eq!(
            FileSecrets::open(&path)
                .unwrap()
                .get("everhour/2")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_file_that_is_not_a_secrets_store_is_an_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("keyring.json");
        std::fs::write(&path, "not json").unwrap();

        let error = FileSecrets::open(&path).expect_err("the file is not a store");
        assert!(error.to_string().contains("not a secrets file"), "{error}");
    }
}
