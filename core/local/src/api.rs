//! Public Rust API behind the C ABI: local-first operations, providers, vault.

#[cfg(feature = "native")]
use crate::connector::cloud::{google_client_id, onedrive_client_id, OneDriveConnector};
#[cfg(feature = "native")]
use crate::connector::huawei::{huawei_client_id, HuaweiDriveConnector};
#[cfg(feature = "native")]
use crate::connector::icloud::{ICloudConnector, ICLOUD_LABEL};
#[cfg(feature = "native")]
use crate::connector::webdav::WebDavConnector;
use crate::connector::{chunk_range, kind_info, require_kind, runtime_probe, Connector, KindInfo};
#[cfg(feature = "native")]
use crate::content::FsBlobStore;
#[cfg(not(feature = "native"))]
use crate::content::{BlobStore, MemoryBlobStore};
use crate::cred::load_json;
#[cfg(all(
    feature = "native",
    not(target_arch = "wasm32"),
    not(target_env = "ohos")
))]
use crate::cred::OsCredStore;
use crate::cred::{store_json, CredStore, MemoryCredStore, OAuthCredential, WebDavCredential};
use crate::error::{KdError, Result};
#[cfg(feature = "native")]
use crate::logger::FileLogger;
use crate::logger::{Level, Logger, NullLogger};
use crate::meta::MetaStore;
#[cfg(feature = "native")]
use crate::meta::SqliteStore;
#[cfg(not(feature = "native"))]
use crate::meta::{HostKv, HostKvStore, MemoryKv};
use crate::model::*;
use crate::oauth::{
    authorize_url, exchange_code_with, parse_redirect, OAuthClientConfig, Pkce, TokenTransport,
};
use crate::sync::{StatusHub, StatusSink, SyncEngine, SyncPolicy};
use crate::vault::{new_salt, Vault};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub use crate::model::normalize_path;

/// Associated data used to verify a passphrase without touching user data.
const VAULT_VERIFY_PATH: &str = "kylindriver://vault-verify";
const VAULT_VERIFY_TEXT: &[u8] = b"kylindriver-vault-v1";

/// Secure-store key prefix for tokens obtained by `oauth_complete` but not yet
/// attached to a provider row. The key survives a crash between the redirect
/// exchange and `connect`, so authorization is never lost mid-flow.
const PENDING_OAUTH_PREFIX: &str = "kd-oauth-pending-";

fn pending_oauth_ref(kind: &str) -> String {
    format!("{PENDING_OAUTH_PREFIX}{kind}")
}

/// Endpoint set and scope for a provider kind. Available on every build so the
/// web host can run the same PKCE flow as native.
fn oauth_config(
    kind: &str,
    client_id: &str,
    redirect_uri: Option<&str>,
) -> Result<OAuthClientConfig> {
    let mut config = match kind {
        "google_drive" => OAuthClientConfig::google(client_id),
        "onedrive" => OAuthClientConfig::onedrive(client_id),
        "huawei_drive" => OAuthClientConfig::huawei(client_id),
        _ => {
            return Err(KdError::unavailable(format!(
                "OAuth is not implemented for {kind} in this build"
            )))
        }
    };
    if let Some(redirect_uri) = redirect_uri {
        config.redirect_uri = redirect_uri.to_string();
    }
    Ok(config)
}

pub struct ClientConfig {
    pub data_dir: String,
    pub interval_ms: u64,
    pub on_reconnect: bool,
    pub metered_ok: bool,
    pub log_level: Level,
    pub cred_store: Option<Arc<dyn CredStore>>,
    pub logger: Option<Arc<dyn Logger>>,
    /// Web build only: host-supplied synchronous metadata backend (IndexedDB,
    /// localStorage, an OPFS-backed KV — the host chooses). `None` keeps state
    /// in process memory.
    #[cfg(not(feature = "native"))]
    pub host_kv: Option<Arc<dyn crate::meta::HostKv>>,
    /// Web build only: host-supplied content backend, addressed by content ref.
    #[cfg(not(feature = "native"))]
    pub blob_store: Option<Arc<dyn crate::content::BlobStore>>,
    /// OAuth client ids by provider kind (`google_drive`, `onedrive`,
    /// `huawei_drive`). Public client ids are not secrets; the web build has no
    /// process environment, so the host passes them here, while native builds
    /// fall back to `KYLINDRIVER_*_CLIENT_ID`.
    pub oauth_client_ids: HashMap<String, String>,
    /// Synchronous HTTP transport for the OAuth token endpoint. Native builds
    /// use the built-in blocking client; the web build must supply one, or
    /// `oauth_complete` reports the typed-unavailable boundary.
    pub host_http: Option<Arc<dyn TokenTransport>>,
    /// Per-kind OAuth redirect URI. Native defaults to the loopback listener;
    /// a web host registers a public/custom-scheme URI here, because a browser
    /// cannot receive the loopback callback.
    pub oauth_redirect_uris: HashMap<String, String>,
}

impl ClientConfig {
    pub fn new(data_dir: impl Into<String>) -> ClientConfig {
        ClientConfig {
            data_dir: data_dir.into(),
            interval_ms: 60_000,
            on_reconnect: true,
            metered_ok: true,
            log_level: Level::Info,
            cred_store: None,
            logger: None,
            #[cfg(not(feature = "native"))]
            host_kv: None,
            #[cfg(not(feature = "native"))]
            blob_store: None,
            oauth_client_ids: HashMap::new(),
            host_http: None,
            oauth_redirect_uris: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ConnectRequest {
    pub kind: String,
    pub label: Option<String>,
    pub endpoint: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SyncOptions {
    pub restore_probe: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListItem {
    pub path: String,
    pub size: i64,
    pub state: String,
    pub marker: Option<String>,
    pub local: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListPage {
    pub items: Vec<ListItem>,
    pub next: Option<String>,
}

pub struct StorageClient {
    root: PathBuf,
    meta: Arc<dyn MetaStore>,
    creds: Arc<dyn CredStore>,
    logger: Arc<dyn Logger>,
    sync: Arc<SyncEngine>,
    status: Arc<StatusHub>,
    /// Pending PKCE flows keyed by `state`, holding `(kind, pkce)` so a second
    /// `oauth_start` for the same kind cannot invalidate the first.
    pending_oauth: Mutex<HashMap<String, (String, Pkce)>>,
    // Tokens obtained before `connect` attaches them to a provider row.
    pending_tokens: Mutex<HashMap<String, OAuthCredential>>,
    /// `(redirect_url, kind)` of the last completed exchange, for idempotency.
    last_redirect: Mutex<Option<(String, String)>>,
    oauth_client_ids: HashMap<String, String>,
    host_http: Option<Arc<dyn TokenTransport>>,
    oauth_redirect_uris: HashMap<String, String>,
}

impl Drop for StorageClient {
    fn drop(&mut self) {
        // Join the worker before the SQLite handle is released. Without this,
        // `kd_client_free` can return while the worker still owns a strong
        // engine reference, leaving meta.db locked on Windows.
        self.sync.shutdown();
    }
}

impl StorageClient {
    #[cfg(feature = "native")]
    pub fn new(config: ClientConfig) -> Result<Arc<StorageClient>> {
        if config.data_dir.trim().is_empty() {
            return Err(KdError::invalid("data_dir is required"));
        }
        let root = PathBuf::from(&config.data_dir).join("kylindriver");
        std::fs::create_dir_all(&root)?;
        let blobs = root.join("blobs");
        std::fs::create_dir_all(&blobs)?;

        let meta: Arc<dyn MetaStore> = Arc::new(SqliteStore::open(&root.join("meta.db"))?);

        let creds: Arc<dyn CredStore> = match config.cred_store {
            Some(store) => store,
            None => {
                // Headless CI and automated tests have no OS secure store. This
                // switch keeps secrets in process memory instead of persisting them.
                let memory_requested = std::env::var("KYLINDRIVER_CRED_STORE")
                    .map(|value| value.eq_ignore_ascii_case("memory"))
                    .unwrap_or(false);
                if memory_requested {
                    Arc::new(MemoryCredStore::new())
                } else {
                    // OHOS has no keyring backend; HUKS holds the per-credential
                    // AES key and the ciphertext lives next to the metadata.
                    #[cfg(all(not(target_arch = "wasm32"), target_env = "ohos"))]
                    let store: Arc<dyn CredStore> =
                        Arc::new(crate::cred::huks::OhosHuksStore::new(&root.join("creds"))?);
                    #[cfg(all(not(target_arch = "wasm32"), not(target_env = "ohos")))]
                    let store: Arc<dyn CredStore> = Arc::new(OsCredStore::new());
                    #[cfg(target_arch = "wasm32")]
                    let store: Arc<dyn CredStore> = Arc::new(MemoryCredStore::new());
                    store
                }
            }
        };

        let logger: Arc<dyn Logger> = match config.logger {
            Some(logger) => logger,
            None => match FileLogger::new(&root.join("kylindriver.log"), config.log_level) {
                Ok(logger) => Arc::new(logger),
                Err(_) => Arc::new(NullLogger),
            },
        };

        let status = Arc::new(StatusHub::new());
        let policy = SyncPolicy {
            interval_ms: config.interval_ms,
            on_reconnect: config.on_reconnect,
            metered_ok: config.metered_ok,
        };
        let sync = Arc::new(SyncEngine::new(
            meta.clone(),
            creds.clone(),
            logger.clone(),
            Arc::new(FsBlobStore::new(&blobs)?),
            status.clone(),
            policy,
        ));
        sync.start();

        Ok(Arc::new(StorageClient {
            root,
            meta,
            creds,
            logger,
            sync,
            status,
            pending_oauth: Mutex::new(HashMap::new()),
            pending_tokens: Mutex::new(HashMap::new()),
            last_redirect: Mutex::new(None),
            oauth_client_ids: config.oauth_client_ids,
            host_http: config.host_http,
            oauth_redirect_uris: config.oauth_redirect_uris,
        }))
    }

    /// Web build: no filesystem and no OS secure store. Metadata and content use
    /// the host's backends when `config` supplies them (IndexedDB/localStorage for
    /// metadata, OPFS for content) and process memory otherwise; credentials stay
    /// in memory. A `data_dir` is not required.
    #[cfg(not(feature = "native"))]
    pub fn new(config: ClientConfig) -> Result<Arc<StorageClient>> {
        let kv: Arc<dyn HostKv> = config.host_kv.unwrap_or_else(|| Arc::new(MemoryKv::new()));
        let meta: Arc<dyn MetaStore> = Arc::new(HostKvStore::new(kv));
        let creds: Arc<dyn CredStore> = config
            .cred_store
            .unwrap_or_else(|| Arc::new(MemoryCredStore::new()));
        let logger: Arc<dyn Logger> = config.logger.unwrap_or_else(|| Arc::new(NullLogger));
        let blobs: Arc<dyn BlobStore> = config
            .blob_store
            .unwrap_or_else(|| Arc::new(MemoryBlobStore::new()));
        let status = Arc::new(StatusHub::new());
        let policy = SyncPolicy {
            interval_ms: config.interval_ms,
            on_reconnect: config.on_reconnect,
            metered_ok: config.metered_ok,
        };
        let sync = Arc::new(SyncEngine::new(
            meta.clone(),
            creds.clone(),
            logger.clone(),
            blobs,
            status.clone(),
            policy,
        ));
        sync.start();
        Ok(Arc::new(StorageClient {
            root: PathBuf::new(),
            meta,
            creds,
            logger,
            sync,
            status,
            pending_oauth: Mutex::new(HashMap::new()),
            pending_tokens: Mutex::new(HashMap::new()),
            last_redirect: Mutex::new(None),
            oauth_client_ids: config.oauth_client_ids,
            host_http: config.host_http,
            oauth_redirect_uris: config.oauth_redirect_uris,
        }))
    }

    pub fn data_root(&self) -> &PathBuf {
        &self.root
    }

    pub fn meta(&self) -> &Arc<dyn MetaStore> {
        &self.meta
    }

    pub fn sync_engine(&self) -> &Arc<SyncEngine> {
        &self.sync
    }

    pub fn status_hub(&self) -> &Arc<StatusHub> {
        &self.status
    }

    pub fn logger(&self) -> &Arc<dyn Logger> {
        &self.logger
    }

    pub fn provider_count(&self) -> u32 {
        crate::connector::KINDS.len() as u32
    }

    pub fn provider_info(&self, index: u32) -> Result<&'static KindInfo> {
        crate::connector::KINDS
            .get(index as usize)
            .ok_or_else(|| KdError::invalid(format!("provider index {index} is out of range")))
    }

    pub fn probe(&self, kind: &str) -> Result<ProbeInfo> {
        let info = require_kind(kind)?;
        // iCloud availability is a runtime property — the CloudKit bridge must be
        // linked and the host app entitled — so probe instead of trusting the
        // build-time flag (tech_design.md §3.6).
        if let Some(probe) = runtime_probe(info.kind) {
            return Ok(probe);
        }
        Ok(ProbeInfo {
            kind: info.kind.to_string(),
            label: info.display_name.to_string(),
            available: info.available,
            detail: info.detail.to_string(),
        })
    }

    /// Persist a provider and register its connector. Verification happens
    /// before any row is written, so failed credentials leave no provider.
    #[cfg(feature = "native")]
    pub fn connect(&self, request: ConnectRequest) -> Result<String> {
        let info = require_kind(&request.kind)?;
        // `connect_icloud` decides availability by probing the bridge, so the
        // build-time flag must not reject it first.
        if info.kind == "icloud" {
            return self.connect_icloud(&request);
        }
        if !info.available {
            return Err(KdError::unavailable(format!(
                "{} is not available: {}",
                info.display_name, info.detail
            )));
        }
        match request.kind.as_str() {
            "webdav" => self.connect_webdav(&request),
            "google_drive" => self.connect_google(&request),
            "onedrive" => self.connect_onedrive(&request),
            "huawei_drive" => self.connect_huawei(&request),
            other => Err(KdError::unavailable(format!(
                "{other} is not implemented in this build"
            ))),
        }
    }

    /// Web build: every implemented kind is local-first — the provider row and
    /// credentials persist so the queue, records, and privacy lock are real, but
    /// remote flush needs the host transport, so the connector resolves to
    /// typed-unavailable until the host attaches one.
    #[cfg(not(feature = "native"))]
    pub fn connect(&self, request: ConnectRequest) -> Result<String> {
        let info = require_kind(&request.kind)?;
        match request.kind.as_str() {
            "webdav" => self.connect_webdav_local(&request),
            // Cloud kinds need PKCE tokens from `oauth_complete`; the REST
            // connector itself only exists on the host side, registered through
            // the same synchronous transport seam as WebDAV.
            "google_drive" | "onedrive" | "huawei_drive" => self.connect_cloud_local(&request),
            _ => Err(KdError::unavailable(format!(
                "{} is not reachable from the web build yet",
                info.display_name
            ))),
        }
    }

    /// Web cloud connect: attach the tokens from `oauth_complete` to a provider
    /// row. No REST connector is built here — the host registers a synchronous
    /// one through its transport seam, exactly like WebDAV.
    #[cfg(not(feature = "native"))]
    fn connect_cloud_local(&self, request: &ConnectRequest) -> Result<String> {
        let kind = request.kind.as_str();
        let pending_ref = pending_oauth_ref(kind);
        let from_memory = self
            .pending_tokens
            .lock()
            .ok()
            .and_then(|tokens| tokens.get(kind).cloned());
        let credential = match from_memory {
            Some(credential) => credential,
            None => load_json::<OAuthCredential>(&*self.creds, &pending_ref)?.ok_or_else(|| {
                KdError::auth(format!(
                    "{kind} has no tokens yet; run oauth_start then oauth_complete"
                ))
            })?,
        };
        let label = match kind {
            "google_drive" => "Google Drive",
            "onedrive" => "Microsoft OneDrive",
            _ => "HUAWEI Drive",
        };
        let id = uuid::Uuid::new_v4().to_string();
        let cred_ref = format!("kd-{id}");
        store_json(&*self.creds, &cred_ref, &credential)?;
        let mut provider = ProviderConfig::new(
            &id,
            kind,
            request.label.as_deref().unwrap_or(label),
            "pkce",
            Some(cred_ref.clone()),
        );
        provider.status = PROVIDER_CONNECTED.to_string();
        if let Err(err) = self.meta.upsert_provider(&provider) {
            // Roll back the credential so a failed row never leaves a secret
            // orphaned under `kd-{id}`.
            let _ = self.creds.delete(&cred_ref);
            return Err(err);
        }
        // The pending key is a one-shot hand-off; the provider owns the
        // credential from here on.
        let _ = self.creds.delete(&pending_ref);
        if let Ok(mut tokens) = self.pending_tokens.lock() {
            tokens.remove(kind);
        }
        Ok(id)
    }

    /// Find a persisted WebDAV provider with the same endpoint and username.
    ///
    /// The ABI has no "list configured providers" call, so a host relaunching
    /// has to `connect` again. Minting a fresh id on every call would orphan
    /// the records, offline queue and vault salt stored under the old id, so
    /// an identical endpoint/username re-uses that row instead.
    ///
    /// The endpoint lives in the meta store keyed by provider id, not in
    /// `root_uri`: that column is the public `store://` address and carries a
    /// unique index, so two accounts on one server would collide.
    fn existing_webdav(&self, endpoint: &str, username: &str) -> Result<Option<ProviderConfig>> {
        for provider in self.meta.list_providers()? {
            if provider.kind != "webdav"
                || self
                    .meta
                    .get_meta(&Self::endpoint_key(&provider.id))?
                    .as_deref()
                    != Some(endpoint)
            {
                continue;
            }
            // The credential store may not survive a restart (the in-memory
            // store used by tests does not), so a missing credential falls
            // back to the endpoint; an unreadable one is a real error.
            let stored_user = match provider.cred_ref.as_deref() {
                Some(cred_ref) => {
                    crate::cred::load_json::<WebDavCredential>(&*self.creds, cred_ref)?
                        .map(|credential| credential.username)
                }
                None => None,
            };
            let matches = match stored_user {
                Some(user) => user == username,
                None => true,
            };
            if matches {
                return Ok(Some(provider));
            }
        }
        Ok(None)
    }

    fn endpoint_key(provider_id: &str) -> String {
        format!("endpoint:{provider_id}")
    }

    /// Persist a WebDAV provider row and its credentials for `existing` (a
    /// restart re-connect) or mint a new id.
    fn save_webdav(
        &self,
        existing: Option<ProviderConfig>,
        endpoint: String,
        username: String,
        password: String,
        label: Option<&str>,
    ) -> Result<String> {
        let id = match &existing {
            Some(provider) => provider.id.clone(),
            None => uuid::Uuid::new_v4().to_string(),
        };
        let cred_ref = existing
            .as_ref()
            .and_then(|provider| provider.cred_ref.clone())
            .unwrap_or_else(|| format!("kd-{id}"));
        store_json(
            &*self.creds,
            &cred_ref,
            &WebDavCredential {
                endpoint: endpoint.clone(),
                username,
                password,
            },
        )?;
        let mut provider = match existing {
            Some(mut provider) => {
                if let Some(label) = label {
                    provider.label = label.to_string();
                }
                provider
            }
            None => ProviderConfig::new(
                &id,
                "webdav",
                label.unwrap_or("WebDAV / NAS"),
                "basic",
                Some(cred_ref),
            ),
        };
        provider.status = PROVIDER_CONNECTED.to_string();
        provider.updated_at = now_ms();
        self.meta.upsert_provider(&provider)?;
        self.meta.set_meta(&Self::endpoint_key(&id), &endpoint)?;
        Ok(id)
    }

    #[cfg(not(feature = "native"))]
    fn connect_webdav_local(&self, request: &ConnectRequest) -> Result<String> {
        let endpoint = request
            .endpoint
            .clone()
            .filter(|e| !e.trim().is_empty())
            .ok_or_else(|| KdError::invalid("WebDAV endpoint is required"))?;
        let username = request
            .username
            .clone()
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| KdError::invalid("WebDAV username is required"))?;
        let password = request
            .password
            .clone()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| KdError::invalid("WebDAV password is required"))?;

        let existing = self.existing_webdav(&endpoint, &username)?;
        let id = self.save_webdav(
            existing,
            endpoint,
            username,
            password,
            request.label.as_deref(),
        )?;
        Ok(id)
    }

    #[cfg(feature = "native")]
    fn connect_webdav(&self, request: &ConnectRequest) -> Result<String> {
        let endpoint = request
            .endpoint
            .clone()
            .filter(|e| !e.trim().is_empty())
            .ok_or_else(|| KdError::invalid("WebDAV endpoint is required"))?;
        let username = request
            .username
            .clone()
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| KdError::invalid("WebDAV username is required"))?;
        let password = request
            .password
            .clone()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| KdError::invalid("WebDAV password is required"))?;

        let existing = self.existing_webdav(&endpoint, &username)?;
        let connector = WebDavConnector::new(&endpoint, &username, &password)?;
        match connector.list("", None) {
            Ok(_) => {}
            Err(err) if err.code == crate::error::KdCode::NotFound => {}
            // A persisted provider may reopen while the network is down: local-first
            // reads and the durable queue keep working until the next sync. A
            // reachable server still rejects bad credentials.
            Err(err) if err.code == crate::error::KdCode::Network && existing.is_some() => {}
            Err(err) => return Err(err),
        }

        let id = self.save_webdav(
            existing,
            endpoint,
            username,
            password,
            request.label.as_deref(),
        )?;
        self.sync.register_connector(&id, Arc::new(connector));
        Ok(id)
    }

    #[cfg(feature = "native")]
    fn connect_google(&self, request: &ConnectRequest) -> Result<String> {
        // Tokens may have been persisted by `oauth_complete` in this process or
        // by a previous one that crashed before `connect` ran. The pending key
        // is the crash-safe hand-off between the two calls.
        let pending_ref = pending_oauth_ref("google_drive");
        let from_memory = self
            .pending_tokens
            .lock()
            .ok()
            .and_then(|tokens| tokens.get("google_drive").cloned());
        let credential = match from_memory {
            Some(credential) => credential,
            None => load_json::<OAuthCredential>(&*self.creds, &pending_ref)?.ok_or_else(|| {
                KdError::auth("Google Drive has no tokens yet; run oauth_start then oauth_complete")
            })?,
        };
        let connector =
            crate::connector::cloud::GoogleDriveConnector::new(&credential.access_token)?;
        let id = uuid::Uuid::new_v4().to_string();
        let cred_ref = format!("kd-{id}");
        store_json(&*self.creds, &cred_ref, &credential)?;
        let mut provider = ProviderConfig::new(
            &id,
            "google_drive",
            request.label.as_deref().unwrap_or("Google Drive"),
            "pkce",
            Some(cred_ref),
        );
        provider.status = PROVIDER_CONNECTED.to_string();
        self.meta.upsert_provider(&provider)?;
        // The pending key is a one-shot hand-off; the provider now owns the
        // credential under its own ref.
        let _ = self.creds.delete(&pending_ref);
        if let Ok(mut tokens) = self.pending_tokens.lock() {
            tokens.remove("google_drive");
        }
        self.sync.register_connector(&id, Arc::new(connector));
        Ok(id)
    }

    #[cfg(feature = "native")]
    fn connect_onedrive(&self, request: &ConnectRequest) -> Result<String> {
        let pending_ref = pending_oauth_ref("onedrive");
        let from_memory = self
            .pending_tokens
            .lock()
            .ok()
            .and_then(|tokens| tokens.get("onedrive").cloned());
        let credential = match from_memory {
            Some(credential) => credential,
            None => load_json::<OAuthCredential>(&*self.creds, &pending_ref)?.ok_or_else(|| {
                KdError::auth("OneDrive has no tokens yet; run oauth_start then oauth_complete")
            })?,
        };
        let connector = OneDriveConnector::new(&credential.access_token)?;
        let id = uuid::Uuid::new_v4().to_string();
        let cred_ref = format!("kd-{id}");
        store_json(&*self.creds, &cred_ref, &credential)?;
        let mut provider = ProviderConfig::new(
            &id,
            "onedrive",
            request.label.as_deref().unwrap_or("Microsoft OneDrive"),
            "pkce",
            Some(cred_ref),
        );
        provider.status = PROVIDER_CONNECTED.to_string();
        self.meta.upsert_provider(&provider)?;
        let _ = self.creds.delete(&pending_ref);
        if let Ok(mut tokens) = self.pending_tokens.lock() {
            tokens.remove("onedrive");
        }
        self.sync.register_connector(&id, Arc::new(connector));
        Ok(id)
    }

    #[cfg(feature = "native")]
    fn connect_huawei(&self, request: &ConnectRequest) -> Result<String> {
        let pending_ref = pending_oauth_ref("huawei_drive");
        let from_memory = self
            .pending_tokens
            .lock()
            .ok()
            .and_then(|tokens| tokens.get("huawei_drive").cloned());
        let credential = match from_memory {
            Some(credential) => credential,
            None => load_json::<OAuthCredential>(&*self.creds, &pending_ref)?.ok_or_else(|| {
                KdError::auth("HUAWEI Drive has no tokens yet; run oauth_start then oauth_complete")
            })?,
        };
        let connector = HuaweiDriveConnector::new(&credential.access_token)?;
        let id = uuid::Uuid::new_v4().to_string();
        let cred_ref = format!("kd-{id}");
        store_json(&*self.creds, &cred_ref, &credential)?;
        let mut provider = ProviderConfig::new(
            &id,
            "huawei_drive",
            request.label.as_deref().unwrap_or("HUAWEI Drive"),
            "pkce",
            Some(cred_ref),
        );
        provider.status = PROVIDER_CONNECTED.to_string();
        self.meta.upsert_provider(&provider)?;
        let _ = self.creds.delete(&pending_ref);
        if let Ok(mut tokens) = self.pending_tokens.lock() {
            tokens.remove("huawei_drive");
        }
        self.sync.register_connector(&id, Arc::new(connector));
        Ok(id)
    }

    /// iCloud has no credentials to collect: the OS holds the account and the
    /// bridge holds the container, so "connect" verifies the container is
    /// reachable and then persists an `icloud_container` provider row.
    #[cfg(feature = "native")]
    fn connect_icloud(&self, request: &ConnectRequest) -> Result<String> {
        let connector = ICloudConnector::new();
        let probe = connector.probe()?;
        if !probe.available {
            return Err(KdError::unavailable(probe.detail));
        }
        // An entitlement can be present while the container is not reachable
        // (signed out of iCloud, zone missing): verify before writing the row.
        match connector.list("", None) {
            Ok(_) => {}
            Err(err) if err.code == crate::error::KdCode::NotFound => {}
            Err(err) => return Err(err),
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mut provider = ProviderConfig::new(
            &id,
            "icloud",
            request.label.as_deref().unwrap_or(ICLOUD_LABEL),
            "icloud_container",
            None,
        );
        provider.status = PROVIDER_CONNECTED.to_string();
        self.meta.upsert_provider(&provider)?;
        self.sync.register_connector(&id, Arc::new(connector));
        Ok(id)
    }

    pub fn disconnect(&self, provider_id: &str) -> Result<()> {
        let provider = self
            .meta
            .get_provider(provider_id)?
            .ok_or_else(|| KdError::not_found("provider is not configured"))?;
        if let Some(cred_ref) = provider.cred_ref {
            let _ = self.creds.delete(&cred_ref);
        }
        self.meta.delete_provider(provider_id)?;
        self.sync.unregister_connector(provider_id);
        self.sync.unregister_vault(provider_id);
        Ok(())
    }

    /// Begin a PKCE sign-in. The host opens the returned URL in the system
    /// browser (native) or a popup/iframe (web) and later hands the redirect URL
    /// back to [`StorageClient::oauth_complete`].
    ///
    /// The client id comes from [`ClientConfig::oauth_client_ids`] when the host
    /// supplied one, otherwise from the matching `KYLINDRIVER_*_CLIENT_ID`
    /// environment variable (native builds).
    pub fn oauth_start(&self, kind: &str) -> Result<String> {
        let client_id = self.oauth_client_id(kind)?;
        let redirect = self.oauth_redirect(kind);
        let config = oauth_config(kind, &client_id, Some(&redirect))?;
        let pkce = Pkce::generate();
        let url = authorize_url(&config, &pkce)?;
        if let Ok(mut pending) = self.pending_oauth.lock() {
            pending.insert(pkce.state.clone(), (kind.to_string(), pkce));
        }
        Ok(url)
    }

    /// The redirect URI for a kind: the host-supplied one when present, else
    /// the native loopback listener.
    fn oauth_redirect(&self, kind: &str) -> String {
        self.oauth_redirect_uris
            .get(kind)
            .map(|uri| uri.trim())
            .filter(|uri| !uri.is_empty())
            .map(|uri| uri.to_string())
            .unwrap_or_else(|| crate::oauth::DEFAULT_REDIRECT_URI.to_string())
    }

    fn oauth_client_id(&self, kind: &str) -> Result<String> {
        if let Some(id) = self
            .oauth_client_ids
            .get(kind)
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
        {
            return Ok(id.to_string());
        }
        #[cfg(feature = "native")]
        {
            let resolved = match kind {
                "google_drive" => google_client_id(),
                "onedrive" => onedrive_client_id(),
                "huawei_drive" => huawei_client_id(),
                _ => None,
            };
            if let Some(id) = resolved {
                return Ok(id);
            }
        }
        Err(KdError::invalid(format!(
            "OAuth is not configured for {kind}; set ClientConfig::oauth_client_ids or the matching KYLINDRIVER_*_CLIENT_ID"
        )))
    }

    /// The synchronous transport used for the token POST: a host-injected one
    /// wins everywhere; otherwise native falls back to the built-in blocking
    /// client, and the web build reports the typed-unavailable boundary.
    fn token_transport(&self) -> Result<Arc<dyn TokenTransport>> {
        if let Some(transport) = &self.host_http {
            return Ok(transport.clone());
        }
        #[cfg(feature = "native")]
        {
            Ok(Arc::new(crate::oauth::ReqwestTransport::new()))
        }
        #[cfg(not(feature = "native"))]
        {
            Err(KdError::unavailable(
                "OAuth token exchange needs the host HTTP transport; pass a TokenTransport in ClientConfig",
            ))
        }
    }

    /// Complete a sign-in from the redirect URL the provider sent back. `state`
    /// is matched against the pending value from [`StorageClient::oauth_start`].
    pub fn oauth_complete(&self, redirect_url: &str) -> Result<()> {
        let (code, state) = parse_redirect(redirect_url)?;
        let matched = self
            .pending_oauth
            .lock()
            .map_err(|_| KdError::internal("oauth state poisoned"))?
            .get(&state)
            .cloned();
        let Some((kind, pkce)) = matched else {
            // Idempotency: a redirect replayed after the exchange succeeded is a
            // no-op, but only when the same URL was already completed for this
            // kind and its pending credential still exists.
            let replay = self.last_redirect.lock().ok().and_then(|last| {
                last.as_ref()
                    .filter(|(url, _)| url == redirect_url)
                    .map(|(_, kind)| kind.clone())
            });
            if let Some(kind) = replay {
                if load_json::<OAuthCredential>(&*self.creds, &pending_oauth_ref(&kind))?.is_some()
                {
                    return Ok(());
                }
            }
            return Err(KdError::auth(
                "no pending authorization matches this redirect (state mismatch)",
            ));
        };
        // Reuse the same resolution as `oauth_start`, so a kind wired there can
        // never fall through to a different client id or endpoint set here.
        let client_id = self.oauth_client_id(&kind)?;
        let redirect = self.oauth_redirect(&kind);
        let config = oauth_config(&kind, &client_id, Some(&redirect))?;
        let transport = self.token_transport()?;
        let credential = exchange_code_with(transport.as_ref(), &config, &pkce, &code)?;
        // Persist before returning: a crash between the redirect exchange and
        // `connect` must not lose the authorization.
        store_json(&*self.creds, &pending_oauth_ref(&kind), &credential)?;
        if let Ok(mut tokens) = self.pending_tokens.lock() {
            tokens.insert(kind.clone(), credential);
        }
        if let Ok(mut pending) = self.pending_oauth.lock() {
            pending.remove(&state);
        }
        if let Ok(mut last) = self.last_redirect.lock() {
            *last = Some((redirect_url.to_string(), kind));
        }
        Ok(())
    }

    /// The OAuth credential attached to a connected provider. A host-side
    /// connector that makes its own REST calls (the web transport seam) reads
    /// the access token and refresh token here instead of duplicating them.
    pub fn provider_credential(&self, provider_id: &str) -> Result<OAuthCredential> {
        let provider = self.meta.get_provider(provider_id)?.ok_or_else(|| {
            KdError::not_found(format!("provider {provider_id} is not configured"))
        })?;
        if !matches!(
            provider.kind.as_str(),
            "google_drive" | "onedrive" | "huawei_drive"
        ) {
            return Err(KdError::invalid(format!(
                "provider {} does not use OAuth",
                provider.kind
            )));
        }
        let cred_ref = provider.cred_ref.as_deref().ok_or_else(|| {
            KdError::auth(format!(
                "provider {} has no credential attached",
                provider.kind
            ))
        })?;
        load_json::<OAuthCredential>(&*self.creds, cred_ref)?.ok_or_else(|| {
            KdError::auth(format!(
                "credential for {} is missing from the store",
                provider.kind
            ))
        })
    }

    /// Refresh a connected cloud provider's access token through the same
    /// transport used for sign-in, and persist the result. Web hosts call this
    /// when `expires_at` has passed before their REST calls.
    pub fn refresh_provider_credential(&self, provider_id: &str) -> Result<OAuthCredential> {
        let provider = self.meta.get_provider(provider_id)?.ok_or_else(|| {
            KdError::not_found(format!("provider {provider_id} is not configured"))
        })?;
        if !matches!(
            provider.kind.as_str(),
            "google_drive" | "onedrive" | "huawei_drive"
        ) {
            return Err(KdError::invalid(format!(
                "provider {} does not use OAuth",
                provider.kind
            )));
        }
        let cred_ref = provider.cred_ref.clone().ok_or_else(|| {
            KdError::auth(format!(
                "provider {} has no credential attached",
                provider.kind
            ))
        })?;
        let credential =
            load_json::<OAuthCredential>(&*self.creds, &cred_ref)?.ok_or_else(|| {
                KdError::auth(format!(
                    "credential for {} is missing from the store",
                    provider.kind
                ))
            })?;
        let refresh_token = credential.refresh_token.clone().ok_or_else(|| {
            KdError::auth("the stored credential has no refresh token; re-run the sign-in")
        })?;
        // `validate()` requires a parseable redirect URI even though a refresh
        // request does not send one.
        let redirect = self.oauth_redirect(&provider.kind);
        let config = oauth_config(&provider.kind, &credential.client_id, Some(&redirect))?;
        let transport = self.token_transport()?;
        let mut refreshed =
            crate::oauth::refresh_access_token_with(transport.as_ref(), &config, &refresh_token)?;
        // Google omits `refresh_token` on a refresh response; without carrying
        // the old one forward, the second refresh would have nothing to send.
        if refreshed.refresh_token.is_none() {
            refreshed.refresh_token = Some(refresh_token);
        }
        store_json(&*self.creds, &cred_ref, &refreshed)?;
        Ok(refreshed)
    }

    fn require_provider(&self, provider_id: &str) -> Result<ProviderConfig> {
        self.meta
            .get_provider(provider_id)?
            .ok_or_else(|| KdError::not_found(format!("provider {provider_id} is not configured")))
    }

    pub fn put(&self, provider_id: &str, uri: &str, data: &[u8]) -> Result<()> {
        let path = normalize_path(uri)?;
        self.require_provider(provider_id)?;
        let content_ref = self.sync.write_blob(data)?;
        let client_id = self.meta.client_id()?;

        let mut record = self
            .meta
            .get_record(provider_id, &path)?
            .unwrap_or_else(|| {
                Record::new_local(provider_id, &path, &content_ref, data.len() as i64)
            });
        record.content_ref = Some(content_ref.clone());
        record.size = data.len() as i64;
        record.local_mtime = now_ms();
        record.state = STATE_LOCAL_DIRTY.to_string();
        record.policy_version = POLICY_VERSION;

        let item = QueueItem::new(provider_id, &path, OP_PUT, Some(content_ref), &client_id);
        self.meta.upsert_record_and_enqueue(&record, &item)?;
        let _ = self.sync.kick(Some(provider_id));
        Ok(())
    }

    pub fn get(&self, provider_id: &str, uri: &str) -> Result<Vec<u8>> {
        let path = normalize_path(uri)?;
        let provider = self.require_provider(provider_id)?;
        let record = self.meta.get_record(provider_id, &path)?;

        if let Some(record) = record.as_ref() {
            if let Some(content_ref) = record.content_ref.as_deref() {
                if self.sync.blob_exists(content_ref) {
                    return self.sync.read_blob(content_ref);
                }
            }
        }

        let connector = self.sync.connector_for(provider_id)?;
        let bytes = connector.read(&path)?;
        let plaintext = if provider.vault_enabled {
            let vault = self
                .sync
                .vault(provider_id)
                .ok_or_else(|| KdError::vault("privacy lock is enabled but the vault is locked"))?;
            vault.open(&path, &bytes)?
        } else {
            bytes
        };
        let content_ref = self.sync.write_blob(&plaintext)?;
        let mut record = record.unwrap_or_else(|| Record {
            provider_id: provider_id.to_string(),
            path: path.clone(),
            content_ref: None,
            size: 0,
            local_mtime: now_ms(),
            remote_marker: None,
            remote_mtime: None,
            last_sync_at: None,
            state: STATE_CLEAN.to_string(),
            policy_version: POLICY_VERSION,
        });
        record.content_ref = Some(content_ref);
        record.size = plaintext.len() as i64;
        record.state = STATE_CLEAN.to_string();
        record.last_sync_at = Some(now_ms());
        self.meta.upsert_record(&record)?;
        Ok(plaintext)
    }

    pub fn list(&self, provider_id: &str, prefix: &str) -> Result<ListPage> {
        self.require_provider(provider_id)?;
        let normalized = if prefix.trim().is_empty() {
            String::new()
        } else {
            normalize_path(prefix)?
        };
        let records = self.meta.list_records(provider_id)?;
        let mut items: Vec<ListItem> = records
            .into_iter()
            .filter(|r| normalized.is_empty() || r.path.starts_with(&normalized))
            .map(|r| ListItem {
                path: r.path,
                size: r.size,
                state: r.state,
                marker: r.remote_marker,
                local: r.content_ref.is_some(),
            })
            .collect();

        if let Some(connector) = self.sync.active_connector(provider_id) {
            // Walk every remote page; connectors return an opaque `next` cursor
            // (OneDrive `@odata.nextLink`, Google `nextPageToken`) so listings
            // with more items than a single page are not silently truncated.
            let mut cursor: Option<String> = None;
            let mut fetched = false;
            loop {
                let page = match connector.list(&normalized, cursor.as_deref()) {
                    Ok(page) => page,
                    Err(err) => {
                        // A failure before any page means the remote is
                        // unreachable or unauthorized — surface it instead of
                        // hiding it behind local records only. Once at least one
                        // page succeeded, tolerate a later-page error and return
                        // what we already collected.
                        if !fetched {
                            return Err(err);
                        }
                        break;
                    }
                };
                fetched = true;
                for entry in page.entries.into_iter().filter(|e| !e.is_dir) {
                    // Remote names are untrusted: drop anything that is not a
                    // clean relative path instead of surfacing it to the host.
                    let Ok(path) = normalize_path(&entry.path) else {
                        continue;
                    };
                    if !items.iter().any(|i| i.path == path) {
                        items.push(ListItem {
                            path,
                            size: entry.size,
                            state: STATE_CLEAN.to_string(),
                            marker: entry.marker,
                            local: false,
                        });
                    }
                }
                let Some(next) = page.next else {
                    break;
                };
                cursor = Some(next);
            }
        }

        items.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(ListPage { items, next: None })
    }

    pub fn delete(&self, provider_id: &str, uri: &str) -> Result<()> {
        let path = normalize_path(uri)?;
        self.require_provider(provider_id)?;
        let client_id = self.meta.client_id()?;
        let existing = self.meta.get_record(provider_id, &path)?;
        let mut record = existing.clone().unwrap_or_else(|| Record {
            provider_id: provider_id.to_string(),
            path: path.clone(),
            content_ref: None,
            size: 0,
            local_mtime: now_ms(),
            remote_marker: None,
            remote_mtime: None,
            last_sync_at: None,
            state: STATE_LOCAL_DIRTY.to_string(),
            policy_version: POLICY_VERSION,
        });
        if let Some(content_ref) = record.content_ref.take() {
            let _ = self.sync.remove_blob(&content_ref);
        }
        record.state = STATE_LOCAL_DIRTY.to_string();
        record.local_mtime = now_ms();
        let item = QueueItem::new(provider_id, &path, OP_DELETE, None, &client_id);
        self.meta.upsert_record_and_enqueue(&record, &item)?;
        let _ = self.sync.kick(Some(provider_id));
        Ok(())
    }

    pub fn sync(&self, provider_id: &str, options: SyncOptions) -> Result<()> {
        self.require_provider(provider_id)?;
        self.sync.request_sync(provider_id, options.restore_probe)
    }

    pub fn queue_stats(&self) -> Result<(u32, Option<i64>)> {
        self.sync.queue_stats()
    }

    pub fn vault_enable(&self, provider_id: &str, passphrase: &str) -> Result<()> {
        if passphrase.is_empty() {
            return Err(KdError::invalid("passphrase must not be empty"));
        }
        let mut provider = self.require_provider(provider_id)?;
        if provider.vault_enabled {
            return Err(KdError::invalid("privacy lock is already enabled"));
        }
        let salt = new_salt();
        let vault = Arc::new(Vault::unlock(passphrase, &salt)?);
        // Store a verifier so a wrong passphrase fails fast on unlock/disable
        // instead of silently deriving a different key.
        self.store_vault_check(provider_id, &vault)?;
        provider.vault_enabled = true;
        provider.vault_salt = Some(salt);
        provider.updated_at = now_ms();
        self.meta.upsert_provider(&provider)?;
        self.sync.register_vault(provider_id, vault);
        self.requeue_all(provider_id)?;
        Ok(())
    }

    pub fn vault_disable(&self, provider_id: &str, passphrase: &str) -> Result<()> {
        let mut provider = self.require_provider(provider_id)?;
        if !provider.vault_enabled {
            return Err(KdError::invalid("privacy lock is not enabled"));
        }
        let salt = provider
            .vault_salt
            .clone()
            .ok_or_else(|| KdError::vault("vault salt is missing"))?;
        let vault = Vault::unlock(passphrase, &salt)?;
        self.verify_vault_passphrase(provider_id, &vault)?;
        provider.vault_enabled = false;
        provider.vault_salt = None;
        provider.updated_at = now_ms();
        self.meta.upsert_provider(&provider)?;
        self.sync.unregister_vault(provider_id);
        self.requeue_all(provider_id)?;
        Ok(())
    }

    fn vault_check_key(provider_id: &str) -> String {
        format!("vault_check:{provider_id}")
    }

    fn store_vault_check(&self, provider_id: &str, vault: &Vault) -> Result<()> {
        let sealed = vault.seal(VAULT_VERIFY_PATH, VAULT_VERIFY_TEXT)?;
        self.meta.set_meta(
            &Self::vault_check_key(provider_id),
            &STANDARD.encode(sealed),
        )
    }

    fn verify_vault_passphrase(&self, provider_id: &str, vault: &Vault) -> Result<()> {
        let stored = self
            .meta
            .get_meta(&Self::vault_check_key(provider_id))?
            .ok_or_else(|| {
                KdError::vault("vault verifier is missing; re-enable the privacy lock")
            })?;
        let sealed = STANDARD
            .decode(stored)
            .map_err(|_| KdError::vault("vault verifier is corrupted"))?;
        let opened = vault.open(VAULT_VERIFY_PATH, &sealed)?;
        if opened != VAULT_VERIFY_TEXT {
            return Err(KdError::vault("vault verifier mismatch"));
        }
        Ok(())
    }

    pub fn vault_status(&self, provider_id: &str) -> Result<bool> {
        Ok(self.require_provider(provider_id)?.vault_enabled)
    }

    fn requeue_all(&self, provider_id: &str) -> Result<()> {
        let client_id = self.meta.client_id()?;
        for mut record in self.meta.list_records(provider_id)? {
            if record.content_ref.is_none() {
                continue;
            }
            record.state = STATE_LOCAL_DIRTY.to_string();
            record.local_mtime = now_ms();
            let item = QueueItem::new(
                provider_id,
                &record.path,
                OP_PUT,
                record.content_ref.clone(),
                &client_id,
            );
            self.meta.upsert_record_and_enqueue(&record, &item)?;
        }
        let _ = self.sync.kick(Some(provider_id));
        Ok(())
    }

    pub fn status_subscribe(&self, sink: Option<Arc<dyn StatusSink>>) {
        self.status.set_sink(sink);
    }

    pub fn last_status(&self) -> Option<StatusEvent> {
        self.status.last()
    }

    pub fn connector_for(&self, provider_id: &str) -> Result<Arc<dyn Connector>> {
        self.sync.connector_for(provider_id)
    }

    /// Upload `data` through the connector's resumable chunk contract (R-14).
    ///
    /// The cursor is persisted in `ChunkManifest`: if the process dies mid-way,
    /// calling this again with the same `uri` **and the same bytes** resumes at
    /// the first part the provider did not acknowledge. The manifest carries a
    /// SHA-256 of the body, so a resume with different content starts over
    /// instead of splicing old parts onto new bytes. `restart` discards the
    /// cursor and opens a new session (use it once a provider reports its
    /// session expired). Empty bodies and non-chunked providers surface a typed
    /// error — use `write` for those.
    pub fn upload_chunked(
        &self,
        provider_id: &str,
        uri: &str,
        data: &[u8],
        restart: bool,
    ) -> Result<Option<String>> {
        let path = normalize_path(uri)?;
        self.require_provider(provider_id)?;
        let connector = self.sync.connector_for(provider_id)?;
        if data.is_empty() {
            return Err(KdError::invalid(
                "chunked upload requires a non-empty body; use write for empty files",
            ));
        }
        let fingerprint = content_fingerprint(data);
        // Reuse the record's last remote marker as the optimistic precondition so
        // a chunked upload cannot blindly overwrite a version a peer changed.
        let expect = self
            .meta
            .get_record(provider_id, &path)?
            .and_then(|record| record.remote_marker);

        let existing = self.meta.chunk_get(provider_id, &path)?;
        let resumable = match &existing {
            Some(manifest)
                if !restart
                    && manifest.session_ref.is_some()
                    && manifest.total_size == data.len() as i64
                    && manifest.content_hash.as_deref() == Some(fingerprint.as_str()) =>
            {
                true
            }
            _ => false,
        };
        if !resumable {
            // Drop the previous session before opening a new one so a restart
            // cannot leak provider sessions or staged parts.
            if let Some(old) = &existing {
                if let Some(reference) = old.session_ref.as_deref() {
                    let old_session = ChunkSession {
                        path: path.clone(),
                        session_ref: reference.to_string(),
                        chunk_size: old.chunk_size,
                        total_parts: old.total_parts,
                        total_size: old.total_size,
                    };
                    let _ = connector.abort_chunked(&old_session);
                }
            }
        }

        let mut manifest = match existing {
            Some(existing) if resumable => existing,
            _ => {
                let opened =
                    connector.begin_chunked(&path, data.len() as u64, expect.as_deref())?;
                let fresh = ChunkManifest {
                    provider_id: provider_id.to_string(),
                    path: path.clone(),
                    total_size: opened.total_size,
                    chunk_size: opened.chunk_size,
                    total_parts: opened.total_parts,
                    cursor: 0,
                    session_ref: Some(opened.session_ref.clone()),
                    content_hash: Some(fingerprint),
                    updated_at: now_ms(),
                };
                self.meta.chunk_set(&fresh)?;
                fresh
            }
        };

        let session = ChunkSession {
            path: path.clone(),
            session_ref: manifest.session_ref.clone().unwrap_or_default(),
            chunk_size: manifest.chunk_size,
            total_parts: manifest.total_parts,
            total_size: manifest.total_size,
        };
        // A manifest row is provider-maintained; reject one whose geometry does
        // not match its own total instead of slicing `data` out of bounds.
        if session.chunk_size <= 0
            || session.total_parts <= 0
            || (session.total_parts - 1) * session.chunk_size >= session.total_size
            || manifest.cursor < 0
            || manifest.cursor > session.total_parts
        {
            return Err(KdError::storage(format!(
                "{path}: corrupt chunk manifest; retry with restart"
            )));
        }
        // A manifest whose cursor already reached the end means every part was
        // acknowledged and only the commit acknowledgement was lost. Replay the
        // commit unconditionally: the provider has nothing left to write, and a
        // strict precondition would report our own commit as a peer conflict.
        let replaying = manifest.session_ref.is_some() && manifest.cursor >= session.total_parts;
        for part in manifest.cursor..session.total_parts {
            let (start, end) = chunk_range(&session, part)?;
            connector.write_chunk(&session, part, &data[start as usize..end as usize])?;
            manifest.cursor = part + 1;
            manifest.updated_at = now_ms();
            self.meta.chunk_set(&manifest)?;
        }

        let finish_expect = if replaying { None } else { expect.as_deref() };
        let marker = connector.finish_chunked(&session, finish_expect)?;
        if let Some(marker) = marker.as_deref() {
            if let Some(mut record) = self.meta.get_record(provider_id, &path)? {
                record.remote_marker = Some(marker.to_string());
                record.remote_mtime = Some(now_ms());
                record.last_sync_at = Some(now_ms());
                record.state = STATE_CLEAN.to_string();
                self.meta.upsert_record(&record)?;
            }
        }
        // Mark the row complete so the next upload opens a fresh session
        // instead of replaying one that is already committed.
        manifest.cursor = session.total_parts;
        manifest.session_ref = None;
        manifest.updated_at = now_ms();
        self.meta.chunk_set(&manifest)?;
        Ok(marker)
    }

    pub fn kind_info(&self, kind: &str) -> Option<&'static KindInfo> {
        kind_info(kind)
    }
}

/// Stable fingerprint for a resumable upload body (base64url SHA-256).
pub fn content_fingerprint(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_normalize() {
        assert_eq!(normalize_path("notes/a.txt").unwrap(), "notes/a.txt");
        assert_eq!(normalize_path("/notes/a.txt/").unwrap(), "notes/a.txt");
        assert_eq!(
            normalize_path("store://pid/notes/a.txt").unwrap(),
            "notes/a.txt"
        );
        assert_eq!(normalize_path("notes\\a.txt").unwrap(), "notes/a.txt");
        assert_eq!(normalize_path("notes/./a.txt").unwrap(), "notes/a.txt");
    }

    #[test]
    fn path_traversal_rejected() {
        assert_eq!(
            normalize_path("../etc/passwd").unwrap_err().code,
            crate::error::KdCode::InvalidArg
        );
        assert_eq!(
            normalize_path("a/../../b").unwrap_err().code,
            crate::error::KdCode::InvalidArg
        );
        assert_eq!(
            normalize_path("").unwrap_err().code,
            crate::error::KdCode::InvalidArg
        );
        assert_eq!(
            normalize_path("store://pid/").unwrap_err().code,
            crate::error::KdCode::InvalidArg
        );
    }
}
