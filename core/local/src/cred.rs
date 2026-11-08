//! Credential references. Secret values live in the OS secure store, never in SQLite.

use crate::error::{KdError, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

/// Abstraction over an OS secure store (Keychain / Keystore / Credential Manager / libsecret).
pub trait CredStore: Send + Sync {
    fn store(&self, key: &str, value: &str) -> Result<()>;
    fn load(&self, key: &str) -> Result<Option<String>>;
    fn delete(&self, key: &str) -> Result<()>;
}

/// Process-lifetime fallback used by tests and by hosts that opt out of persistence.
#[derive(Default)]
pub struct MemoryCredStore {
    map: Mutex<HashMap<String, String>>,
}

impl MemoryCredStore {
    pub fn new() -> MemoryCredStore {
        MemoryCredStore::default()
    }
}

impl CredStore for MemoryCredStore {
    fn store(&self, key: &str, value: &str) -> Result<()> {
        let mut map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("cred store poisoned"))?;
        map.insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn load(&self, key: &str) -> Result<Option<String>> {
        let map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("cred store poisoned"))?;
        Ok(map.get(key).cloned())
    }

    fn delete(&self, key: &str) -> Result<()> {
        let mut map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("cred store poisoned"))?;
        map.remove(key);
        Ok(())
    }
}

/// OHOS keystore-backed credential store: HUKS keys plus ciphertext files.
#[cfg(all(not(target_arch = "wasm32"), target_env = "ohos"))]
pub mod huks;

/// OS-backed credential store. Service name is `kylindriver`; the `cred_ref`
/// column in SQLite is the account name.
///
/// OHOS has no `keyring` backend and uses `cred::huks::OhosHuksStore` instead.
#[cfg(all(not(target_arch = "wasm32"), not(target_env = "ohos")))]
pub struct OsCredStore {
    service: String,
}

#[cfg(all(not(target_arch = "wasm32"), not(target_env = "ohos")))]
impl Default for OsCredStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(all(not(target_arch = "wasm32"), not(target_env = "ohos")))]
impl OsCredStore {
    pub fn new() -> OsCredStore {
        OsCredStore {
            service: "kylindriver".to_string(),
        }
    }

    pub fn with_service(service: &str) -> OsCredStore {
        OsCredStore {
            service: service.to_string(),
        }
    }

    fn entry(&self, key: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(&self.service, key)
            .map_err(|err| KdError::storage(format!("secure store unavailable: {err}")))
    }
}

#[cfg(all(not(target_arch = "wasm32"), not(target_env = "ohos")))]
impl CredStore for OsCredStore {
    fn store(&self, key: &str, value: &str) -> Result<()> {
        self.entry(key)?
            .set_password(value)
            .map_err(|err| KdError::storage(format!("secure store write failed: {err}")))
    }

    fn load(&self, key: &str) -> Result<Option<String>> {
        match self.entry(key)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(KdError::storage(format!("secure store read failed: {err}"))),
        }
    }

    fn delete(&self, key: &str) -> Result<()> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(KdError::storage(format!(
                "secure store delete failed: {err}"
            ))),
        }
    }
}

/// WebDAV credential payload stored under one `cred_ref`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebDavCredential {
    pub endpoint: String,
    pub username: String,
    pub password: String,
}

/// OAuth2 token payload stored under one `cred_ref`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthCredential {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<i64>,
    pub token_endpoint: String,
    pub client_id: String,
    pub scope: String,
}

pub fn store_json<T: Serialize>(store: &dyn CredStore, key: &str, value: &T) -> Result<()> {
    let raw = serde_json::to_string(value)?;
    store.store(key, &raw)
}

pub fn load_json<T: DeserializeOwned>(store: &dyn CredStore, key: &str) -> Result<Option<T>> {
    match store.load(key)? {
        Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_roundtrip() {
        let store = MemoryCredStore::new();
        assert!(store.load("k").unwrap().is_none());
        store.store("k", "v").unwrap();
        assert_eq!(store.load("k").unwrap().as_deref(), Some("v"));
        store.delete("k").unwrap();
        assert!(store.load("k").unwrap().is_none());
    }

    #[test]
    fn json_roundtrip() {
        let store = MemoryCredStore::new();
        let cred = WebDavCredential {
            endpoint: "https://dav.example.com/dav/".into(),
            username: "alice".into(),
            password: "app-password".into(),
        };
        store_json(&store, "webdav-1", &cred).unwrap();
        let loaded: WebDavCredential = load_json(&store, "webdav-1").unwrap().unwrap();
        assert_eq!(loaded.username, "alice");
        assert_eq!(loaded.password, "app-password");
    }
}
