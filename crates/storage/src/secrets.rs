//! Strict zero-disk secret adapter implementing [`SecretStore`].

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use kestrel_core::domain::{ProviderId, SecretRef};
use kestrel_core::error::StorageError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::SecretStore;

/// Normalizes a resolved credential string, treating whitespace-only values as missing (`None`).
#[must_use]
pub fn normalize_resolved_secret(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == raw.len() {
        Some(raw)
    } else {
        Some(trimmed.to_owned())
    }
}

/// Zero-disk secret store resolving `keyring:<id>`, `env:<VAR>`, and session memory.
///
/// Plaintext credentials are never written to disk; when an OS keyring daemon is absent,
/// keyring operations fail cleanly with [`StorageError::KeyringUnavailable`].
#[derive(Clone)]
pub struct StrictSecretStore {
    service_name: String,
    session_secrets: Arc<RwLock<HashMap<ProviderId, String>>>,
}

impl fmt::Debug for StrictSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StrictSecretStore")
            .field("service_name", &self.service_name)
            .field("session_secrets", &"<redacted>")
            .finish()
    }
}

impl StrictSecretStore {
    /// Creates a [`StrictSecretStore`] scoped to `service_name` for OS keyring entries.
    #[must_use]
    pub fn new(service_name: impl Into<String>) -> Self {
        Self {
            service_name: service_name.into(),
            session_secrets: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

impl SecretStore for StrictSecretStore {
    fn resolve<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        secret_ref: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async move {
            match secret_ref {
                SecretRef::Keyring(key) => {
                    validate_keyring_key(key)?;
                    let service = self.service_name.clone();
                    let key = key.clone();
                    tokio::task::spawn_blocking(move || {
                        let entry = keyring::Entry::new(&service, &key).map_err(map_keyring_err)?;
                        match entry.get_password() {
                            Ok(secret) => Ok(normalize_resolved_secret(secret)),
                            Err(keyring::Error::NoEntry) => Ok(None),
                            Err(err) => Err(map_keyring_err(err)),
                        }
                    })
                    .await
                    .map_err(|err| StorageError::KeyringUnavailable(err.to_string()))?
                }
                SecretRef::EnvVar(var_name) => {
                    validate_env_var(var_name)?;
                    match std::env::var(var_name) {
                        Ok(val) => Ok(normalize_resolved_secret(val)),
                        Err(std::env::VarError::NotPresent) => Ok(None),
                        Err(err) => Err(StorageError::InvalidSecretRef(format!(
                            "environment variable '{var_name}' is not valid UTF-8: {err}"
                        ))),
                    }
                }
                SecretRef::SessionOnly => {
                    let guard = self
                        .session_secrets
                        .read()
                        .unwrap_or_else(PoisonError::into_inner);
                    Ok(guard
                        .get(provider_id)
                        .cloned()
                        .and_then(normalize_resolved_secret))
                }
            }
        })
    }

    fn store_keyring<'a>(
        &'a self,
        key: &'a str,
        secret: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            validate_keyring_key(key)?;
            let service = self.service_name.clone();
            let key = key.to_owned();
            let secret = secret.to_owned();
            tokio::task::spawn_blocking(move || {
                let entry = keyring::Entry::new(&service, &key).map_err(map_keyring_err)?;
                entry.set_password(&secret).map_err(map_keyring_err)
            })
            .await
            .map_err(|err| StorageError::KeyringUnavailable(err.to_string()))?
        })
    }

    fn delete_keyring<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            validate_keyring_key(key)?;
            let service = self.service_name.clone();
            let key = key.to_owned();
            tokio::task::spawn_blocking(move || {
                let entry = keyring::Entry::new(&service, &key).map_err(map_keyring_err)?;
                match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(err) => Err(map_keyring_err(err)),
                }
            })
            .await
            .map_err(|err| StorageError::KeyringUnavailable(err.to_string()))?
        })
    }

    fn set_session_secret<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        secret: String,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let mut guard = self
                .session_secrets
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            guard.insert(provider_id.clone(), secret);
            Ok(())
        })
    }

    fn clear_session_secret<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let mut guard = self
                .session_secrets
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            guard.remove(provider_id);
            Ok(())
        })
    }
}

fn validate_keyring_key(key: &str) -> Result<(), StorageError> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed != key {
        return Err(StorageError::InvalidSecretRef(
            "keyring key must be non-empty without leading/trailing whitespace".to_owned(),
        ));
    }
    Ok(())
}

fn validate_env_var(var_name: &str) -> Result<(), StorageError> {
    if var_name.is_empty() || var_name.contains('=') || var_name.chars().any(char::is_whitespace) {
        return Err(StorageError::InvalidSecretRef(
            "environment secret reference must be 'env:<VAR_NAME>' without spaces or '='"
                .to_owned(),
        ));
    }
    Ok(())
}

fn map_keyring_err(err: keyring::Error) -> StorageError {
    match err {
        keyring::Error::Invalid(attr, reason) => {
            StorageError::InvalidSecretRef(format!("keyring attribute '{attr}' invalid: {reason}"))
        }
        other => StorageError::KeyringUnavailable(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn debug_format_redacts_session_secrets() {
        let store = StrictSecretStore::new("kestrel-debug-test");
        let provider_id = ProviderId::new("openai");
        let api_key = "sk-live-super-secret-token-98765";

        store
            .set_session_secret(&provider_id, api_key.to_owned())
            .await
            .unwrap();

        let rendered = format!("{store:?}");
        assert!(
            rendered.contains("kestrel-debug-test"),
            "expected Debug output to include service_name: {rendered}"
        );
        assert!(
            rendered.contains("<redacted>"),
            "expected Debug output to mark session_secrets redacted: {rendered}"
        );
        assert!(
            !rendered.contains(api_key),
            "Debug output must never expose stored session secret: {rendered}"
        );
    }
}
