//! Thin JavaScript (WASM) binding over the KylinDriver core.
//!
//! This is NOT a `kd_*` C-ABI wrapper: it compiles the core itself to
//! `wasm32-unknown-unknown` and exposes a small object API. The core runs its
//! full local-first pipeline (put/get/list/delete, the durable queue, LWW, and the
//! zero-knowledge privacy lock); metadata and content live in memory unless the
//! host passes persistent stores to `withStorage()`. Remote I/O is host-supplied:
//! `attach_transport()` registers a synchronous connector object for a WebDAV or
//! cloud provider, so reads, writes and sync flushes reach the host's store.
//! Cloud kinds additionally take a PKCE sign-in through `oauth_start()` /
//! `oauth_complete()`, which posts to the token endpoint through the synchronous
//! host HTTP object supplied to `withStorageAndOAuth()`. Without a transport every
//! connector still resolves to the typed-unavailable seam
//! (`KD_E_PROVIDER_UNAVAILABLE`). See `docs/engineering/js-lite-wasm-port.md`.
//!
//! Structured returns are native JS objects (parsed from JSON on the seam); the
//! `§4.1` chooser and `§4.6` status-card copy lives in `ui/` and is byte-identical
//! to the other wrappers.

mod host_connector;
mod host_http;
mod host_storage;

use host_connector::HostConnector;
use host_http::HostHttpTransport;
use host_storage::{HostBlobAdapter, HostKvAdapter};
use std::collections::HashMap;
use kylindriver::api::{ClientConfig, ConnectRequest, StorageClient, SyncOptions};
use kylindriver::error::KdError;
use kylindriver::model::StatusEvent;
use kylindriver::sync::StatusSink;
use serde_json::json;
use std::sync::Arc;
use wasm_bindgen::prelude::*;

/// Convert a core typed error into a JS `Error` that carries the stable ABI
/// `code` (so `KD_E_PROVIDER_UNAVAILABLE`, `KD_E_AUTH_REQUIRED`, … survive the
/// seam) with the symbol name in the message.
fn to_js(err: KdError) -> JsValue {
    let message = format!("[{}] {}", err.code, err.message);
    let error: JsValue = js_sys::Error::new(&message).into();
    let _ = js_sys::Reflect::set(
        &error,
        &JsValue::from_str("code"),
        &JsValue::from_f64(err.code.as_i32() as f64),
    );
    error
}

/// Parse a `serde_json` value into a native JS object for the return seam.
fn to_js_value(value: serde_json::Value) -> JsValue {
    js_sys::JSON::parse(&value.to_string()).unwrap_or(JsValue::NULL)
}

/// Serialize the credential for the host connector seam.
fn credential_to_js(
    credential: &kylindriver::cred::OAuthCredential,
) -> Result<JsValue, JsValue> {
    serde_json::to_value(credential)
        .map(to_js_value)
        .map_err(|err| to_js(KdError::internal(err.to_string())))
}

/// Read a `{ kind: string }` map nested under `key` in the OAuth settings object
/// passed to `withStorageAndOAuth()`. Missing, `null` or malformed input yields
/// an empty map, which `oauth_start` then reports as the ordinary "not
/// configured" error (for client ids) or falls back to the loopback default
/// (for redirect URIs).
fn map_from_js(value: &JsValue, key: &str) -> HashMap<String, String> {
    if value.is_null() || value.is_undefined() {
        return HashMap::new();
    }
    let nested = js_sys::Reflect::get(value, &JsValue::from_str(key)).unwrap_or(JsValue::NULL);
    if nested.is_null() || nested.is_undefined() {
        return HashMap::new();
    }
    js_sys::JSON::stringify(&nested)
        .ok()
        .and_then(|json| json.as_string())
        .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
        .unwrap_or_default()
}

/// The `§4.6` card shape the core's event maps onto: a numeric `kind`
/// (Idle 0 / Syncing 1 / Progress 2 / Error 3 / AuthRequired 4) and a numeric
/// `errorCode` matching the C ABI table.
fn status_json(event: &StatusEvent) -> serde_json::Value {
    json!({
        "kind": event.kind as i32,
        "providerId": event.provider_id,
        "pending": event.pending,
        "total": event.total,
        "errorCode": event.error_code,
        "message": event.message,
    })
}

/// Status sink that forwards each retained event to a JS callback as an object.
///
/// `js_sys::Function` is neither `Send` nor `Sync`, but the wasm32 target is
/// single-threaded and the core emits only on the JS thread that drives it, so the
/// unsafe impls below are sound for this build (the native core never uses this
/// sink). Keeping the guard here means the web API can subscribe just like the
/// native `kd_status_subscribe`.
struct JsStatusSink {
    cb: js_sys::Function,
}

// SAFETY: see the type comment — single-threaded wasm, emit fires only on the
// JS thread that called into the client.
unsafe impl Send for JsStatusSink {}
// SAFETY: as above.
unsafe impl Sync for JsStatusSink {}

impl StatusSink for JsStatusSink {
    fn emit(&self, event: &StatusEvent) {
        let value = to_js_value(status_json(event));
        let _ = self.cb.call1(&JsValue::NULL, &value);
    }
}

/// A client instance: owns the in-memory core pipeline for one browser session.
#[wasm_bindgen]
pub struct KdClient {
    inner: Arc<StorageClient>,
}

#[wasm_bindgen]
impl KdClient {
    /// Build a client whose metadata and content live in process memory.
    ///
    /// Use `withStorage()` when the session must survive a reload.
    #[wasm_bindgen(constructor)]
    pub fn new() -> Result<KdClient, JsValue> {
        let config = ClientConfig::new("");
        let inner = StorageClient::new(config).map_err(to_js)?;
        Ok(KdClient { inner })
    }

    /// Build a client over host-supplied persistent backends (plan §9.2 R-02).
    ///
    /// Both objects must answer synchronously — see `src/host_storage.rs` for the
    /// contracts. The host picks the persistence: an IndexedDB/localStorage-backed
    /// metadata map and OPFS content files (via a worker's sync access handle) are
    /// the intended pair. Without this constructor everything stays in memory.
    #[wasm_bindgen(js_name = withStorage)]
    pub fn with_storage(kv: JsValue, blobs: JsValue) -> Result<KdClient, JsValue> {
        let mut config = ClientConfig::new("");
        config.host_kv = Some(Arc::new(HostKvAdapter::new(kv)));
        config.blob_store = Some(Arc::new(HostBlobAdapter::new(blobs)));
        let inner = StorageClient::new(config).map_err(to_js)?;
        Ok(KdClient { inner })
    }

    /// Like `withStorage()`, plus the synchronous host HTTP transport and the
    /// OAuth settings the cloud providers need (plan §9.1 R-03).
    ///
    /// `http` is the object documented in `src/host_http.rs`, or `null`/`undefined`
    /// to keep the typed-unavailable boundary. `oauth` is
    /// `{ clientIds: { google_drive: "…", onedrive: "…" }, redirectUris: { … } }`;
    /// a browser must register a public or custom-scheme redirect URI because it
    /// cannot receive the native loopback callback.
    #[wasm_bindgen(js_name = withStorageAndOAuth)]
    pub fn with_storage_and_oauth(
        kv: JsValue,
        blobs: JsValue,
        http: JsValue,
        oauth: JsValue,
    ) -> Result<KdClient, JsValue> {
        let mut config = ClientConfig::new("");
        config.host_kv = Some(Arc::new(HostKvAdapter::new(kv)));
        config.blob_store = Some(Arc::new(HostBlobAdapter::new(blobs)));
        if !http.is_null() && !http.is_undefined() {
            config.host_http = Some(Arc::new(HostHttpTransport::new(http)));
        }
        config.oauth_client_ids = map_from_js(&oauth, "clientIds");
        config.oauth_redirect_uris = map_from_js(&oauth, "redirectUris");
        let inner = StorageClient::new(config).map_err(to_js)?;
        Ok(KdClient { inner })
    }

    /// The compiled-in provider registry, for the `§4.1` chooser. `available` here
    /// means "connectable in THIS web build": WebDAV plus the PKCE cloud kinds,
    /// which connect local-first and reach the host's store through
    /// `attach_transport()` once the OAuth sign-in succeeds. iCloud stays
    /// unavailable on the web.
    pub fn providers(&self) -> JsValue {
        let rows: Vec<serde_json::Value> = kylindriver::KINDS
            .iter()
            .map(|k| {
                json!({
                    "kind": k.kind,
                    "label": k.label,
                    "displayName": k.display_name,
                    "authKind": k.auth_kind,
                    "available": k.available,
                    "detail": k.detail,
                })
            })
            .collect();
        to_js_value(json!(rows))
    }

    /// Runtime availability for one kind, honest for the web build (see
    /// [`KdClient::providers`]).
    pub fn probe(&self, kind: &str) -> Result<JsValue, JsValue> {
        let info = self.inner.probe(kind).map_err(to_js)?;
        Ok(to_js_value(json!({
            "kind": info.kind,
            "label": info.label,
            "available": info.available,
            "detail": info.detail,
        })))
    }

    /// Generic connect for a chooser pick. In the web build `webdav` and the
    /// PKCE cloud kinds persist a provider row (local-first, no live
    /// verification); iCloud reports the honest typed-unavailable boundary.
    pub fn connect(
        &self,
        kind: &str,
        label: Option<String>,
        endpoint: Option<String>,
        username: Option<String>,
        password: Option<String>,
    ) -> Result<String, JsValue> {
        let request = ConnectRequest {
            kind: kind.to_string(),
            label,
            endpoint,
            username,
            password,
        };
        self.inner.connect(request).map_err(to_js)
    }

    /// Convenience wrapper for the WebDAV chooser row.
    pub fn connect_webdav(
        &self,
        endpoint: &str,
        username: &str,
        password: &str,
        label: Option<String>,
    ) -> Result<String, JsValue> {
        self.connect("webdav", label, Some(endpoint.into()), Some(username.into()), Some(password.into()))
    }

    /// Attach a synchronous host transport to a connected provider — WebDAV or
    /// one of the PKCE cloud kinds (Google Drive, OneDrive, HUAWEI Drive).
    ///
    /// The kernel is blocking by design, so the transport object's methods must
    /// answer synchronously — in a browser that means running the SDK inside a
    /// worker (where synchronous XHR is permitted) or bridging to one. See
    /// `src/host_connector.rs` for the object contract. Without this call the
    /// provider keeps the typed-unavailable connector seam.
    pub fn attach_transport(&self, provider_id: &str, transport: JsValue) -> Result<(), JsValue> {
        let provider = self
            .inner
            .meta()
            .get_provider(provider_id)
            .map_err(to_js)?
            .ok_or_else(|| {
                to_js(KdError::not_found(format!(
                    "provider {provider_id} is not configured"
                )))
            })?;
        let kind = provider.kind.as_str();
        if !matches!(kind, "webdav" | "google_drive" | "onedrive" | "huawei_drive") {
            return Err(to_js(KdError::unsupported(format!(
                "`{kind}` has no host transport seam"
            ))));
        }
        let info = self
            .inner
            .kind_info(kind)
            .ok_or_else(|| to_js(KdError::internal(format!("{kind} missing from the registry"))))?;
        self.inner
            .sync_engine()
            .register_connector(provider_id, Arc::new(HostConnector::new(info, transport)));
        Ok(())
    }

    /// Start a PKCE sign-in and return the URL to open (plan §9.1 R-03).
    ///
    /// The URL carries the S256 challenge and an unguessable `state`; keep it
    /// with the pending flow, then call `oauth_complete()` with the redirect URL
    /// the provider sent back. The client id comes from the `clientIds` object
    /// passed to `withStorageAndOAuth()`.
    pub fn oauth_start(&self, kind: &str) -> Result<String, JsValue> {
        self.inner.oauth_start(kind).map_err(to_js)
    }

    /// Finish a PKCE sign-in from the provider's redirect URL. The tokens are
    /// persisted, so a later `connect()` attaches them to the provider row; a
    /// `state` mismatch is an auth error.
    pub fn oauth_complete(&self, redirect_url: &str) -> Result<(), JsValue> {
        self.inner.oauth_complete(redirect_url).map_err(to_js)
    }

    /// The OAuth credential attached to a connected cloud provider. The host's
    /// connector reads `access_token` here to authenticate its REST calls.
    pub fn oauth_credential(&self, provider_id: &str) -> Result<JsValue, JsValue> {
        let credential = self
            .inner
            .provider_credential(provider_id)
            .map_err(to_js)?;
        credential_to_js(&credential)
    }

    /// Refresh a connected cloud provider's access token through the same host
    /// transport used for sign-in, returning the new credential. Call this when
    /// `expires_at` has passed.
    pub fn oauth_refresh(&self, provider_id: &str) -> Result<JsValue, JsValue> {
        let credential = self
            .inner
            .refresh_provider_credential(provider_id)
            .map_err(to_js)?;
        credential_to_js(&credential)
    }

    /// Store bytes at `uri`. Real in the web build: the content is written to the
    /// content store (host-backed with `withStorage()`) and a durable queue item
    /// is enqueued.
    pub fn put(&self, provider_id: &str, uri: &str, data: &[u8]) -> Result<(), JsValue> {
        self.inner.put(provider_id, uri, data).map_err(to_js)
    }

    /// Read bytes at `uri`. A prior `put` (or a cached download) is served from
    /// the content store; a not-yet-cached read goes through the attached host
    /// transport, or surfaces the typed-unavailable boundary when none is attached.
    pub fn get(&self, provider_id: &str, uri: &str) -> Result<Vec<u8>, JsValue> {
        self.inner.get(provider_id, uri).map_err(to_js)
    }

    /// The providers already configured in the metadata store. With `withStorage()`
    /// these survive a reload, so the app rediscovers them instead of re-connecting.
    pub fn configured_providers(&self) -> Result<JsValue, JsValue> {
        let providers = self.inner.meta().list_providers().map_err(to_js)?;
        let json = serde_json::to_value(providers)
            .map_err(|err| to_js(KdError::internal(err.to_string())))?;
        Ok(to_js_value(json))
    }

    /// List the provider's records, merging the host transport's remote entries
    /// when one is attached (local view otherwise). Returns
    /// `{ items: [...], next: null }`.
    pub fn list(&self, provider_id: &str, prefix: &str) -> Result<JsValue, JsValue> {
        let page = self.inner.list(provider_id, prefix).map_err(to_js)?;
        Ok(to_js_value(json!({
            "items": page
                .items
                .iter()
                .map(|i| json!({
                    "path": i.path,
                    "size": i.size,
                    "state": i.state,
                    "marker": i.marker,
                    "local": i.local,
                }))
                .collect::<Vec<_>>(),
            "next": page.next,
        })))
    }

    pub fn delete(&self, provider_id: &str, uri: &str) -> Result<(), JsValue> {
        self.inner.delete(provider_id, uri).map_err(to_js)
    }

    /// Attempt a sync pass. On wasm it flushes the durable queue against the
    /// typed-unavailable connector, so the pass reports the boundary on the
    /// status hub rather than hanging.
    pub fn sync(&self, provider_id: &str, restore_probe: bool) -> Result<(), JsValue> {
        self.inner
            .sync(provider_id, SyncOptions { restore_probe })
            .map_err(to_js)
    }

    pub fn disconnect(&self, provider_id: &str) -> Result<(), JsValue> {
        self.inner.disconnect(provider_id).map_err(to_js)
    }

    /// Queue depth: `{ pending, nextRetryAt }`.
    pub fn queue_stats(&self) -> Result<JsValue, JsValue> {
        let (pending, next) = self.inner.queue_stats().map_err(to_js)?;
        Ok(to_js_value(json!({ "pending": pending, "nextRetryAt": next })))
    }

    /// Enable the zero-knowledge privacy lock (AES-GCM + Argon2) for a provider.
    pub fn vault_enable(&self, provider_id: &str, passphrase: &str) -> Result<(), JsValue> {
        self.inner.vault_enable(provider_id, passphrase).map_err(to_js)
    }

    pub fn vault_disable(&self, provider_id: &str, passphrase: &str) -> Result<(), JsValue> {
        self.inner.vault_disable(provider_id, passphrase).map_err(to_js)
    }

    pub fn vault_status(&self, provider_id: &str) -> Result<bool, JsValue> {
        self.inner.vault_status(provider_id).map_err(to_js)
    }

    /// The last status event the core retained, as a `§4.6` card object, or null.
    pub fn last_status(&self) -> JsValue {
        match self.inner.last_status() {
            Some(event) => to_js_value(status_json(&event)),
            None => JsValue::NULL,
        }
    }

    /// Subscribe to status events (drives the `§4.6` card reactively). The callback
    /// receives the same object shape as `last_status()`.
    pub fn subscribe_status(&self, cb: js_sys::Function) {
        self.inner.status_subscribe(Some(Arc::new(JsStatusSink { cb })));
    }

    pub fn unsubscribe_status(&self) {
        self.inner.status_subscribe(None);
    }

    /// Stable per-install client id, for multi-device diagnostics.
    pub fn client_id(&self) -> Result<String, JsValue> {
        self.inner.meta().client_id().map_err(to_js)
    }
}
