//! The OS keyring: the production [`Secrets`] store
//! (`docs/spec/12-application.md` §2).
//!
//! Every secret lives in the user's Secret Service (GNOME Keyring, KWallet,
//! …) as an item of the service `autosched`, named by the *account* it belongs
//! to (`linear/<id>`, `openrouter/api_key`, …). The database is backed up to
//! S3, so no secret ever reaches it, and nothing here logs a value.
//!
//! The store connects lazily and the connection is kept for the process: a
//! D-Bus session without a Secret Service (a CI box, the e2e harness's private
//! bus, a headless shell) is an ordinary state for a *read* to hit, so it comes
//! back as [`SecretError::Unavailable`] and the Settings window shows that
//! instead of a value ([`Secrets::check`] asks the same question up front).
//! The tests and the e2e harness never touch this store: they inject
//! `autosched_db::secrets::MemorySecrets` / `FileSecrets`.

use async_trait::async_trait;
use autosched_db::secrets::{SecretError, SecretResult, Secrets};
use tokio::sync::Mutex;

/// The Secret Service this application's items live under.
const SERVICE: &str = "autosched";

/// A [`Secrets`] store backed by the OS keyring.
pub struct KeyringSecrets {
    /// The connected keyring, once the first operation needed it. The lock is
    /// held across D-Bus round trips: two writes to the same item must not
    /// interleave.
    keyring: Mutex<Option<oo7::Keyring>>,
}

impl KeyringSecrets {
    /// A store that connects to the keyring on first use.
    pub fn new() -> Self {
        Self {
            keyring: Mutex::new(None),
        }
    }

    /// Connect (once) and return the keyring.
    async fn keyring(&self) -> SecretResult<tokio::sync::MutexGuard<'_, Option<oo7::Keyring>>> {
        let mut keyring = self.keyring.lock().await;
        if keyring.is_none() {
            let connected = oo7::Keyring::new()
                .await
                .map_err(|error| SecretError::Unavailable(error.to_string()))?;
            *keyring = Some(connected);
        }
        Ok(keyring)
    }
}

impl Default for KeyringSecrets {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for KeyringSecrets {
    /// A store of secrets never prints one: it has no fields worth printing.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeyringSecrets")
    }
}

/// The attributes that identify the item of `name` (service + name).
fn attributes(name: &str) -> [(&str, &str); 2] {
    [("service", SERVICE), ("name", name)]
}

/// The label the keyring shows for `name`.
fn label(name: &str) -> String {
    format!("Autosched: {name}")
}

/// A failed D-Bus operation on an otherwise connected keyring (locked
/// collection, daemon gone) reads as "the keyring is not usable now".
fn unavailable(error: oo7::Error) -> SecretError {
    SecretError::Unavailable(error.to_string())
}

#[async_trait]
impl Secrets for KeyringSecrets {
    async fn get(&self, name: &str) -> SecretResult<Option<String>> {
        let keyring = self.keyring().await?;
        let keyring = keyring.as_ref().expect("connected above");
        let items = keyring
            .search_items(&attributes(name))
            .await
            .map_err(unavailable)?;

        let Some(item) = items.into_iter().next() else {
            return Ok(None);
        };
        let secret = item.secret().await.map_err(unavailable)?;
        Ok(text_of(secret))
    }

    async fn set(&self, name: &str, value: &str) -> SecretResult<()> {
        let keyring = self.keyring().await?;
        let keyring = keyring.as_ref().expect("connected above");
        keyring
            .create_item(
                &label(name),
                &attributes(name),
                oo7::Secret::text(value),
                true,
            )
            .await
            .map_err(unavailable)
    }

    async fn delete(&self, name: &str) -> SecretResult<()> {
        let keyring = self.keyring().await?;
        let keyring = keyring.as_ref().expect("connected above");
        keyring.delete(&attributes(name)).await.map_err(unavailable)
    }

    async fn check(&self) -> SecretResult<()> {
        // Connecting is the check: a session without a Secret Service fails
        // here, before the window claims to know anything.
        self.keyring().await.map(|_| ())
    }
}

/// The text of a secret. A secret written by this application is always text;
/// a blob that happens to be UTF-8 is read back, anything else has no text
/// form and reads as "no secret" rather than as a mangled key.
fn text_of(secret: oo7::Secret) -> Option<String> {
    match &secret {
        oo7::Secret::Text(text) => Some(text.clone()),
        // A blob that happens to be UTF-8 is read back; anything else has no
        // text form.
        oo7::Secret::Blob(_) => String::from_utf8(secret.as_bytes().to_vec()).ok(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn an_item_is_named_by_its_service_and_its_name() {
        assert_eq!(
            attributes("linear/3"),
            [("service", "autosched"), ("name", "linear/3")]
        );
        assert_eq!(label("linear/3"), "Autosched: linear/3");
    }

    #[test]
    fn only_text_secrets_have_a_text_form() {
        assert_eq!(
            text_of(oo7::Secret::text("lin_api_key")),
            Some("lin_api_key".to_owned())
        );
        assert_eq!(
            text_of(oo7::Secret::blob(b"ev_key")),
            Some("ev_key".to_owned())
        );
        assert_eq!(text_of(oo7::Secret::blob([0xff, 0xfe])), None);
    }

    #[test]
    fn the_store_never_prints_a_secret() {
        assert_eq!(format!("{:?}", KeyringSecrets::new()), "KeyringSecrets");
    }
}
