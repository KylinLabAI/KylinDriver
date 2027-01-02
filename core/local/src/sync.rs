//! Sync engine: durable queue flush, periodic sync pass, LWW conflict handling.
//!
//! Runs on one dedicated worker thread; no async runtime (tech_design.md §3.3/§4).

#[cfg(feature = "native")]
use crate::connector::cloud::GoogleDriveConnector;
#[cfg(feature = "native")]
use crate::connector::huawei::HuaweiDriveConnector;
#[cfg(feature = "native")]
use crate::connector::icloud::ICloudConnector;
#[cfg(feature = "native")]
use crate::connector::webdav::WebDavConnector;
use crate::connector::{Connector, UnavailableConnector};
use crate::content::BlobStore;
use crate::cred::CredStore;
#[cfg(feature = "native")]
use crate::cred::{load_json, OAuthCredential, WebDavCredential};
use crate::error::{KdCode, KdError, Result};
use crate::logger::{Level, Logger};
use crate::meta::MetaStore;
use crate::model::*;
#[cfg(feature = "native")]
use crate::oauth::{
    refresh_access_token, OAuthClientConfig, DEFAULT_REDIRECT_URI, GOOGLE_AUTHORIZE,
};
use crate::vault::Vault;
#[cfg(feature = "native")]
use std::collections::VecDeque;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "native")]
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
#[cfg(feature = "native")]
use std::sync::Weak;
use std::sync::{Arc, Mutex};
#[cfg(feature = "native")]
use std::thread::{self, JoinHandle};
#[cfg(feature = "native")]
use std::time::{Duration, Instant};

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

#[cfg(feature = "native")]
#[derive(Debug, Clone)]
struct SyncRequest {
    provider_id: Option<String>,
    restore_probe: bool,
    /// Explicit host sync request (reconnect signal): release the provider's
    /// queued writes from their retry backoff and flush immediately.
    force_flush: bool,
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

/// The engine. One instance per client; owns a worker thread on the native build
/// and is host-driven on the web build (the host calls `request_sync`).
pub struct SyncEngine {
    meta: Arc<dyn MetaStore>,
    // The connector builder reads creds on native; the web build has no connector
    // transport yet, so this is retained but never read there.
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    creds: Arc<dyn CredStore>,
    logger: Arc<dyn Logger>,
    blobs: Arc<dyn BlobStore>,
    connectors: Mutex<HashMap<String, Arc<dyn Connector>>>,
    vaults: Mutex<HashMap<String, Arc<Vault>>>,
    status: Arc<StatusHub>,
    // Drives the native worker's timer; unused in the host-driven web build.
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    policy: SyncPolicy,
    #[cfg(feature = "native")]
    tx: Sender<SyncRequest>,
    #[cfg(feature = "native")]
    rx: Mutex<Option<Receiver<SyncRequest>>>,
    #[cfg(feature = "native")]
    worker: Mutex<Option<JoinHandle<()>>>,
    #[cfg(feature = "native")]
    stop: Arc<AtomicBool>,
    /// Serializes queue flushes: the worker and API callers may both trigger
    /// one, and a queue item must never be processed twice concurrently.
    flush_lock: Mutex<()>,
    /// Web build only: rejects a status callback that re-enters `request_sync`
    /// for the whole pass (the flush leg holds `flush_lock`, the remote leg does
    /// not, so a flag spanning both is the only complete guard).
    #[cfg(not(feature = "native"))]
    in_sync: AtomicBool,
}

impl SyncEngine {
    pub fn new(
        meta: Arc<dyn MetaStore>,
        creds: Arc<dyn CredStore>,
        logger: Arc<dyn Logger>,
        blobs: Arc<dyn BlobStore>,
        status: Arc<StatusHub>,
        policy: SyncPolicy,
    ) -> SyncEngine {
        #[cfg(feature = "native")]
        let (tx, rx) = channel();
        SyncEngine {
            meta,
            creds,
            logger,
            blobs,
            connectors: Mutex::new(HashMap::new()),
            vaults: Mutex::new(HashMap::new()),
            status,
            policy,
            #[cfg(feature = "native")]
            tx,
            #[cfg(feature = "native")]
            rx: Mutex::new(Some(rx)),
            #[cfg(feature = "native")]
            worker: Mutex::new(None),
            #[cfg(feature = "native")]
            stop: Arc::new(AtomicBool::new(false)),
            flush_lock: Mutex::new(()),
            #[cfg(not(feature = "native"))]
            in_sync: AtomicBool::new(false),
        }
    }

    pub fn status_hub(&self) -> Arc<StatusHub> {
        self.status.clone()
    }

    /// Native build: spawn the dedicated worker that drains the queue on a
    /// timer and reacts to kicks.
    #[cfg(feature = "native")]
    pub fn start(self: &Arc<Self>) {
        let Some(rx) = self.rx.lock().ok().and_then(|mut slot| slot.take()) else {
            return;
        };
        let weak: Weak<SyncEngine> = Arc::downgrade(self);
        let stop = self.stop.clone();
        let interval = self.policy.interval_ms;
        let handle = thread::spawn(move || {
            let periodic_delay = if interval == 0 {
                None
            } else {
                Some(Duration::from_millis(interval))
            };
            let mut next_periodic = periodic_delay.map(|delay| Instant::now() + delay);
            let mut pending: VecDeque<SyncRequest> = VecDeque::new();
            loop {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if pending.is_empty() {
                    let retry_delay = weak
                        .upgrade()
                        .and_then(|engine| engine.next_retry_delay(periodic_delay.is_some()));
                    let wait = match (next_periodic, retry_delay) {
                        (Some(periodic), Some(retry)) => Some(
                            periodic
                                .saturating_duration_since(Instant::now())
                                .min(retry),
                        ),
                        (Some(periodic), None) => {
                            Some(periodic.saturating_duration_since(Instant::now()))
                        }
                        (None, Some(retry)) => Some(retry),
                        (None, None) => None,
                    };
                    let received = match wait {
                        Some(wait) => rx.recv_timeout(wait),
                        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    };
                    match received {
                        Ok(request) => {
                            pending.push_back(request);
                            while let Ok(more) = rx.try_recv() {
                                pending.push_back(more);
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            let periodic_due = next_periodic
                                .map(|at| Instant::now() >= at)
                                .unwrap_or(false);
                            if periodic_due {
                                if let Some(delay) = periodic_delay {
                                    next_periodic = Some(Instant::now() + delay);
                                }
                                if let Some(engine) = weak.upgrade() {
                                    let _ = engine.periodic();
                                }
                            } else if let Some(engine) = weak.upgrade() {
                                engine.log_retry_wake();
                                let _ = engine.flush_all();
                            }
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                // Requests stay serialized, but an explicit reconnect force-flush
                // must not sit behind queued non-forced passes that skip its row.
                // A shutdown keeps its FIFO position so an earlier queued sync is
                // still handled before teardown.
                let cutoff = pending
                    .iter()
                    .position(|r| r.shutdown)
                    .unwrap_or(pending.len());
                if cutoff == 0 {
                    break;
                }
                let request = pending
                    .iter()
                    .take(cutoff)
                    .position(|r| r.force_flush)
                    .and_then(|pos| pending.remove(pos))
                    .unwrap_or_else(|| pending.pop_front().expect("pending is non-empty"));
                if let Some(engine) = weak.upgrade() {
                    let _ = engine.handle_request(request);
                }
                if let Some(delay) = periodic_delay {
                    next_periodic = Some(Instant::now() + delay);
                }
            }
        });
        if let Ok(mut slot) = self.worker.lock() {
            *slot = Some(handle);
        }
    }

    /// Web build: there is no background thread, so syncing is host-driven —
    /// the host calls `sync`. Starting is a no-op.
    #[cfg(not(feature = "native"))]
    pub fn start(self: &Arc<Self>) {}

    #[cfg(feature = "native")]
    pub fn kick(&self, provider_id: Option<&str>) -> Result<()> {
        self.tx
            .send(SyncRequest {
                provider_id: provider_id.map(str::to_string),
                restore_probe: false,
                force_flush: false,
                shutdown: false,
            })
            .map_err(|_| KdError::internal("sync worker is not running"))
    }

    /// Web build: the write is already durable in the in-memory store, and the
    /// remote flush is host-driven (`request_sync`), so a kick is a no-op.
    #[cfg(not(feature = "native"))]
    pub fn kick(&self, _provider_id: Option<&str>) -> Result<()> {
        Ok(())
    }

    #[cfg(feature = "native")]
    pub fn request_sync(&self, provider_id: &str, restore_probe: bool) -> Result<()> {
        // Release restored/armed rows before waking the worker so a reconnect
        // sync is not stuck behind a future retry timestamp (or a dead-letter
        // row parked by a pre-connect retry without credentials), and surface
        // store errors synchronously to the host.
        let revived = self.meta.clear_queue_backoff(provider_id)?;
        if revived > 0 {
            self.logger.log(
                Level::Info,
                "sync",
                &format!(
                    "provider={provider_id} reconnect sync revived {revived} parked queue row(s)"
                ),
            );
        }
        self.tx
            .send(SyncRequest {
                provider_id: Some(provider_id.to_string()),
                restore_probe,
                force_flush: true,
                shutdown: false,
            })
            .map_err(|_| KdError::internal("sync worker is not running"))
    }

    /// Web build: run one inline flush + remote pass on the calling thread (no
    /// worker). This mirrors the native worker's `handle_request`, which also does
    /// both a queue drain and a `sync_pass`. Every provider resolves to a
    /// typed-unavailable connector until the host transport (step 2) is wired, so
    /// the pass always ends on a terminal status event and, when it must reach the
    /// server, surfaces `KD_E_PROVIDER_UNAVAILABLE` rather than fabricating success.
    #[cfg(not(feature = "native"))]
    pub fn request_sync(&self, provider_id: &str, restore_probe: bool) -> Result<()> {
        // `emit` runs the JS status callback synchronously, so a callback that
        // re-enters `sync()` must not recurse through this pass — the remote-leg
        // `sync_pass` emits fire with `flush_lock` free, so only a flag spanning
        // the whole pass can reject the re-entry typed instead of overflowing the
        // wasm stack.
        if self.in_sync.swap(true, Ordering::AcqRel) {
            return Err(KdError::internal("a sync pass is already running"));
        }
        struct PassGuard<'a>(&'a AtomicBool);
        impl Drop for PassGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _guard = PassGuard(&self.in_sync);
        self.logger.log(
            Level::Info,
            "sync",
            &format!(
                "provider={provider_id} reconnect sync force-flush restore_probe={restore_probe}"
            ),
        );
        let revived = self.meta.clear_queue_backoff(provider_id)?;
        if revived > 0 {
            self.logger.log(
                Level::Info,
                "sync",
                &format!(
                    "provider={provider_id} reconnect sync revived {revived} parked queue row(s)"
                ),
            );
        }
        self.flush_all()?;
        self.sync_pass(provider_id, restore_probe)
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
    #[cfg(feature = "native")]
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
                            authorize_endpoint: GOOGLE_AUTHORIZE.to_string(),
                            token_endpoint: cred.token_endpoint.clone(),
                            client_id: cred.client_id.clone(),
                            scopes: cred.scope.clone(),
                            redirect_uri: DEFAULT_REDIRECT_URI.to_string(),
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

    /// The connector usable for remote work right now, or `None`.
    ///
    /// The web build only has connectors the host registered (it has no
    /// transport of its own); the native build keeps its lazily-resolved
    /// behaviour, so callers see no change there.
    pub fn active_connector(&self, provider_id: &str) -> Option<Arc<dyn Connector>> {
        #[cfg(not(feature = "native"))]
        {
            self.connectors
                .lock()
                .ok()
                .and_then(|m| m.get(provider_id).cloned())
        }
        #[cfg(feature = "native")]
        {
            self.connector_for(provider_id).ok()
        }
    }

    /// Web build: there is no built-in transport, so a kind that the host has
    /// not registered resolves to a typed-unavailable connector. The local-first
    /// pipeline — put/get/list/delete, the durable queue, LWW, and the privacy
    /// lock — still runs for real against the in-memory backends; only remote
    /// work reports `KD_E_PROVIDER_UNAVAILABLE`.
    #[cfg(not(feature = "native"))]
    pub fn connector_for(&self, provider_id: &str) -> Result<Arc<dyn Connector>> {
        let provider = self.meta.get_provider(provider_id)?.ok_or_else(|| {
            KdError::not_found(format!("provider {provider_id} is not configured"))
        })?;
        if let Some(cached) = self
            .connectors
            .lock()
            .ok()
            .and_then(|m| m.get(provider_id).cloned())
        {
            return Ok(cached);
        }
        let info = crate::connector::kind_info(&provider.kind)
            .ok_or_else(|| KdError::invalid(format!("unknown provider kind: {}", provider.kind)))?;
        // Deliberately NOT registered: the registry holds real transports only,
        // so `active_connector` cannot mistake this typed-unavailable stub for a
        // usable one (which would make `list` throw after an earlier remote call).
        Ok(Arc::new(UnavailableConnector::new(info)))
    }

    /// Delay until the earliest queued retry time, or `None` when automatic
    /// retries are disabled (`interval_ms == 0`) or no row is waiting on a timer.
    #[cfg(feature = "native")]
    fn next_retry_delay(&self, schedule_retries: bool) -> Option<Duration> {
        if !schedule_retries {
            return None;
        }
        let earliest = self.meta.earliest_retry_at().ok().flatten()?;
        let wait_ms = earliest.saturating_sub(now_ms()).max(0) as u64;
        Some(Duration::from_millis(wait_ms))
    }

    #[cfg(feature = "native")]
    fn log_retry_wake(&self) {
        self.logger.log(
            Level::Info,
            "sync",
            "retry wake: flushing queued writes whose retry time is due",
        );
    }

    #[cfg(feature = "native")]
    fn handle_request(&self, request: SyncRequest) -> Result<()> {
        if let Some(pid) = request.provider_id {
            if request.force_flush {
                self.logger.log(
                    Level::Info,
                    "sync",
                    &format!(
                        "provider={pid} reconnect sync force-flush restore_probe={}",
                        request.restore_probe
                    ),
                );
            }
            self.flush_all()?;
            return self.sync_pass(&pid, request.restore_probe);
        }
        self.flush_all()?;
        for provider in self.meta.list_providers()? {
            if provider.status == PROVIDER_CONNECTED {
                let _ = self.sync_pass(&provider.id, false);
            }
        }
        Ok(())
    }

    #[cfg(feature = "native")]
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
        // Web: `emit` runs a JS status callback synchronously, so a callback that
        // re-enters `sync()` would deadlock this non-reentrant mutex (a wasm trap,
        // not a catchable error). Try-lock and surface a typed internal error
        // instead. Native keeps the blocking lock — its worker never re-enters.
        #[cfg(not(feature = "native"))]
        let _flush_guard = self
            .flush_lock
            .try_lock()
            .map_err(|_| KdError::internal("a sync pass is already running"))?;
        #[cfg(feature = "native")]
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
                    let exhausted = retryable && attempts > 20;
                    let next = if retryable && !exhausted {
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
                    if stored_attempts <= 20 {
                        self.logger.log(
                            Level::Debug,
                            "sync",
                            &format!(
                                "provider={provider_id} queued write retry scheduled: attempt={stored_attempts} max_attempts=20 delay_ms={}",
                                next.map(|at| (at - now_ms()).max(0)).unwrap_or(0)
                            ),
                        );
                    } else if exhausted {
                        self.logger.log(
                            Level::Warn,
                            "sync",
                            &format!(
                                "provider={provider_id} queued write parked after retry cap exhausted: attempt={stored_attempts} max_attempts=20 error={} {}",
                                err.code, err.message
                            ),
                        );
                    } else {
                        self.logger.log(
                            Level::Warn,
                            "sync",
                            &format!(
                                "provider={provider_id} queued write parked after non-retryable error: attempt={stored_attempts} error={} {}",
                                err.code, err.message
                            ),
                        );
                    }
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
                        let _ = self.remove_blob(&content_ref);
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
                                // The remote marker wins, so this record's queued
                                // local writes are losers: drop the rows before any
                                // flush re-uploads them (flush_item's conditional
                                // write would succeed — the adopted record already
                                // carries the remote marker), then adopt the remote
                                // content.
                                for content_ref in
                                    self.meta.drop_pending_writes(&rec.provider_id, &rec.path)?
                                {
                                    let _ = self.remove_blob(&content_ref);
                                }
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

    pub fn read_blob(&self, content_ref: &str) -> Result<Vec<u8>> {
        self.blobs.read(content_ref)
    }

    pub fn write_blob(&self, bytes: &[u8]) -> Result<String> {
        self.blobs.write(bytes)
    }

    pub fn blob_exists(&self, content_ref: &str) -> bool {
        self.blobs.exists(content_ref)
    }

    pub fn remove_blob(&self, content_ref: &str) -> Result<()> {
        self.blobs.remove(content_ref)
    }

    /// Native: stop the worker and wait for it to exit. Idempotent: the client
    /// calls this on close so the SQLite handle is released before `free` returns,
    /// even when the worker currently holds a temporary strong reference.
    #[cfg(feature = "native")]
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.send(SyncRequest {
            provider_id: None,
            restore_probe: false,
            force_flush: false,
            shutdown: true,
        });
        let handle = self.worker.lock().ok().and_then(|mut slot| slot.take());
        if let Some(handle) = handle {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
    }

    /// Web build: no worker thread to join.
    #[cfg(not(feature = "native"))]
    pub fn shutdown(&self) {}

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
