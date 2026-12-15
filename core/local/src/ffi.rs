//! C ABI (tech_design.md §3.1/§3.2). Every entry point catches panics.

use crate::api::{ClientConfig, ConnectRequest, StorageClient, SyncOptions};
use crate::error::*;
use crate::logger::Level;
use crate::model::{StatusEvent, StatusKind};
use crate::sync::StatusSink;
use std::ffi::{c_char, c_void, CStr};
use std::panic::catch_unwind;
use std::sync::Arc;

/// Opaque client handle.
#[repr(C)]
pub struct kd_client {
    _private: [u8; 0],
}

/// Opaque provider handle.
#[repr(C)]
pub struct kd_provider {
    _private: [u8; 0],
}

pub type kd_kv_get_cb = Option<
    extern "C" fn(
        user: *mut c_void,
        key: *const c_char,
        buf: *mut c_char,
        cap: u32,
        out_len: *mut u32,
    ) -> kd_result,
>;
pub type kd_kv_set_cb =
    Option<extern "C" fn(user: *mut c_void, key: *const c_char, value: *const c_char) -> kd_result>;
pub type kd_kv_del_cb = Option<extern "C" fn(user: *mut c_void, key: *const c_char) -> kd_result>;
pub type kd_kv_list_cb = Option<
    extern "C" fn(
        user: *mut c_void,
        prefix: *const c_char,
        buf: *mut c_char,
        cap: u32,
        out_len: *mut u32,
    ) -> kd_result,
>;

#[repr(C)]
pub struct kd_client_config {
    pub data_dir: *const c_char,
    pub interval_ms: u64,
    pub on_reconnect: bool,
    pub metered_ok: bool,
    pub log_level: i32,
    pub logger: *mut c_void,
    pub kv_user: *mut c_void,
    pub kv_get: kd_kv_get_cb,
    pub kv_set: kd_kv_set_cb,
    pub kv_del: kd_kv_del_cb,
    pub kv_list: kd_kv_list_cb,
}

#[repr(C)]
pub struct kd_provider_info {
    pub kind: [c_char; 32],
    pub label: [c_char; 64],
    pub display_name: [c_char; 96],
    pub available: bool,
}

#[repr(C)]
pub struct kd_probe_result {
    pub available: bool,
    pub detail: [c_char; 128],
}

#[repr(C)]
pub struct kd_connect_request {
    pub kind: *const c_char,
    pub label: *const c_char,
    pub endpoint: *const c_char,
    pub username: *const c_char,
    pub password: *const c_char,
}

#[repr(C)]
pub struct kd_sync_options {
    pub restore_probe: bool,
}

#[repr(C)]
pub struct kd_list_page {
    pub next: [c_char; 64],
    pub total: u32,
}

#[repr(C)]
pub struct kd_status_event {
    pub kind: i32,
    pub provider_id: [c_char; 64],
    pub pending: u32,
    pub total: u32,
    pub error_code: i32,
    pub message: [c_char; 256],
}

pub type kd_status_cb =
    Option<extern "C" fn(user_data: *mut c_void, event: *const kd_status_event)>;

struct ProviderHandle {
    id: String,
}

fn guard(f: impl FnOnce() -> Result<()>) -> kd_result {
    match catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Ok(())) => KD_OK,
        Ok(Err(err)) => err.code.as_i32(),
        Err(_) => KD_E_INTERNAL,
    }
}

unsafe fn client_ref<'a>(client: *mut kd_client) -> Result<&'a StorageClient> {
    if client.is_null() {
        return Err(KdError::invalid("client handle is null"));
    }
    Ok(&*(client as *const StorageClient))
}

unsafe fn provider_id(provider: *mut kd_provider) -> Result<String> {
    if provider.is_null() {
        return Err(KdError::invalid("provider handle is null"));
    }
    let handle = &*(provider as *const ProviderHandle);
    Ok(handle.id.clone())
}

unsafe fn read_str(ptr: *const c_char, field: &str) -> Result<String> {
    if ptr.is_null() {
        return Err(KdError::invalid(format!("{field} is null")));
    }
    CStr::from_ptr(ptr)
        .to_str()
        .map(|s| s.to_string())
        .map_err(|_| KdError::invalid(format!("{field} is not valid UTF-8")))
}

unsafe fn read_opt_str(ptr: *const c_char, field: &str) -> Result<Option<String>> {
    if ptr.is_null() {
        Ok(None)
    } else {
        read_str(ptr, field).map(Some)
    }
}

fn copy_cstr(dst: &mut [c_char], value: &str) {
    if dst.is_empty() {
        return;
    }
    let bytes = value.as_bytes();
    let max = dst.len() - 1;
    let count = bytes.len().min(max);
    for (slot, byte) in dst.iter_mut().zip(bytes.iter()).take(count) {
        *slot = *byte as c_char;
    }
    dst[count] = 0;
}

fn copy_bytes_out(value: &[u8], buf: *mut u8, cap: u64, out_len: *mut u64) -> kd_result {
    if !out_len.is_null() {
        unsafe { *out_len = value.len() as u64 };
    }
    if buf.is_null() || cap < value.len() as u64 {
        return KD_E_BUFFER_TOO_SMALL;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(value.as_ptr(), buf, value.len());
    }
    KD_OK
}

fn copy_text_out(value: &str, buf: *mut c_char, cap: u32, out_len: *mut u32) -> kd_result {
    let bytes = value.as_bytes();
    if !out_len.is_null() {
        unsafe { *out_len = bytes.len() as u32 };
    }
    if buf.is_null() || cap < bytes.len() as u32 {
        return KD_E_BUFFER_TOO_SMALL;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
    }
    KD_OK
}

/// Pack a core `StatusEvent` into the C layout. Used both by the synchronous
/// `kd_status_cb` call and by [`kd_status_last`].
fn pack_status_event(event: &StatusEvent) -> kd_status_event {
    let mut raw = kd_status_event {
        kind: event.kind as i32,
        provider_id: [0; 64],
        pending: event.pending,
        total: event.total,
        error_code: event.error_code,
        message: [0; 256],
    };
    copy_cstr(&mut raw.provider_id, &event.provider_id);
    copy_cstr(&mut raw.message, &event.message);
    raw
}

struct FfiStatusSink {
    callback: extern "C" fn(*mut c_void, *const kd_status_event),
    user_data: *mut c_void,
}

unsafe impl Send for FfiStatusSink {}
unsafe impl Sync for FfiStatusSink {}

impl StatusSink for FfiStatusSink {
    fn emit(&self, event: &StatusEvent) {
        let raw = pack_status_event(event);
        // NOTE: `&raw` is only valid for the duration of this call. A host that
        // defers the callback (e.g. Dart `NativeCallable.listener`, which posts
        // to an isolate event loop) must read the retained event via
        // `kd_status_last` instead of dereferencing this pointer.
        (self.callback)(self.user_data, &raw);
    }
}

/// Create a client. `cfg` must point at a valid `kd_client_config`.
#[no_mangle]
pub unsafe extern "C" fn kd_client_new(
    cfg: *const kd_client_config,
    out_client: *mut *mut kd_client,
) -> kd_result {
    guard(|| {
        if cfg.is_null() || out_client.is_null() {
            return Err(KdError::invalid("config or out_client is null"));
        }
        let cfg = &*cfg;
        let data_dir = read_str(cfg.data_dir, "data_dir")?;
        let mut config = ClientConfig::new(data_dir);
        if cfg.interval_ms > 0 {
            config.interval_ms = cfg.interval_ms;
        }
        config.on_reconnect = cfg.on_reconnect;
        config.metered_ok = cfg.metered_ok;
        config.log_level = Level::from_i32(cfg.log_level);
        let client = StorageClient::new(config)?;
        let raw = Arc::into_raw(client) as *mut kd_client;
        *out_client = raw;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_client_free(client: *mut kd_client) {
    if client.is_null() {
        return;
    }
    drop(Arc::from_raw(client as *const StorageClient));
}

#[no_mangle]
pub unsafe extern "C" fn kd_provider_count(client: *mut kd_client, out_n: *mut u32) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        if out_n.is_null() {
            return Err(KdError::invalid("out_n is null"));
        }
        *out_n = client.provider_count();
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_provider_info_get(
    client: *mut kd_client,
    index: u32,
    out: *mut kd_provider_info,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        if out.is_null() {
            return Err(KdError::invalid("out is null"));
        }
        let info = client.provider_info(index)?;
        let out = &mut *out;
        copy_cstr(&mut out.kind, info.kind);
        copy_cstr(&mut out.label, info.label);
        copy_cstr(&mut out.display_name, info.display_name);
        // iCloud is the one kind whose availability is decided at runtime (the
        // CloudKit bridge and the host app's entitlement, tech_design.md §3.6).
        out.available = crate::connector::runtime_probe(info.kind)
            .map_or(info.available, |probe| probe.available);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_provider_probe(
    client: *mut kd_client,
    kind: *const c_char,
    out: *mut kd_probe_result,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        let kind = read_str(kind, "kind")?;
        if out.is_null() {
            return Err(KdError::invalid("out is null"));
        }
        let probe = client.probe(&kind)?;
        let out = &mut *out;
        out.available = probe.available;
        copy_cstr(&mut out.detail, &probe.detail);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_provider_connect(
    client: *mut kd_client,
    request: *const kd_connect_request,
    out_provider: *mut *mut kd_provider,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        if request.is_null() || out_provider.is_null() {
            return Err(KdError::invalid("request or out_provider is null"));
        }
        let request = &*request;
        let connect = ConnectRequest {
            kind: read_str(request.kind, "kind")?,
            label: read_opt_str(request.label, "label")?,
            endpoint: read_opt_str(request.endpoint, "endpoint")?,
            username: read_opt_str(request.username, "username")?,
            password: read_opt_str(request.password, "password")?,
        };
        let id = client.connect(connect)?;
        let handle = Box::into_raw(Box::new(ProviderHandle { id })) as *mut kd_provider;
        *out_provider = handle;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_provider_disconnect(
    client: *mut kd_client,
    provider: *mut kd_provider,
) -> kd_result {
    guard(|| {
        if provider.is_null() {
            return Err(KdError::invalid("provider is null"));
        }
        let id = provider_id(provider)?;
        let outcome = match client_ref(client) {
            Ok(client) => client.disconnect(&id),
            Err(err) => Err(err),
        };
        // The handle is released on both paths: a failed removal must not leak
        // it. The host must drop its pointer either way — calling
        // `kd_provider_free` afterwards would free the same box twice.
        drop(Box::from_raw(provider as *mut ProviderHandle));
        outcome
    })
}

/// Release a provider handle without touching the provider configuration or
/// credentials. Safe to call with null; the pointer must not be reused after
/// this call.
#[no_mangle]
pub unsafe extern "C" fn kd_provider_free(provider: *mut kd_provider) {
    if provider.is_null() {
        return;
    }
    drop(Box::from_raw(provider as *mut ProviderHandle));
}

#[no_mangle]
pub unsafe extern "C" fn kd_provider_oauth_start(
    client: *mut kd_client,
    kind: *const c_char,
    url_buf: *mut c_char,
    cap: u32,
    out_len: *mut u32,
) -> kd_result {
    let mut url = String::new();
    let result = guard(|| {
        let client = client_ref(client)?;
        let kind = read_str(kind, "kind")?;
        url = client.oauth_start(&kind)?;
        Ok(())
    });
    if result != KD_OK {
        return result;
    }
    copy_text_out(&url, url_buf, cap, out_len)
}

#[no_mangle]
pub unsafe extern "C" fn kd_provider_oauth_complete(
    client: *mut kd_client,
    redirect_url: *const c_char,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        let redirect = read_str(redirect_url, "redirect_url")?;
        client.oauth_complete(&redirect)
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_put(
    client: *mut kd_client,
    provider: *mut kd_provider,
    uri: *const c_char,
    data: *const u8,
    len: u64,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        let id = provider_id(provider)?;
        let uri = read_str(uri, "uri")?;
        let bytes = if len == 0 {
            &[][..]
        } else {
            if data.is_null() {
                return Err(KdError::invalid("data is null"));
            }
            std::slice::from_raw_parts(data, len as usize)
        };
        client.put(&id, &uri, bytes)
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_get(
    client: *mut kd_client,
    provider: *mut kd_provider,
    uri: *const c_char,
    buf: *mut u8,
    cap: u64,
    out_len: *mut u64,
) -> kd_result {
    // The two-call protocol asks for the size with `buf = null, cap = 0`. A
    // null buffer with a non-zero capacity cannot be honoured and is a caller
    // bug, so it is an invalid argument rather than a too-small buffer.
    if buf.is_null() && cap > 0 {
        return KD_E_INVALID_ARG;
    }
    let mut data = Vec::new();
    let result = guard(|| {
        let client = client_ref(client)?;
        let id = provider_id(provider)?;
        let uri = read_str(uri, "uri")?;
        data = client.get(&id, &uri)?;
        Ok(())
    });
    if result != KD_OK {
        return result;
    }
    copy_bytes_out(&data, buf, cap, out_len)
}

#[no_mangle]
pub unsafe extern "C" fn kd_list(
    client: *mut kd_client,
    provider: *mut kd_provider,
    prefix: *const c_char,
    page: *mut kd_list_page,
    buf: *mut c_char,
    cap: u32,
    out_len: *mut u32,
) -> kd_result {
    let mut json = String::new();
    let result = guard(|| {
        let client = client_ref(client)?;
        let id = provider_id(provider)?;
        let prefix = read_opt_str(prefix, "prefix")?.unwrap_or_default();
        let page = client.list(&id, &prefix)?;
        json = serde_json::to_string(&page).map_err(|err| KdError::internal(err.to_string()))?;
        Ok(())
    });
    if result != KD_OK {
        return result;
    }
    if !page.is_null() {
        let page = &mut *page;
        page.total = serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|v| v.get("items").and_then(|i| i.as_array().map(|a| a.len())))
            .unwrap_or(0) as u32;
        copy_cstr(&mut page.next, "");
    }
    copy_text_out(&json, buf, cap, out_len)
}

#[no_mangle]
pub unsafe extern "C" fn kd_delete(
    client: *mut kd_client,
    provider: *mut kd_provider,
    uri: *const c_char,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        let id = provider_id(provider)?;
        let uri = read_str(uri, "uri")?;
        client.delete(&id, &uri)
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_sync(
    client: *mut kd_client,
    provider: *mut kd_provider,
    options: *const kd_sync_options,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        let id = provider_id(provider)?;
        let restore_probe = if options.is_null() {
            false
        } else {
            (*options).restore_probe
        };
        client.sync(&id, SyncOptions { restore_probe })
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_queue_stats(
    client: *mut kd_client,
    out_pending: *mut u32,
    out_oldest_ms: *mut u64,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        if out_pending.is_null() || out_oldest_ms.is_null() {
            return Err(KdError::invalid("out parameters are null"));
        }
        let (pending, oldest) = client.queue_stats()?;
        *out_pending = pending;
        *out_oldest_ms = oldest.unwrap_or(0) as u64;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_vault_enable(
    client: *mut kd_client,
    provider: *mut kd_provider,
    passphrase: *const c_char,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        let id = provider_id(provider)?;
        let passphrase = read_str(passphrase, "passphrase")?;
        client.vault_enable(&id, &passphrase)
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_vault_disable(
    client: *mut kd_client,
    provider: *mut kd_provider,
    passphrase: *const c_char,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        let id = provider_id(provider)?;
        let passphrase = read_str(passphrase, "passphrase")?;
        client.vault_disable(&id, &passphrase)
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_vault_status(
    client: *mut kd_client,
    provider: *mut kd_provider,
    out_enabled: *mut bool,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        let id = provider_id(provider)?;
        if out_enabled.is_null() {
            return Err(KdError::invalid("out_enabled is null"));
        }
        *out_enabled = client.vault_status(&id)?;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_status_subscribe(
    client: *mut kd_client,
    cb: kd_status_cb,
    user_data: *mut c_void,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        match cb {
            Some(callback) => {
                let sink = Arc::new(FfiStatusSink {
                    callback,
                    user_data,
                });
                client.status_subscribe(Some(sink));
            }
            None => client.status_subscribe(None),
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn kd_status_unsubscribe(client: *mut kd_client) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        client.status_subscribe(None);
        Ok(())
    })
}

/// Copy the most recent status event into `out`.
///
/// Returns `KD_E_NOT_FOUND` when no event has fired yet. This is the safe way
/// for an async host (Dart `NativeCallable.listener`) to observe events: the
/// pointer passed to `kd_status_cb` is only valid during that callback, so the
/// listener treats the callback as a wake-up and reads the event here, on its
/// own thread, under the hub's lock.
#[no_mangle]
pub unsafe extern "C" fn kd_status_last(
    client: *mut kd_client,
    out: *mut kd_status_event,
) -> kd_result {
    guard(|| {
        let client = client_ref(client)?;
        if out.is_null() {
            return Err(KdError::invalid("out is null"));
        }
        match client.status_hub().last() {
            Some(event) => {
                *out = pack_status_event(&event);
                Ok(())
            }
            None => Err(KdError::not_found("no status event yet")),
        }
    })
}

#[no_mangle]
pub extern "C" fn kd_error_message(code: kd_result) -> *const c_char {
    error_message_ptr(code)
}

#[no_mangle]
pub extern "C" fn kd_version() -> u32 {
    crate::version_packed()
}

/// Helper used by tests and by the Python wrapper's struct definitions.
pub fn status_kind_code(kind: StatusKind) -> i32 {
    kind as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn error_message_is_stable() {
        let ptr = kd_error_message(KD_E_VAULT);
        let text = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap();
        assert!(text.contains("vault"));
    }

    #[test]
    fn version_is_packed() {
        assert_eq!(kd_version(), 0x0000_0101);
    }

    #[test]
    fn null_client_is_invalid_arg() {
        let mut count = 0u32;
        let code = unsafe { kd_provider_count(std::ptr::null_mut(), &mut count) };
        assert_eq!(code, KD_E_INVALID_ARG);
    }

    #[test]
    fn null_config_is_invalid_arg() {
        let mut client: *mut kd_client = std::ptr::null_mut();
        let code = unsafe { kd_client_new(std::ptr::null(), &mut client) };
        assert_eq!(code, KD_E_INVALID_ARG);
    }

    #[test]
    fn client_lifecycle_and_chooser() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = CString::new(dir.path().to_string_lossy().to_string()).unwrap();
        let config = kd_client_config {
            data_dir: data_dir.as_ptr(),
            interval_ms: 0,
            on_reconnect: true,
            metered_ok: true,
            log_level: 2,
            logger: std::ptr::null_mut(),
            kv_user: std::ptr::null_mut(),
            kv_get: None,
            kv_set: None,
            kv_del: None,
            kv_list: None,
        };
        let mut client: *mut kd_client = std::ptr::null_mut();
        let code = unsafe { kd_client_new(&config, &mut client) };
        assert_eq!(code, KD_OK);
        assert!(!client.is_null());

        let mut count = 0u32;
        assert_eq!(unsafe { kd_provider_count(client, &mut count) }, KD_OK);
        assert_eq!(count, 5);

        let mut info = kd_provider_info {
            kind: [0; 32],
            label: [0; 64],
            display_name: [0; 96],
            available: false,
        };
        assert_eq!(unsafe { kd_provider_info_get(client, 0, &mut info) }, KD_OK);
        assert!(info.available);
        let kind = unsafe { CStr::from_ptr(info.kind.as_ptr()) }
            .to_str()
            .unwrap();
        assert_eq!(kind, "webdav");

        unsafe { kd_client_free(client) };
    }

    /// `kd_status_last` is the async-safe companion to `kd_status_cb`: it reads
    /// the hub's retained event under its lock, so a deferred host (Dart
    /// `NativeCallable.listener`) never touches a dead stack pointer.
    #[test]
    fn status_last_reports_retained_event() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = CString::new(dir.path().to_string_lossy().to_string()).unwrap();
        let config = kd_client_config {
            data_dir: data_dir.as_ptr(),
            interval_ms: 0,
            on_reconnect: true,
            metered_ok: true,
            log_level: 2,
            logger: std::ptr::null_mut(),
            kv_user: std::ptr::null_mut(),
            kv_get: None,
            kv_set: None,
            kv_del: None,
            kv_list: None,
        };
        let mut client: *mut kd_client = std::ptr::null_mut();
        assert_eq!(unsafe { kd_client_new(&config, &mut client) }, KD_OK);

        let mut out = kd_status_event {
            kind: -1,
            provider_id: [0; 64],
            pending: 0,
            total: 0,
            error_code: 0,
            message: [0; 256],
        };
        // No event yet.
        assert_eq!(unsafe { kd_status_last(client, &mut out) }, KD_E_NOT_FOUND);
        // Null out pointer.
        assert_eq!(
            unsafe { kd_status_last(client, std::ptr::null_mut()) },
            KD_E_INVALID_ARG
        );

        // Emit exactly what the sync worker would.
        let event = StatusEvent {
            kind: StatusKind::Error,
            provider_id: "webdav-1".into(),
            pending: 3,
            total: 7,
            error_code: 6,
            message: "network down".into(),
        };
        unsafe { client_ref(client) }
            .unwrap()
            .status_hub()
            .emit(event);

        assert_eq!(unsafe { kd_status_last(client, &mut out) }, KD_OK);
        assert_eq!(out.kind, status_kind_code(StatusKind::Error));
        assert_eq!(out.pending, 3);
        assert_eq!(out.total, 7);
        assert_eq!(out.error_code, 6);
        let provider = unsafe { CStr::from_ptr(out.provider_id.as_ptr()) }
            .to_str()
            .unwrap();
        assert_eq!(provider, "webdav-1");
        let message = unsafe { CStr::from_ptr(out.message.as_ptr()) }
            .to_str()
            .unwrap();
        assert_eq!(message, "network down");

        unsafe { kd_client_free(client) };
    }
}
