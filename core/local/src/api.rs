//! Public Rust API behind the C ABI: local-first operations, providers, vault.

use crate::connector::cloud::{
    authorize_url, exchange_code, google_client_id, onedrive_client_id, parse_redirect,
    OAuthClientConfig, OneDriveConnector, Pkce,
};
use crate::connector::huawei::{huawei_client_id, huawei_oauth_config, HuaweiDriveConnector};
use crate::connector::icloud::{ICloudConnector, ICLOUD_LABEL};
use crate::connector::webdav::WebDavConnector;
use crate::connector::{kind_info, require_kind, runtime_probe, Connector, KindInfo};
#[cfg(not(target_arch = "wasm32"))]
use crate::cred::OsCredStore;
use crate::cred::{
    load_json, store_json, CredStore, MemoryCredStore, OAuthCredential, WebDavCredential,
};
use crate::error::{KdError, Result};
use crate::logger::{FileLogger, Level, Logger, NullLogger};
use crate::meta::{MetaStore, SqliteStore};
use crate::model::*;
use crate::sync::{StatusHub, StatusSink, SyncEngine, SyncPolicy};
use crate::vault::{new_salt, Vault};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Serialize;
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

pub struct ClientConfig {
    pub data_dir: String,
    pub interval_ms: u64,
    pub on_reconnect: bool,
    pub metered_ok: bool,
    pub log_level: Level,
    pub cred_store: Option<Arc<dyn CredStore>>,
    pub logger: Option<Arc<dyn Logger>>,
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
    pending_oauth: Mutex<HashMap<String, Pkce>>,
    pending_tokens: Mutex<HashMap<String, OAuthCredential>>,
    last_redirect: Mutex<Option<String>>,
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
                    #[cfg(not(target_arch = "wasm32"))]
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
            blobs,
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

        let connector = WebDavConnector::new(&endpoint, &username, &password)?;
        match connector.list("", None) {
            Ok(_) => {}
            Err(err) if err.code == crate::error::KdCode::NotFound => {}
            Err(err) => return Err(err),
        }

        let id = uuid::Uuid::new_v4().to_string();
        let cred_ref = format!("kd-{id}");
        store_json(
            &*self.creds,
            &cred_ref,
            &WebDavCredential {
                endpoint,
                username,
                password,
            },
        )?;
        let mut provider = ProviderConfig::new(
            &id,
            "webdav",
            request.label.as_deref().unwrap_or("WebDAV / NAS"),
            "basic",
            Some(cred_ref),
        );
        provider.status = PROVIDER_CONNECTED.to_string();
        self.meta.upsert_provider(&provider)?;
        self.sync.register_connector(&id, Arc::new(connector));
        Ok(id)
    }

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

    pub fn oauth_start(&self, kind: &str) -> Result<String> {
        let client_id = self.oauth_client_id(kind)?;
        let config = self.oauth_config(kind, &client_id)?;
        let pkce = Pkce::generate();
        let url = authorize_url(&config, &pkce)?;
        if let Ok(mut pending) = self.pending_oauth.lock() {
            pending.insert(kind.to_string(), pkce);
        }
        Ok(url)
    }

    fn oauth_client_id(&self, kind: &str) -> Result<String> {
        let resolved = match kind {
            "google_drive" => google_client_id(),
            "onedrive" => onedrive_client_id(),
            "huawei_drive" => huawei_client_id(),
            _ => None,
        };
        resolved.ok_or_else(|| {
            KdError::invalid(format!(
                "OAuth is not configured for {kind}; set the matching KYLINDRIVER_*_CLIENT_ID"
            ))
        })
    }

    fn oauth_config(&self, kind: &str, client_id: &str) -> Result<OAuthClientConfig> {
        match kind {
            "google_drive" => Ok(OAuthClientConfig::google(client_id)),
            "onedrive" => Ok(OAuthClientConfig::onedrive(client_id)),
            "huawei_drive" => Ok(huawei_oauth_config(client_id)),
            _ => Err(KdError::unavailable(format!(
                "OAuth is not implemented for {kind} in this build"
            ))),
        }
    }

    pub fn oauth_complete(&self, redirect_url: &str) -> Result<()> {
        let (code, state) = parse_redirect(redirect_url)?;
        let kind = {
            let pending = self
                .pending_oauth
                .lock()
                .map_err(|_| KdError::internal("oauth state poisoned"))?;
            pending
                .iter()
                .find(|(_, pkce)| pkce.state == state)
                .map(|(kind, _)| kind.clone())
        };
        let Some(kind) = kind else {
            if self
                .last_redirect
                .lock()
                .map(|last| last.as_deref() == Some(redirect_url))
                .unwrap_or(false)
                && self
                    .pending_tokens
                    .lock()
                    .map(|tokens| !tokens.is_empty())
                    .unwrap_or(false)
            {
                return Ok(());
            }
            return Err(KdError::auth(
                "no pending authorization matches this redirect (state mismatch)",
            ));
        };
        let pkce = self
            .pending_oauth
            .lock()
            .map_err(|_| KdError::internal("oauth state poisoned"))?
            .get(&kind)
            .cloned()
            .ok_or_else(|| KdError::auth("authorization state disappeared"))?;
        // Reuse the same resolution as `oauth_start`, so a kind wired there can
        // never fall through to a different client id or endpoint set here.
        let client_id = self.oauth_client_id(&kind)?;
        let config = self.oauth_config(&kind, &client_id)?;
        let credential = exchange_code(&config, &pkce, &code)?;
        // Persist before returning: a crash between the redirect exchange and
        // `connect` must not lose the authorization.
        store_json(&*self.creds, &pending_oauth_ref(&kind), &credential)?;
        if let Ok(mut tokens) = self.pending_tokens.lock() {
            tokens.insert(kind.clone(), credential);
        }
        if let Ok(mut pending) = self.pending_oauth.lock() {
            pending.remove(&kind);
        }
        if let Ok(mut last) = self.last_redirect.lock() {
            *last = Some(redirect_url.to_string());
        }
        Ok(())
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
                let blob = self.sync.blob_path(content_ref);
                if blob.exists() {
                    return std::fs::read(blob).map_err(|err| {
                        KdError::storage(format!("cannot read cached blob: {err}"))
                    });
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

        if let Ok(connector) = self.sync.connector_for(provider_id) {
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
            let _ = std::fs::remove_file(self.sync.blob_path(&content_ref));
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

    pub fn kind_info(&self, kind: &str) -> Option<&'static KindInfo> {
        kind_info(kind)
    }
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
