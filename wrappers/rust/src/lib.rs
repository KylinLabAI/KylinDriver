//! Thin Rust declarations over the KylinDriver C ABI.
//!
//! This crate is a **-sys crate**: it mirrors `build/include/kylindriver.h`, the
//! generated header that is the single source of truth for the ABI. It holds
//! only POD `#[repr(C)]` structs, the `kd_result` constants, and function
//! pointers / `extern "C"` declarations. No logic, no wrapper type, no
//! fallback path: every call goes straight to the packaged slice.
//!
//! The header is generated at build time (`scripts/build.py build`), never
//! handwritten. If a field or symbol changes there, change this crate in the
//! same commit.
//!
//! Two ways to reach the slice:
//!
//! * **Runtime loading** (what the samples do): resolve the 24 exported symbols
//!   with `GetProcAddress` / `dlsym` and store them in the [`Kd*Fn`] aliases
//!   below. This is what makes an intentional missing-library probe possible.
//! * **Direct linking**: use the `extern "C"` declarations at the bottom of this
//!   file together with the core's import library / dylib. The declarations carry
//!   no `#[link]` attribute on purpose, so a binary that only uses the function
//!   pointers never acquires a load-time dependency on the slice.

#![allow(non_camel_case_types)]

use std::ffi::c_void;

/// `kd_result`: the single typed status code shared by every ABI call.
pub type kd_result = i32;

pub const KD_OK: kd_result = 0;
pub const KD_E_INVALID_ARG: kd_result = 1;
pub const KD_E_BUFFER_TOO_SMALL: kd_result = 2;
pub const KD_E_NOT_FOUND: kd_result = 3;
pub const KD_E_PROVIDER_UNAVAILABLE: kd_result = 4;
pub const KD_E_AUTH_REQUIRED: kd_result = 5;
pub const KD_E_NETWORK: kd_result = 6;
pub const KD_E_STALE: kd_result = 7;
pub const KD_E_VAULT: kd_result = 8;
pub const KD_E_QUEUE_FULL: kd_result = 9;
pub const KD_E_STORAGE: kd_result = 10;
pub const KD_E_UNSUPPORTED: kd_result = 11;
pub const KD_E_INTERNAL: kd_result = 12;

/// Status event kinds (`kd_status_event.kind`).
pub const KD_STATUS_IDLE: i32 = 0;
pub const KD_STATUS_SYNCING: i32 = 1;
pub const KD_STATUS_PROGRESS: i32 = 2;
pub const KD_STATUS_ERROR: i32 = 3;
pub const KD_STATUS_AUTH_REQUIRED: i32 = 4;

/// Opaque client handle. Never constructed by a consumer.
#[repr(C)]
pub struct kd_client {
    _private: [u8; 0],
}

/// Opaque provider handle. Freed either by `kd_provider_disconnect` or
/// `kd_provider_free`.
#[repr(C)]
pub struct kd_provider {
    _private: [u8; 0],
}

/// `kd_kv_get_cb` from the header.
pub type kd_kv_get_cb = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        key: *const std::ffi::c_char,
        buffer: *mut std::ffi::c_char,
        capacity: u32,
        out_len: *mut u32,
    ) -> kd_result,
>;

/// `kd_kv_set_cb` from the header.
pub type kd_kv_set_cb = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        key: *const std::ffi::c_char,
        value: *const std::ffi::c_char,
    ) -> kd_result,
>;

/// `kd_kv_del_cb` from the header.
pub type kd_kv_del_cb =
    Option<unsafe extern "C" fn(user: *mut c_void, key: *const std::ffi::c_char) -> kd_result>;

/// `kd_kv_list_cb` from the header.
pub type kd_kv_list_cb = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        prefix: *const std::ffi::c_char,
        buffer: *mut std::ffi::c_char,
        capacity: u32,
        out_len: *mut u32,
    ) -> kd_result,
>;

/// `kd_client_config` as exported by the header.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct kd_client_config {
    pub data_dir: *const std::ffi::c_char,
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

/// `kd_provider_info` as exported by the header.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct kd_provider_info {
    pub kind: [std::ffi::c_char; 32],
    pub label: [std::ffi::c_char; 64],
    pub display_name: [std::ffi::c_char; 96],
    pub available: bool,
}

/// `kd_probe_result` as exported by the header.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct kd_probe_result {
    pub available: bool,
    pub detail: [std::ffi::c_char; 128],
}

/// `kd_connect_request` as exported by the header.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct kd_connect_request {
    pub kind: *const std::ffi::c_char,
    pub label: *const std::ffi::c_char,
    pub endpoint: *const std::ffi::c_char,
    pub username: *const std::ffi::c_char,
    pub password: *const std::ffi::c_char,
}

/// `kd_list_page` as exported by the header.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct kd_list_page {
    pub next: [std::ffi::c_char; 64],
    pub total: u32,
}

/// `kd_sync_options` as exported by the header.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct kd_sync_options {
    pub restore_probe: bool,
}

/// `kd_status_event` as exported by the header.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct kd_status_event {
    pub kind: i32,
    pub provider_id: [std::ffi::c_char; 64],
    pub pending: u32,
    pub total: u32,
    pub error_code: i32,
    pub message: [std::ffi::c_char; 256],
}

/// The status callback shape (`kd_status_cb` in the header).
pub type kd_status_cb =
    Option<unsafe extern "C" fn(user: *mut c_void, event: *const kd_status_event)>;

// Function-pointer aliases for runtime loading. The signature order is the
// header's; see `core/local/src/ffi.rs` for the implementation.
pub type KdClientNewFn =
    unsafe extern "C" fn(*const kd_client_config, *mut *mut kd_client) -> kd_result;
pub type KdClientFreeFn = unsafe extern "C" fn(*mut kd_client);
pub type KdProviderCountFn = unsafe extern "C" fn(*mut kd_client, *mut u32) -> kd_result;
pub type KdProviderInfoGetFn =
    unsafe extern "C" fn(*mut kd_client, u32, *mut kd_provider_info) -> kd_result;
pub type KdProviderProbeFn = unsafe extern "C" fn(
    *mut kd_client,
    *const std::ffi::c_char,
    *mut kd_probe_result,
) -> kd_result;
pub type KdProviderConnectFn = unsafe extern "C" fn(
    *mut kd_client,
    *const kd_connect_request,
    *mut *mut kd_provider,
) -> kd_result;
pub type KdProviderDisconnectFn =
    unsafe extern "C" fn(*mut kd_client, *mut kd_provider) -> kd_result;
pub type KdProviderFreeFn = unsafe extern "C" fn(*mut kd_provider);
pub type KdProviderOauthStartFn = unsafe extern "C" fn(
    *mut kd_client,
    *const std::ffi::c_char,
    *mut std::ffi::c_char,
    u32,
    *mut u32,
) -> kd_result;
pub type KdProviderOauthCompleteFn =
    unsafe extern "C" fn(*mut kd_client, *const std::ffi::c_char) -> kd_result;
pub type KdPutFn = unsafe extern "C" fn(
    *mut kd_client,
    *mut kd_provider,
    *const std::ffi::c_char,
    *const u8,
    u64,
) -> kd_result;
pub type KdGetFn = unsafe extern "C" fn(
    *mut kd_client,
    *mut kd_provider,
    *const std::ffi::c_char,
    *mut u8,
    u64,
    *mut u64,
) -> kd_result;
pub type KdListFn = unsafe extern "C" fn(
    *mut kd_client,
    *mut kd_provider,
    *const std::ffi::c_char,
    *mut kd_list_page,
    *mut std::ffi::c_char,
    u32,
    *mut u32,
) -> kd_result;
pub type KdDeleteFn =
    unsafe extern "C" fn(*mut kd_client, *mut kd_provider, *const std::ffi::c_char) -> kd_result;
pub type KdSyncFn =
    unsafe extern "C" fn(*mut kd_client, *mut kd_provider, *const kd_sync_options) -> kd_result;
pub type KdQueueStatsFn = unsafe extern "C" fn(*mut kd_client, *mut u32, *mut u64) -> kd_result;
pub type KdVaultEnableFn =
    unsafe extern "C" fn(*mut kd_client, *mut kd_provider, *const std::ffi::c_char) -> kd_result;
pub type KdVaultDisableFn =
    unsafe extern "C" fn(*mut kd_client, *mut kd_provider, *const std::ffi::c_char) -> kd_result;
pub type KdVaultStatusFn =
    unsafe extern "C" fn(*mut kd_client, *mut kd_provider, *mut bool) -> kd_result;
pub type KdStatusSubscribeFn =
    unsafe extern "C" fn(*mut kd_client, kd_status_cb, *mut c_void) -> kd_result;
pub type KdStatusUnsubscribeFn = unsafe extern "C" fn(*mut kd_client) -> kd_result;
pub type KdStatusLastFn = unsafe extern "C" fn(*mut kd_client, *mut kd_status_event) -> kd_result;
pub type KdErrorMessageFn = unsafe extern "C" fn(kd_result) -> *const std::ffi::c_char;
pub type KdVersionFn = unsafe extern "C" fn() -> u32;

extern "C" {
    /// Direct-link declaration. Resolved from the core's import library when a
    /// consumer calls it; declare the library in that consumer's build script.
    pub fn kd_client_new(config: *const kd_client_config, out: *mut *mut kd_client) -> kd_result;
    pub fn kd_client_free(client: *mut kd_client);
    pub fn kd_provider_count(client: *mut kd_client, out: *mut u32) -> kd_result;
    pub fn kd_provider_info_get(
        client: *mut kd_client,
        index: u32,
        out: *mut kd_provider_info,
    ) -> kd_result;
    pub fn kd_provider_probe(
        client: *mut kd_client,
        kind: *const std::ffi::c_char,
        out: *mut kd_probe_result,
    ) -> kd_result;
    pub fn kd_provider_connect(
        client: *mut kd_client,
        request: *const kd_connect_request,
        out: *mut *mut kd_provider,
    ) -> kd_result;
    pub fn kd_provider_disconnect(client: *mut kd_client, provider: *mut kd_provider) -> kd_result;
    pub fn kd_provider_free(provider: *mut kd_provider);
    pub fn kd_provider_oauth_start(
        client: *mut kd_client,
        kind: *const std::ffi::c_char,
        url: *mut std::ffi::c_char,
        capacity: u32,
        out_len: *mut u32,
    ) -> kd_result;
    pub fn kd_provider_oauth_complete(
        client: *mut kd_client,
        redirect: *const std::ffi::c_char,
    ) -> kd_result;
    pub fn kd_put(
        client: *mut kd_client,
        provider: *mut kd_provider,
        path: *const std::ffi::c_char,
        data: *const u8,
        len: u64,
    ) -> kd_result;
    pub fn kd_get(
        client: *mut kd_client,
        provider: *mut kd_provider,
        path: *const std::ffi::c_char,
        buffer: *mut u8,
        capacity: u64,
        out_len: *mut u64,
    ) -> kd_result;
    pub fn kd_list(
        client: *mut kd_client,
        provider: *mut kd_provider,
        prefix: *const std::ffi::c_char,
        page: *mut kd_list_page,
        buffer: *mut std::ffi::c_char,
        capacity: u32,
        out_len: *mut u32,
    ) -> kd_result;
    pub fn kd_delete(
        client: *mut kd_client,
        provider: *mut kd_provider,
        path: *const std::ffi::c_char,
    ) -> kd_result;
    pub fn kd_sync(
        client: *mut kd_client,
        provider: *mut kd_provider,
        options: *const kd_sync_options,
    ) -> kd_result;
    pub fn kd_queue_stats(client: *mut kd_client, pending: *mut u32, oldest: *mut u64)
        -> kd_result;
    pub fn kd_vault_enable(
        client: *mut kd_client,
        provider: *mut kd_provider,
        passphrase: *const std::ffi::c_char,
    ) -> kd_result;
    pub fn kd_vault_disable(
        client: *mut kd_client,
        provider: *mut kd_provider,
        passphrase: *const std::ffi::c_char,
    ) -> kd_result;
    pub fn kd_vault_status(
        client: *mut kd_client,
        provider: *mut kd_provider,
        out_enabled: *mut bool,
    ) -> kd_result;
    pub fn kd_status_subscribe(
        client: *mut kd_client,
        callback: kd_status_cb,
        user: *mut c_void,
    ) -> kd_result;
    pub fn kd_status_unsubscribe(client: *mut kd_client) -> kd_result;
    pub fn kd_status_last(client: *mut kd_client, out: *mut kd_status_event) -> kd_result;
    pub fn kd_error_message(code: kd_result) -> *const std::ffi::c_char;
    pub fn kd_version() -> u32;
}
