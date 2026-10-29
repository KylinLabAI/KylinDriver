//! Sync engine: durable queue flush, periodic sync pass, LWW conflict handling.
//!
//! Runs on one dedicated worker thread; no async runtime (tech_design.md §3.3/§4).

use crate::connector::cloud::{refresh_access_token, GoogleDriveConnector, OAuthClientConfig};
use crate::connector::huawei::HuaweiDriveConnector;
use crate::connector::icloud::ICloudConnector;
use crate::connector::webdav::WebDavConnector;
use crate::connector::{Connector, UnavailableConnector};
use crate::cred::{load_json, CredStore, OAuthCredential, WebDavCredential};
use crate::error::{KdCode, KdError, Result};
use crate::logger::{Level, Logger};
use crate::meta::MetaStore;
use crate::model::*;
use crate::vault::Vault;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct SyncPolicy {
    pub interval_ms: u64,
    pub on_reconnect: bool,
    pub metered_ok: bool,
}

impl Default for SyncPolicy {
    fn default() -> Self {
        SyncPolicy {
            interval_ms: 60_000,
            on_reconnect: true,
            metered_ok: true,
        }
    }
}

#[derive(Debug, Clone)]
struct SyncRequest {
    provider_id: Option<String>,
    restore_probe: bool,
    shutdown: bool,
}

/// Status callback contract. The FFI adapter supplies a sink that calls the
/// host callback on this worker thread.
pub trait StatusSink: Send + Sync {
    fn emit(&self, event: &StatusEvent);
}

pub struct StatusHub {
    sink: Mutex<Option<Arc<dyn StatusSink>>>,
    last: Mutex<Option<StatusEvent>>,
}

impl StatusHub {
    pub fn new() -> StatusHub {
        StatusHub {
            sink: Mutex::new(None),
            last: Mutex::new(None),
        }
    }

    pub fn set_sink(&self, sink: Option<Arc<dyn StatusSink>>) {
        if let Ok(mut slot) = self.sink.lock() {
            *slot = sink;
        }
    }

    pub fn has_sink(&self) -> bool {
        self.sink.lock().map(|s| s.is_some()).unwrap_or(false)
    }

    pub fn emit(&self, event: StatusEvent) {
        if let Ok(mut last) = self.last.lock() {
            *last = Some(event.clone());
        }
        let sink = self.sink.lock().ok().and_then(|s| s.clone());
        if let Some(sink) = sink {
            sink.emit(&event);
        }
    }

    pub fn last(&self) -> Option<StatusEvent> {
        self.last.lock().ok().and_then(|s| s.clone())
    }
}

impl Default for StatusHub {
    fn default() -> Self {
        Self::new()
    }
}

/// The engine. One instance per client; owns the worker thread.
pub struct SyncEngine {
    meta: Arc<dyn MetaStore>,
    creds: Arc<dyn CredStore>,
    logger: Arc<dyn Logger>,
    blobs_dir: PathBuf,
    connectors: Mutex<HashMap<String, Arc<dyn Connector>>>,
    vaults: Mutex<HashMap<String, Arc<Vault>>>,
    status: Arc<StatusHub>,
    policy: SyncPolicy,
    tx: Sender<SyncRequest>,
    rx: Mutex<Option<Receiver<SyncRequest>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    stop: Arc<AtomicBool>,
    /// Serializes queue flushes: the worker and API callers may both trigger
    /// one, and a queue item must never be processed twice concurrently.
    flush_lock: Mutex<()>,
}

impl SyncEngine {
    pub fn new(
        meta: Arc<dyn MetaStore>,
        creds: Arc<dyn CredStore>,
        logger: Arc<dyn Logger>,
        blobs_dir: PathBuf,
        status: Arc<StatusHub>,
        policy: SyncPolicy,
    ) -> SyncEngine {
        let (tx, rx) = channel();
        SyncEngine {
            meta,
            creds,
            logger,
            blobs_dir,
            connectors: Mutex::new(HashMap::new()),
            vaults: Mutex::new(HashMap::new()),
            status,
            policy,
            tx,
            rx: Mutex::new(Some(rx)),
            worker: Mutex::new(None),
            stop: Arc::new(AtomicBool::new(false)),
            flush_lock: Mutex::new(()),
        }
    }

    pub fn status_hub(&self) -> Arc<StatusHub> {
        self.status.clone()
    }

    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    pub fn start(self: &Arc<Self>) {
        let Some(rx) = self.rx.lock().ok().and_then(|mut slot| slot.take()) else {
            return;
        };
        let weak: Weak<SyncEngine> = Arc::downgrade(self);
        let stop = self.stop.clone();
        let interval = self.policy.interval_ms;
        let handle = thread::spawn(move || loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let received = if interval == 0 {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(Duration::from_millis(interval))
            };
            match received {
                Ok(request) => {
                    if request.shutdown {
                        break;
                    }
                    if let Some(engine) = weak.upgrade() {
                        let _ = engine.handle_request(request);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(engine) = weak.upgrade() {
                        let _ = engine.periodic();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        });
        if let Ok(mut slot) = self.worker.lock() {
            *slot = Some(handle);
        }
    }

    pub fn kick(&self, provider_id: Option<&str>) -> Result<()> {
        self.tx
            .send(SyncRequest {
                provider_id: provider_id.map(str::to_string),
                restore_probe: false,
                shutdown: false,
            })
            .map_err(|_| KdError::internal("sync worker is not running"))
    }

    pub fn request_sync(&self, provider_id: &str, restore_probe: bool) -> Result<()> {
        self.tx
            .send(SyncRequest {
                provider_id: Some(provider_id.to_string()),
                restore_probe,
                shutdown: false,
            })
            .map_err(|_| KdError::internal("sync worker is not running"))
    }

    pub fn register_connector(&self, provider_id: &str, connector: Arc<dyn Connector>) {
        if let Ok(mut map) = self.connectors.lock() {
            map.insert(provider_id.to_string(), connector);
        }
    }

    pub fn unregister_connector(&self, provider_id: &str) {
        if let Ok(mut map) = self.connectors.lock() {
            map.remove(provider_id);
        }
    }

    pub fn register_vault(&self, provider_id: &str, vault: Arc<Vault>) {
        if let Ok(mut map) = self.vaults.lock() {
            map.insert(provider_id.to_string(), vault);
        }
    }

    pub fn unregister_vault(&self, provider_id: &str) {
        if let Ok(mut map) = self.vaults.lock() {
            map.remove(provider_id);
        }
    }

    pub fn vault(&self, provider_id: &str) -> Option<Arc<Vault>> {
        self.vaults
            .lock()
            .ok()
            .and_then(|m| m.get(provider_id).cloned())
    }

    /// Resolve a connector for a provider, building it from the secure store on
    /// first use after a restart.
    ///
    /// Google Drive tokens expire, so its expiry/refresh check runs *before*
    /// the cached-connector fast path: a long-running session must refresh, and
    /// a refreshed token requires a new connector instance. OneDrive and HUAWEI
    /// Drive also hold expiring OAuth tokens, but their silent refresh is part of
    /// the auth-renewal work (tech_design.md §5.3); until that lands an expired
    /// token surfaces as `KD_E_AUTH_REQUIRED` and the host re-runs sign-in.
    pub fn connector_for(&self, provider_id: &str) -> Result<Arc<dyn Connector>> {
        let provider = self.meta.get_provider(provider_id)?.ok_or_else(|| {
            KdError::not_found(format!("provider {provider_id} is not configured"))
        })?;
        let cached = self
            .connectors
            .lock()
            .ok()
            .and_then(|m| m.get(provider_id).cloned());

        if provider.kind != "google_drive" {
            if let Some(existing) = cached {
                return Ok(existing);
            }
        }

        let mut google_token_refreshed = false;
        let connector: Arc<dyn Connector> = match provider.kind.as_str() {
            "webdav" => {
                let cred_ref = provider
                    .cred_ref
                    .as_deref()
                    .ok_or_else(|| KdError::auth("WebDAV provider has no credential reference"))?;
                let cred: WebDavCredential =
                    load_json(&*self.creds, cred_ref)?.ok_or_else(|| {
                        KdError::auth("WebDAV credentials are missing from the secure store")
                    })?;
                Arc::new(WebDavConnector::new(
                    &cred.endpoint,
                    &cred.username,
                    &cred.password,
                )?)
            }
            "google_drive" => {
                let cred_ref = provider.cred_ref.as_deref().ok_or_else(|| {
                    KdError::auth("Google Drive provider has no credential reference")
                })?;
                let mut cred: OAuthCredential =
                    load_json(&*self.creds, cred_ref)?.ok_or_else(|| {
                        KdError::auth("Google Drive tokens are missing from the secure store")
                    })?;
                if cred
                    .expires_at
                    .map(|at| at <= now_ms() + 60_000)
                    .unwrap_or(false)
                {
                    if let Some(refresh) = cred.refresh_token.clone() {
                        let config = OAuthClientConfig {
                            authorize_endpoint: crate::connector::cloud::GOOGLE_AUTHORIZE
                                .to_string(),
                            token_endpoint: cred.token_endpoint.clone(),
                            client_id: cred.client_id.clone(),
                            scopes: cred.scope.clone(),
                            redirect_uri: crate::connector::cloud::DEFAULT_REDIRECT_URI.to_string(),
                        };
                        let refreshed = refresh_access_token(&config, &refresh)?;
                        let mut updated = refreshed;
                        if updated.refresh_token.is_none() {
                            updated.refresh_token = Some(refresh);
                        }
                        crate::cred::store_json(&*self.creds, cred_ref, &updated)?;
                        cred = updated;
                        google_token_refreshed = true;
                    }
                }
                if !google_token_refreshed {
                    if let Some(existing) = cached {
                        return Ok(existing);
                    }
                }
                Arc::new(GoogleDriveConnector::new(&cred.access_token)?)
            }
            "huawei_drive" => {
                let cred_ref = provider.cred_ref.as_deref().ok_or_else(|| {
                    KdError::auth("HUAWEI Drive provider has no credential reference")
                })?;
                let cred: OAuthCredential =
                    load_json(&*self.creds, cred_ref)?.ok_or_else(|| {
                        KdError::auth("HUAWEI Drive tokens are missing from the secure store")
                    })?;
                Arc::new(HuaweiDriveConnector::new(&cred.access_token)?)
            }
            "icloud" => Arc::new(ICloudConnector::new()),
            other => {
                let info = crate::connector::kind_info(other)
                    .ok_or_else(|| KdError::invalid(format!("unknown provider kind: {other}")))?;
                Arc::new(UnavailableConnector::new(info))
            }
        };

        self.register_connector(provider_id, connector.clone());
        Ok(connector)
    }

    fn handle_request(&self, request: SyncRequest) -> Result<()> {
        if request.restore_probe {
            if let Some(pid) = request.provider_id {
                return self.sync_pass(&pid, true);
            }
        }
        if let Some(pid) = request.provider_id {
            self.flush_all()?;
            return self.sync_pass(&pid, false);
        }
        self.flush_all()?;
        for provider in self.meta.list_providers()? {
            if provider.status == PROVIDER_CONNECTED {
                let _ = self.sync_pass(&provider.id, false);
            }
        }
        Ok(())
    }

    fn periodic(&self) -> Result<()> {
        self.flush_all()?;
        for provider in self.meta.list_providers()? {
            if provider.status == PROVIDER_CONNECTED {
                let _ = self.sync_pass(&provider.id, false);
            }
        }
        Ok(())
    }

    fn emit(&self, event: StatusEvent) {
        self.status.emit(event);
    }

    fn emit_error(&self, provider_id: &str, err: &KdError) {
        self.logger.log(
            Level::Error,
            "sync",
            &format!("provider={provider_id} error={} {}", err.code, err.message),
        );
        self.emit(
            StatusEvent::new(StatusKind::Error, provider_id, 0, 0)
                .with_error(err.code.as_i32(), err.message.clone()),
        );
    }

    /// Drain all due queue items once. Items stay queued on retryable failure.
    pub fn flush_all(&self) -> Result<()> {
        let _flush_guard = self
            .flush_lock
            .lock()
            .map_err(|_| KdError::internal("flush mutex poisoned"))?;
        let now = now_ms();
        let items = self.meta.due_queue(now, 100)?;
        if items.is_empty() {
            return Ok(());
        }
        let total = items.len() as u32;
        self.emit(StatusEvent::new(StatusKind::Syncing, "", total, total));
        let mut failed = 0u32;
        let mut first_error: Option<KdError> = None;

        for item in items {
            let provider_id = item.provider_id.clone();
            match self.flush_item(&item) {
                Ok(()) => {
                    let (pending, _) = self.meta.queue_stats()?;
                    self.emit(
                        StatusEvent::new(StatusKind::Progress, &provider_id, pending, total)
                            .with_message(format!("flushed {}", item.path)),
                    );
                }
                Err(err) => {
                    failed += 1;
                    if first_error.is_none() {
                        first_error = Some(err.clone());
                    }
                    let retryable = err.code.retryable();
                    let attempts = item.attempts + 1;
                    let next = if retryable {
                        Some(now_ms() + backoff_ms(attempts))
                    } else {
                        None
                    };
                    let stored_attempts = if retryable { attempts } else { 21 };
                    self.meta.fail_queue(
                        item.id,
                        stored_attempts,
                        next,
                        &format!("{} {}", err.code, err.message),
                    )?;
                    if err.code == KdCode::AuthRequired {
                        if let Some(mut provider) = self.meta.get_provider(&provider_id)? {
                            provider.status = PROVIDER_AUTH_REQUIRED.to_string();
                            provider.updated_at = now_ms();
                            self.meta.upsert_provider(&provider)?;
                        }
                        self.emit(
                            StatusEvent::new(StatusKind::AuthRequired, &provider_id, 0, total)
                                .with_error(err.code.as_i32(), err.message.clone()),
                        );
                    }
                }
            }
        }

        let (pending, _) = self.meta.queue_stats()?;
        match first_error {
            Some(err) if failed > 0 => {
                self.emit_error("", &err);
            }
            _ => {
                self.emit(
                    StatusEvent::new(StatusKind::Idle, "", pending, total)
                        .with_message("all queued writes flushed"),
                );
            }
        }
        Ok(())
    }

    fn flush_item(&self, item: &QueueItem) -> Result<()> {
        let provider = self
            .meta
            .get_provider(&item.provider_id)?
            .ok_or_else(|| KdError::not_found("provider removed"))?;
        let connector = self.connector_for(&item.provider_id)?;
        let record = self.meta.get_record(&item.provider_id, &item.path)?;

        match item.op.as_str() {
            OP_PUT => {
                let content_ref = item
                    .content_ref
                    .clone()
                    .or_else(|| record.as_ref().and_then(|r| r.content_ref.clone()))
                    .ok_or_else(|| KdError::storage("queue item has no content reference"))?;
                let plaintext = self.read_blob(&content_ref)?;
                let payload = self.seal_if_needed(&provider, &item.path, &plaintext)?;
                let expect = record.as_ref().and_then(|r| r.remote_marker.clone());
                let mut rec = record.unwrap_or_else(|| {
                    Record::new_local(
                        &item.provider_id,
                        &item.path,
                        &content_ref,
                        plaintext.len() as i64,
                    )
                });
                rec.content_ref = Some(content_ref);
                rec.size = plaintext.len() as i64;

                match connector.write(&item.path, &payload, expect.as_deref()) {
                    Ok(marker) => {
                        rec.state = STATE_CLEAN.to_string();
                        rec.remote_marker = marker.or(rec.remote_marker);
                        rec.last_sync_at = Some(now_ms());
                        self.meta.complete_and_upsert(item.id, &rec)?;
                        Ok(())
                    }
                    Err(err) if err.code == KdCode::Stale => {
                        self.resolve_stale(&provider, &*connector, &mut rec, &payload, item)?;
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            }
            OP_DELETE => {
                let expect = record.as_ref().and_then(|r| r.remote_marker.clone());
                connector.delete(&item.path, expect.as_deref())?;
                self.meta.complete_queue(item.id)?;
                if let Some(rec) = record {
                    if let Some(content_ref) = rec.content_ref {
                        let _ = std::fs::remove_file(self.blob_path(&content_ref));
                    }
                }
                self.meta.delete_record(&item.provider_id, &item.path)?;
                Ok(())
            }
            other => Err(KdError::internal(format!("unknown queue op: {other}"))),
        }
    }

    fn resolve_stale(
        &self,
        provider: &ProviderConfig,
        connector: &dyn Connector,
        rec: &mut Record,
        payload: &[u8],
        item: &QueueItem,
    ) -> Result<()> {
        let parent = rec.path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let page = connector.list(parent, None)?;
        let remote = page.entries.into_iter().find(|e| e.path == rec.path);

        let Some(remote) = remote else {
            // Remote disappeared: local write recreates it.
            let marker = connector.write(&rec.path, payload, None)?;
            rec.state = STATE_CLEAN.to_string();
            rec.remote_marker = marker;
            rec.last_sync_at = Some(now_ms());
            self.meta.complete_and_upsert(item.id, rec)?;
            return Ok(());
        };

        match Lww::decide(rec, &remote) {
            Winner::Local => {
                let marker = connector.write(&rec.path, payload, remote.marker.as_deref())?;
                rec.state = STATE_CLEAN.to_string();
                rec.remote_marker = marker.or(remote.marker);
                rec.last_sync_at = Some(now_ms());
                self.meta.complete_and_upsert(item.id, rec)?;
            }
            Winner::Remote => {
                let bytes = connector.read(&rec.path)?;
                let plaintext = self.open_if_needed(provider, &rec.path, &bytes)?;
                let content_ref = self.write_blob(&plaintext)?;
                rec.content_ref = Some(content_ref);
                rec.size = plaintext.len() as i64;
                rec.remote_marker = remote.marker;
                rec.remote_mtime = remote.mtime;
                rec.state = STATE_CONFLICT_RESOLVED.to_string();
                rec.last_sync_at = Some(now_ms());
                self.meta.complete_and_upsert(item.id, rec)?;
                let mut clean = rec.clone();
                clean.state = STATE_CLEAN.to_string();
                self.meta.upsert_record(&clean)?;
            }
        }
        Ok(())
    }

    /// Walk every folder below the provider root and return the file entries.
    /// WebDAV lists one folder per PROPFIND, so a flat listing would miss
    /// nested paths; this breadth-first walk keeps the sync pass complete.
    fn collect_remote_files(&self, connector: &dyn Connector) -> Result<Vec<RemoteEntry>> {
        let mut files = Vec::new();
        let mut stack = vec![String::new()];
        let mut visited: HashSet<String> = HashSet::new();
        while let Some(prefix) = stack.pop() {
            if !visited.insert(prefix.clone()) {
                continue;
            }
            let mut cursor: Option<String> = None;
            loop {
                let page = connector.list(&prefix, cursor.as_deref())?;
                for entry in page.entries {
                    // Remote names are untrusted. Drop anything that is not a
                    // clean relative path so a hostile href can never become a
                    // record, a queue item, or a write target.
                    let Ok(path) = normalize_path(&entry.path) else {
                        continue;
                    };
                    if entry.is_dir {
                        stack.push(path);
                    } else {
                        files.push(RemoteEntry { path, ..entry });
                    }
                }
                cursor = page.next;
                if cursor.is_none() {
                    break;
                }
            }
        }
        Ok(files)
    }

    /// One sync pass for one provider: list remote, download changes, apply LWW.
    ///
    /// Every pass ends with a terminal status event: `Idle` on success (emitted
    /// by the pass itself) or `Error`/`AuthRequired` here on failure. Without
    /// the failure event the retained event would stay `Syncing`, so a host
    /// reading it (see `kd_status_last`) would show progress that can never
    /// finish and lose the retry affordance (ui_design.md §4.6).
    pub fn sync_pass(&self, provider_id: &str, restore_probe: bool) -> Result<()> {
        match self.sync_pass_inner(provider_id, restore_probe) {
            Ok(()) => Ok(()),
            Err(err) => {
                let kind = if err.code == KdCode::AuthRequired {
                    StatusKind::AuthRequired
                } else {
                    StatusKind::Error
                };
                self.logger.log(
                    Level::Error,
                    "sync",
                    &format!("provider={provider_id} error={} {}", err.code, err.message),
                );
                self.emit(
                    StatusEvent::new(kind, provider_id, 0, 0)
                        .with_error(err.code.as_i32(), err.message.clone()),
                );
                Err(err)
            }
        }
    }

    fn sync_pass_inner(&self, provider_id: &str, restore_probe: bool) -> Result<()> {
        let provider = self
            .meta
            .get_provider(provider_id)?
            .ok_or_else(|| KdError::not_found("provider removed"))?;
        let connector = self.connector_for(provider_id)?;
        self.emit(StatusEvent::new(StatusKind::Syncing, provider_id, 0, 0));
        let entries = self.collect_remote_files(&*connector)?;
        let mut restore_count = 0u32;
        let mut total = 0u32;

        for entry in entries {
            total += 1;
            let local = self.meta.get_record(provider_id, &entry.path)?;
            match local {
                None => {
                    let mut rec = Record {
                        provider_id: provider_id.to_string(),
                        path: entry.path.clone(),
                        content_ref: None,
                        size: entry.size,
                        local_mtime: 0,
                        remote_marker: entry.marker.clone(),
                        remote_mtime: entry.mtime,
                        last_sync_at: None,
                        state: STATE_PENDING_DOWNLOAD.to_string(),
                        policy_version: POLICY_VERSION,
                    };
                    if restore_probe {
                        self.meta.upsert_record(&rec)?;
                        restore_count += 1;
                    } else {
                        match self.download_into_cache(&provider, &*connector, &entry, &mut rec) {
                            Ok(()) => self.meta.upsert_record(&rec)?,
                            Err(err) if err.code == KdCode::Vault => {
                                self.meta.upsert_record(&rec)?;
                                return Err(err);
                            }
                            Err(_) => self.meta.upsert_record(&rec)?,
                        }
                    }
                }
                Some(mut rec) => {
                    if rec.state == STATE_PENDING_DOWNLOAD || rec.is_clean() {
                        let changed = rec.remote_marker != entry.marker;
                        if rec.state == STATE_PENDING_DOWNLOAD || changed {
                            if restore_probe && rec.state == STATE_PENDING_DOWNLOAD {
                                restore_count += 1;
                                continue;
                            }
                            match self.download_into_cache(&provider, &*connector, &entry, &mut rec)
                            {
                                Ok(()) => self.meta.upsert_record(&rec)?,
                                Err(err) if err.code == KdCode::Vault => return Err(err),
                                Err(_) => self.meta.upsert_record(&rec)?,
                            }
                        }
                    } else if rec.is_local_dirty() && rec.remote_marker != entry.marker {
                        match Lww::decide(&rec, &entry) {
                            Winner::Remote => {
                                match self.download_into_cache(
                                    &provider,
                                    &*connector,
                                    &entry,
                                    &mut rec,
                                ) {
                                    Ok(()) => {
                                        rec.state = STATE_CONFLICT_RESOLVED.to_string();
                                        self.meta.upsert_record(&rec)?;
                                        rec.state = STATE_CLEAN.to_string();
                                        self.meta.upsert_record(&rec)?;
                                    }
                                    Err(err) if err.code == KdCode::Vault => return Err(err),
                                    Err(_) => {}
                                }
                            }
                            Winner::Local => {
                                // The queued write keeps local; flush handles it.
                            }
                        }
                    }
                }
            }
        }

        if restore_probe && restore_count > 0 {
            self.meta
                .set_meta("restore_available", &restore_count.to_string())?;
            self.emit(
                StatusEvent::new(StatusKind::Progress, provider_id, 0, restore_count)
                    .with_message(format!("Found your previous data ({restore_count} items)")),
            );
        } else if restore_probe {
            self.meta.set_meta("restore_available", "0")?;
        }

        let (pending, _) = self.meta.queue_stats()?;
        self.emit(
            StatusEvent::new(StatusKind::Idle, provider_id, pending, total)
                .with_message("all caught up"),
        );
        Ok(())
    }

    fn download_into_cache(
        &self,
        provider: &ProviderConfig,
        connector: &dyn Connector,
        entry: &RemoteEntry,
        rec: &mut Record,
    ) -> Result<()> {
        let bytes = connector.read(&entry.path)?;
        let plaintext = self.open_if_needed(provider, &entry.path, &bytes)?;
        let content_ref = self.write_blob(&plaintext)?;
        rec.content_ref = Some(content_ref);
        rec.size = plaintext.len() as i64;
        rec.remote_marker = entry.marker.clone();
        rec.remote_mtime = entry.mtime;
        rec.last_sync_at = Some(now_ms());
        rec.state = STATE_CLEAN.to_string();
        Ok(())
    }

    fn seal_if_needed(
        &self,
        provider: &ProviderConfig,
        path: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        if !provider.vault_enabled {
            return Ok(plaintext.to_vec());
        }
        let vault = self
            .vault(&provider.id)
            .ok_or_else(|| KdError::vault("privacy lock is enabled but the vault is locked"))?;
        vault.seal(path, plaintext)
    }

    fn open_if_needed(
        &self,
        provider: &ProviderConfig,
        path: &str,
        bytes: &[u8],
    ) -> Result<Vec<u8>> {
        if !provider.vault_enabled {
            return Ok(bytes.to_vec());
        }
        let vault = self
            .vault(&provider.id)
            .ok_or_else(|| KdError::vault("privacy lock is enabled but the vault is locked"))?;
        vault.open(path, bytes)
    }

    pub fn blob_path(&self, content_ref: &str) -> PathBuf {
        self.blobs_dir.join(content_ref)
    }

    pub fn read_blob(&self, content_ref: &str) -> Result<Vec<u8>> {
        let path = self.blob_path(content_ref);
        std::fs::read(&path).map_err(|_| KdError::storage(format!("blob {content_ref} is missing")))
    }

    pub fn write_blob(&self, bytes: &[u8]) -> Result<String> {
        let digest = Sha256::digest(bytes);
        let content_ref = format!("{:x}", digest);
        let final_path = self.blob_path(&content_ref);
        if final_path.exists() {
            return Ok(content_ref);
        }
        std::fs::create_dir_all(&self.blobs_dir)?;
        let tmp = self
            .blobs_dir
            .join(format!(".{}.{}.tmp", content_ref, uuid::Uuid::new_v4()));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &final_path)?;
        Ok(content_ref)
    }

    /// Stop the worker and wait for it to exit. Idempotent: the client calls
    /// this on close so the SQLite handle is released before `free` returns,
    /// even when the worker currently holds a temporary strong reference.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.send(SyncRequest {
            provider_id: None,
            restore_probe: false,
            shutdown: true,
        });
        let handle = self.worker.lock().ok().and_then(|mut slot| slot.take());
        if let Some(handle) = handle {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
    }

    pub fn queue_stats(&self) -> Result<(u32, Option<i64>)> {
        self.meta.queue_stats()
    }
}

impl Drop for SyncEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Status sink for tests and language wrappers.
pub struct CollectingSink {
    events: Mutex<Vec<StatusEvent>>,
}

impl CollectingSink {
    pub fn new() -> CollectingSink {
        CollectingSink {
            events: Mutex::new(Vec::new()),
        }
    }

    pub fn events(&self) -> Vec<StatusEvent> {
        self.events.lock().map(|e| e.clone()).unwrap_or_default()
    }
}

impl Default for CollectingSink {
    fn default() -> Self {
        Self::new()
    }
}

impl StatusSink for CollectingSink {
    fn emit(&self, event: &StatusEvent) {
        if let Ok(mut events) = self.events.lock() {
            events.push(event.clone());
        }
    }
}
