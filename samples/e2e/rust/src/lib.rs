//! KylinDriver desktop E2E runner shared by the Rust samples.
//!
//! This is the Rust twin of `samples/e2e/c/kylindriver_e2e.c` and
//! `test/e2e/e2e_report.py`: it executes the shared corpus
//! (`test/case_lists/core.json`) plus `XE-01` to `XE-20` against the packaged
//! slice and writes the frozen report document, so `test/runners/report.py diff`
//! can compare languages (`XL-01`) and operating systems (`XL-02`).
//!
//! Only the standard library is used. The slice is resolved at runtime with
//! `LoadLibraryA` / `dlopen` from the app-owned bundle beside the executable;
//! an exclusive explicit `--library` path lets XE-20 observe a typed exit
//! instead of a loader abort.
//!
//! The WebDAV fixture is `test/e2e/sample_stub.py`; the sample reads
//! `KYLINDRIVER_E2E_STUB` and `KYLINDRIVER_E2E_CONTROL` from the environment and
//! never embeds a server. Credentials are always `alice` / `app-password`.
//!
//! Entry point: [`main_entry`] — pass `--self-test --report <path>`.

use kylindriver_sys as kd;
use std::ffi::{c_char, c_void, CStr, CString};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

const USER: &str = "alice";
const PASSWORD: &str = "app-password";
const MAX_CASES: usize = 48;
const MAX_HASHES: usize = 64;
const MAX_MESSAGES: usize = 16;
const MAX_STATUS: usize = 64;

macro_rules! call {
    ($f:expr) => {{
        let f = $f.expect("KylinDriver ABI symbol resolved at load");
        unsafe { f() }
    }};
    ($f:expr, $($arg:expr),* $(,)?) => {{
        let f = $f.expect("KylinDriver ABI symbol resolved at load");
        unsafe { f($($arg),*) }
    }};
}

fn error_name(code: i32) -> &'static str {
    match code {
        kd::KD_OK => "KD_OK",
        kd::KD_E_INVALID_ARG => "KD_E_INVALID_ARG",
        kd::KD_E_BUFFER_TOO_SMALL => "KD_E_BUFFER_TOO_SMALL",
        kd::KD_E_NOT_FOUND => "KD_E_NOT_FOUND",
        kd::KD_E_PROVIDER_UNAVAILABLE => "KD_E_PROVIDER_UNAVAILABLE",
        kd::KD_E_AUTH_REQUIRED => "KD_E_AUTH_REQUIRED",
        kd::KD_E_NETWORK => "KD_E_NETWORK",
        kd::KD_E_STALE => "KD_E_STALE",
        kd::KD_E_VAULT => "KD_E_VAULT",
        kd::KD_E_QUEUE_FULL => "KD_E_QUEUE_FULL",
        kd::KD_E_STORAGE => "KD_E_STORAGE",
        kd::KD_E_UNSUPPORTED => "KD_E_UNSUPPORTED",
        kd::KD_E_INTERNAL => "KD_E_INTERNAL",
        _ => "KD_E_UNKNOWN",
    }
}

fn cstr(text: &str) -> CString {
    CString::new(text).expect("corpus/ABI text has no interior NUL")
}

fn array_text<const N: usize>(array: &[c_char; N]) -> String {
    let bytes: Vec<u8> = array
        .iter()
        .take_while(|value| **value != 0)
        .map(|value| *value as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(windows)]
const KERNEL_LIBRARY: &str = "kylindriver.dll";
#[cfg(target_os = "macos")]
const KERNEL_LIBRARY: &str = "libkylindriver.dylib";
#[cfg(all(unix, not(target_os = "macos")))]
const KERNEL_LIBRARY: &str = "libkylindriver.so";

fn host_platform() -> &'static str {
    if cfg!(all(windows, target_arch = "x86_64")) {
        "windows-x64"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "windows-arm64"
    } else if cfg!(all(windows, target_arch = "x86")) {
        "windows-x86"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "darwin-arm64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "darwin-x64"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "linux-arm64"
    } else {
        "unknown"
    }
}

#[cfg(windows)]
mod loader {
    use std::ffi::{c_void, CString};

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryA(name: *const u8) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }

    pub fn open(path: &str) -> *mut c_void {
        let text = CString::new(path).unwrap_or_default();
        unsafe { LoadLibraryA(text.as_ptr() as *const u8) }
    }

    pub fn symbol(module: *mut c_void, name: &str) -> *mut c_void {
        let text = CString::new(name).unwrap_or_default();
        unsafe { GetProcAddress(module, text.as_ptr() as *const u8) }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod loader {
    use std::ffi::{c_char, c_void, CString};

    #[link(name = "dl")]
    extern "C" {
        fn dlopen(filename: *const c_char, flag: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    const RTLD_NOW: i32 = 2;
    const RTLD_LOCAL: i32 = 0;

    pub fn open(path: &str) -> *mut c_void {
        let text = CString::new(path).unwrap_or_default();
        unsafe { dlopen(text.as_ptr(), RTLD_NOW | RTLD_LOCAL) }
    }

    pub fn symbol(module: *mut c_void, name: &str) -> *mut c_void {
        let text = CString::new(name).unwrap_or_default();
        unsafe { dlsym(module, text.as_ptr()) }
    }
}

#[cfg(target_os = "macos")]
mod loader {
    use std::ffi::{c_char, c_void, CString};

    extern "C" {
        fn dlopen(filename: *const c_char, flag: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    const RTLD_NOW: i32 = 2;
    const RTLD_LOCAL: i32 = 0;

    pub fn open(path: &str) -> *mut c_void {
        let text = CString::new(path).unwrap_or_default();
        unsafe { dlopen(text.as_ptr(), RTLD_NOW | RTLD_LOCAL) }
    }

    pub fn symbol(module: *mut c_void, name: &str) -> *mut c_void {
        let text = CString::new(name).unwrap_or_default();
        unsafe { dlsym(module, text.as_ptr()) }
    }
}

/// The 24 core symbols, resolved once at startup.
pub struct Api {
    pub module: *mut c_void,
    pub symbols: usize,
    pub client_new: Option<kd::KdClientNewFn>,
    pub client_free: Option<kd::KdClientFreeFn>,
    pub provider_count: Option<kd::KdProviderCountFn>,
    pub provider_info_get: Option<kd::KdProviderInfoGetFn>,
    pub provider_probe: Option<kd::KdProviderProbeFn>,
    pub provider_connect: Option<kd::KdProviderConnectFn>,
    pub provider_disconnect: Option<kd::KdProviderDisconnectFn>,
    pub provider_free: Option<kd::KdProviderFreeFn>,
    pub provider_oauth_start: Option<kd::KdProviderOauthStartFn>,
    pub provider_oauth_complete: Option<kd::KdProviderOauthCompleteFn>,
    pub put: Option<kd::KdPutFn>,
    pub get: Option<kd::KdGetFn>,
    pub list: Option<kd::KdListFn>,
    pub delete: Option<kd::KdDeleteFn>,
    pub sync: Option<kd::KdSyncFn>,
    pub queue_stats: Option<kd::KdQueueStatsFn>,
    pub vault_enable: Option<kd::KdVaultEnableFn>,
    pub vault_disable: Option<kd::KdVaultDisableFn>,
    pub vault_status: Option<kd::KdVaultStatusFn>,
    pub status_subscribe: Option<kd::KdStatusSubscribeFn>,
    pub status_unsubscribe: Option<kd::KdStatusUnsubscribeFn>,
    pub status_last: Option<kd::KdStatusLastFn>,
    pub error_message: Option<kd::KdErrorMessageFn>,
    pub version: Option<kd::KdVersionFn>,
}

impl Api {
    /// Resolve the slice from an explicit call-site path or the app-owned
    /// bundle beside the executable. An explicit path is exclusive. The
    /// returned error is the list of paths that were searched.
    pub fn load(explicit_path: Option<&str>) -> Result<Api, String> {
        let (module, searched) = match explicit_path {
            Some(path) if !path.is_empty() => {
                let module = loader::open(path);
                if module.is_null() {
                    return Err(path.to_owned());
                }
                (module, path.to_owned())
            }
            _ => {
                let directory = exe_dir();
                let beside = format!("{}/{}", directory.display(), KERNEL_LIBRARY);
                let nested = format!("{}lib/{}", directory.display(), KERNEL_LIBRARY);
                let module = loader::open(&beside);
                if !module.is_null() {
                    (module, beside)
                } else {
                    let module = loader::open(&nested);
                    if module.is_null() {
                        return Err(format!("{beside}, {nested}"));
                    }
                    (module, nested)
                }
            }
        };

        let mut api = Api {
            module,
            symbols: 0,
            client_new: None,
            client_free: None,
            provider_count: None,
            provider_info_get: None,
            provider_probe: None,
            provider_connect: None,
            provider_disconnect: None,
            provider_free: None,
            provider_oauth_start: None,
            provider_oauth_complete: None,
            put: None,
            get: None,
            list: None,
            delete: None,
            sync: None,
            queue_stats: None,
            vault_enable: None,
            vault_disable: None,
            vault_status: None,
            status_subscribe: None,
            status_unsubscribe: None,
            status_last: None,
            error_message: None,
            version: None,
        };
        api.bind()
            .map_err(|missing| format!("{searched}: {missing}"))?;
        Ok(api)
    }

    fn bind(&mut self) -> Result<(), String> {
        macro_rules! bind {
            ($field:ident, $name:literal, $kind:ty) => {{
                let raw = loader::symbol(self.module, $name);
                if raw.is_null() {
                    return Err(format!("missing symbol {}", $name));
                }
                self.$field = Some(unsafe { std::mem::transmute::<*mut c_void, $kind>(raw) });
                self.symbols += 1;
            }};
        }
        bind!(client_new, "kd_client_new", kd::KdClientNewFn);
        bind!(client_free, "kd_client_free", kd::KdClientFreeFn);
        bind!(provider_count, "kd_provider_count", kd::KdProviderCountFn);
        bind!(
            provider_info_get,
            "kd_provider_info_get",
            kd::KdProviderInfoGetFn
        );
        bind!(provider_probe, "kd_provider_probe", kd::KdProviderProbeFn);
        bind!(
            provider_connect,
            "kd_provider_connect",
            kd::KdProviderConnectFn
        );
        bind!(
            provider_disconnect,
            "kd_provider_disconnect",
            kd::KdProviderDisconnectFn
        );
        bind!(provider_free, "kd_provider_free", kd::KdProviderFreeFn);
        bind!(
            provider_oauth_start,
            "kd_provider_oauth_start",
            kd::KdProviderOauthStartFn
        );
        bind!(
            provider_oauth_complete,
            "kd_provider_oauth_complete",
            kd::KdProviderOauthCompleteFn
        );
        bind!(put, "kd_put", kd::KdPutFn);
        bind!(get, "kd_get", kd::KdGetFn);
        bind!(list, "kd_list", kd::KdListFn);
        bind!(delete, "kd_delete", kd::KdDeleteFn);
        bind!(sync, "kd_sync", kd::KdSyncFn);
        bind!(queue_stats, "kd_queue_stats", kd::KdQueueStatsFn);
        bind!(vault_enable, "kd_vault_enable", kd::KdVaultEnableFn);
        bind!(vault_disable, "kd_vault_disable", kd::KdVaultDisableFn);
        bind!(vault_status, "kd_vault_status", kd::KdVaultStatusFn);
        bind!(
            status_subscribe,
            "kd_status_subscribe",
            kd::KdStatusSubscribeFn
        );
        bind!(
            status_unsubscribe,
            "kd_status_unsubscribe",
            kd::KdStatusUnsubscribeFn
        );
        bind!(status_last, "kd_status_last", kd::KdStatusLastFn);
        bind!(error_message, "kd_error_message", kd::KdErrorMessageFn);
        bind!(version, "kd_version", kd::KdVersionFn);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// a JSON substring scanner (corpus and `kd_list` pages are machine-generated)
// ---------------------------------------------------------------------------

fn skip_ws(text: &str, mut at: usize) -> usize {
    let bytes = text.as_bytes();
    while at < bytes.len() && matches!(bytes[at], b' ' | b'\t' | b'\r' | b'\n') {
        at += 1;
    }
    at
}

fn hex_digit(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some((byte - b'0') as u32),
        b'a'..=b'f' => Some((byte - b'a' + 10) as u32),
        b'A'..=b'F' => Some((byte - b'A' + 10) as u32),
        _ => None,
    }
}

fn json_string_at(text: &str, mut at: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(at) != Some(&b'"') {
        return None;
    }
    at += 1;
    let mut out: Vec<u8> = Vec::new();
    while at < bytes.len() {
        let ch = bytes[at];
        if ch == b'"' {
            return Some((String::from_utf8_lossy(&out).into_owned(), at + 1));
        }
        if ch == b'\\' {
            at += 1;
            let escape = *bytes.get(at)?;
            at += 1;
            match escape {
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'b' => out.push(8),
                b'f' => out.push(12),
                b'u' => {
                    let mut code = 0u32;
                    for _ in 0..4 {
                        let digit = *bytes.get(at)?;
                        at += 1;
                        code = code * 16 + hex_digit(digit)?;
                    }
                    if let Some(character) = char::from_u32(code) {
                        out.extend_from_slice(character.to_string().as_bytes());
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(ch);
            at += 1;
        }
    }
    None
}

fn field_str(object: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut at = object.find(&needle)? + needle.len();
    at = skip_ws(object, at);
    if object.as_bytes().get(at) != Some(&b':') {
        return None;
    }
    at = skip_ws(object, at + 1);
    json_string_at(object, at).map(|(value, _)| value)
}

fn field_num(object: &str, key: &str) -> Option<i64> {
    let needle = format!("\"{key}\"");
    let mut at = object.find(&needle)? + needle.len();
    at = skip_ws(object, at);
    if object.as_bytes().get(at) != Some(&b':') {
        return None;
    }
    at = skip_ws(object, at + 1);
    let bytes = object.as_bytes();
    let start = at;
    if bytes.get(at) == Some(&b'-') {
        at += 1;
    }
    let digits = at;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        at += 1;
    }
    if at == digits {
        return None;
    }
    object[start..at].parse().ok()
}

fn field_strs(object: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(mut at) = object.find(&needle) else {
        return Vec::new();
    };
    at += needle.len();
    at = skip_ws(object, at);
    if object.as_bytes().get(at) != Some(&b':') {
        return Vec::new();
    }
    at = skip_ws(object, at + 1);
    if object.as_bytes().get(at) != Some(&b'[') {
        return Vec::new();
    }
    at += 1;
    let bytes = object.as_bytes();
    let mut items = Vec::new();
    while at < bytes.len() {
        at = skip_ws(object, at);
        match bytes.get(at) {
            Some(b']') => break,
            Some(b'"') => match json_string_at(object, at) {
                Some((item, next)) => {
                    items.push(item);
                    at = next;
                }
                None => break,
            },
            Some(b',') => at += 1,
            _ => break,
        }
    }
    items
}

/// Return the index just after the object that starts at `at`.
fn object_end(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let mut index = at;
    let mut depth = 0usize;
    let mut in_string = false;
    while index < bytes.len() {
        let ch = bytes[index];
        if in_string {
            if ch == b'\\' {
                index += 2;
                continue;
            }
            if ch == b'"' {
                in_string = false;
            }
        } else if ch == b'"' {
            in_string = true;
        } else if ch == b'{' {
            depth += 1;
        } else if ch == b'}' {
            depth -= 1;
            if depth == 0 {
                return index + 1;
            }
        }
        index += 1;
    }
    index
}

fn case_objects(corpus: &str) -> Vec<String> {
    let Some(mut at) = corpus.find("\"cases\"") else {
        return Vec::new();
    };
    at += 7;
    at = skip_ws(corpus, at);
    if corpus.as_bytes().get(at) != Some(&b':') {
        return Vec::new();
    }
    at = skip_ws(corpus, at + 1);
    if corpus.as_bytes().get(at) != Some(&b'[') {
        return Vec::new();
    }
    at += 1;
    let bytes = corpus.as_bytes();
    let mut objects = Vec::new();
    loop {
        at = skip_ws(corpus, at);
        if bytes.get(at) == Some(&b',') {
            at = skip_ws(corpus, at + 1);
        }
        match bytes.get(at) {
            Some(b']') | None => break,
            Some(b'{') => {
                let end = object_end(corpus, at);
                objects.push(corpus[at..end].to_string());
                at = end;
            }
            _ => break,
        }
    }
    objects
}

fn page_paths(page: &str) -> Vec<String> {
    let Some(mut at) = page.find("\"items\"") else {
        return Vec::new();
    };
    at += 7;
    at = skip_ws(page, at);
    if page.as_bytes().get(at) != Some(&b':') {
        return Vec::new();
    }
    at = skip_ws(page, at + 1);
    if page.as_bytes().get(at) != Some(&b'[') {
        return Vec::new();
    }
    at += 1;
    let bytes = page.as_bytes();
    let mut paths = Vec::new();
    while at < bytes.len() {
        at = skip_ws(page, at);
        match bytes.get(at) {
            Some(b']') => break,
            Some(b'{') => {
                let end = object_end(page, at);
                if let Some(path) = field_str(&page[at..end], "path") {
                    paths.push(path);
                }
                at = end;
            }
            Some(b',') => at += 1,
            _ => break,
        }
    }
    paths
}

// ---------------------------------------------------------------------------
// base64 + SHA-256
// ---------------------------------------------------------------------------

fn base64_decode(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut quartet = [0u8; 4];
    let mut count = 0;
    for ch in text.bytes() {
        if ch == b'=' || ch == b'\n' || ch == b'\r' || ch == b' ' {
            continue;
        }
        let value = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Vec::new(),
        };
        quartet[count] = value;
        count += 1;
        if count == 4 {
            out.push((quartet[0] << 2) | (quartet[1] >> 4));
            out.push(((quartet[1] & 0x0f) << 4) | (quartet[2] >> 2));
            out.push(((quartet[2] & 0x03) << 6) | quartet[3]);
            count = 0;
        }
    }
    if count == 2 {
        out.push((quartet[0] << 2) | (quartet[1] >> 4));
    } else if count == 3 {
        out.push((quartet[0] << 2) | (quartet[1] >> 4));
        out.push(((quartet[1] & 0x0f) << 4) | (quartet[2] >> 2));
    }
    out
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_hex(data: &[u8]) -> String {
    let mut message = data.to_vec();
    // SHA-2 appends the message length in BITS, not bytes.
    let bits = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());

    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    for chunk in message.chunks(64) {
        let mut schedule = [0u32; 64];
        for (index, word) in schedule.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                chunk[index * 4],
                chunk[index * 4 + 1],
                chunk[index * 4 + 2],
                chunk[index * 4 + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = schedule[index - 15].rotate_right(7)
                ^ schedule[index - 15].rotate_right(18)
                ^ (schedule[index - 15] >> 3);
            let s1 = schedule[index - 2].rotate_right(17)
                ^ schedule[index - 2].rotate_right(19)
                ^ (schedule[index - 2] >> 10);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ (!e & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choose)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(schedule[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    let mut hex = String::with_capacity(64);
    for word in state {
        hex.push_str(&format!("{word:08x}"));
    }
    hex
}

// ---------------------------------------------------------------------------
// loopback HTTP client for the fixture's control channel
// ---------------------------------------------------------------------------

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

fn http_post(base: &str, route: &str, body: &[u8]) -> Option<HttpResponse> {
    let authority = base.strip_prefix("http://")?;
    let authority = authority.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let mut stream = TcpStream::connect((host, port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(30))).ok();
    let header = format!(
        "POST {route} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: \
         application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).ok()?;
    stream.write_all(body).ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let split = raw.windows(4).position(|window| window == b"\r\n\r\n")? + 4;
    let status = std::str::from_utf8(&raw[..split])
        .ok()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some(HttpResponse {
        status,
        body: raw[split..].to_vec(),
    })
}

// ---------------------------------------------------------------------------
// the frozen report document
// ---------------------------------------------------------------------------

struct CaseEntry {
    id: String,
    status: String,
    detail: String,
    code: Option<String>,
}

struct Report {
    language: String,
    platform: String,
    wrapper_version: String,
    core_version: String,
    cases: Vec<CaseEntry>,
    hashes: Vec<(String, String)>,
    list_order: Vec<String>,
    messages: Vec<(String, String)>,
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => out.push(other),
        }
    }
    out
}

impl Report {
    fn add(&mut self, id: &str, status: &str, detail: &str, code: Option<&str>) {
        if self.cases.len() >= MAX_CASES {
            return;
        }
        self.cases.push(CaseEntry {
            id: id.to_string(),
            status: status.to_string(),
            detail: detail.to_string(),
            code: code.map(str::to_string),
        });
    }

    fn hash(&mut self, path: &str, hex: &str) {
        if let Some(slot) = self.hashes.iter_mut().find(|(known, _)| known == path) {
            slot.1 = hex.to_string();
            return;
        }
        if self.hashes.len() < MAX_HASHES {
            self.hashes.push((path.to_string(), hex.to_string()));
        }
    }

    fn message(&mut self, name: &str, text: &str) {
        if let Some(slot) = self.messages.iter_mut().find(|(known, _)| known == name) {
            slot.1 = text.to_string();
            return;
        }
        if self.messages.len() < MAX_MESSAGES {
            self.messages.push((name.to_string(), text.to_string()));
        }
    }

    fn write(&self, path: &Path) -> std::io::Result<()> {
        let mut out = String::with_capacity(16 * 1024);
        out.push_str("{\n  \"schema\": 1,\n");
        out.push_str(&format!(
            "  \"platform\": \"{}\",\n  \"language\": \"{}\",\n",
            json_escape(&self.platform),
            json_escape(&self.language)
        ));
        out.push_str(&format!(
            "  \"wrapper_version\": \"{}\",\n  \"core_version\": \"{}\",\n",
            json_escape(&self.wrapper_version),
            json_escape(&self.core_version)
        ));
        out.push_str("  \"cases\": [\n");
        for (index, entry) in self.cases.iter().enumerate() {
            out.push_str(&format!(
                "    {{\"id\": \"{}\", \"status\": \"{}\", \"detail\": \"{}\"{}}}",
                json_escape(&entry.id),
                entry.status,
                json_escape(&entry.detail),
                match &entry.code {
                    Some(code) => format!(", \"code\": \"{code}\""),
                    None => String::new(),
                }
            ));
            out.push_str(if index + 1 < self.cases.len() {
                ",\n"
            } else {
                "\n"
            });
        }
        out.push_str("  ],\n  \"hashes\": {\n");
        for (index, (hash_path, digest)) in self.hashes.iter().enumerate() {
            out.push_str(&format!(
                "    \"{}\": \"{}\"{}\n",
                json_escape(hash_path),
                digest,
                if index + 1 < self.hashes.len() {
                    ","
                } else {
                    ""
                }
            ));
        }
        out.push_str("  },\n  \"list_order\": [");
        for (index, item) in self.list_order.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("\"{}\"", json_escape(item)));
        }
        out.push_str("],\n  \"error_codes\": {\n");
        for (index, (name, text)) in self.messages.iter().enumerate() {
            out.push_str(&format!(
                "    \"{}\": \"{}\"{}\n",
                json_escape(name),
                json_escape(text),
                if index + 1 < self.messages.len() {
                    ","
                } else {
                    ""
                }
            ));
        }
        out.push_str("  }\n}\n");

        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(path, out)
    }
}

// ---------------------------------------------------------------------------
// status subsystem (the core may call back from a worker thread)
// ---------------------------------------------------------------------------

static STATUS_COUNT: AtomicI32 = AtomicI32::new(0);
// -1 marks an unwritten slot so a partially delivered batch can never be
// mistaken for an idle (0) event.
static STATUS_KINDS: [AtomicI32; MAX_STATUS] = [const { AtomicI32::new(-1) }; MAX_STATUS];

unsafe extern "C" fn status_callback(_user: *mut c_void, event: *const kd::kd_status_event) {
    if event.is_null() {
        return;
    }
    let slot = STATUS_COUNT.fetch_add(1, Ordering::SeqCst);
    if slot >= 0 && (slot as usize) < MAX_STATUS {
        STATUS_KINDS[slot as usize].store((*event).kind, Ordering::SeqCst);
    }
}

fn status_reset() {
    STATUS_COUNT.store(0, Ordering::SeqCst);
    for slot in STATUS_KINDS.iter() {
        slot.store(-1, Ordering::SeqCst);
    }
}

fn status_seen() -> i32 {
    STATUS_COUNT.load(Ordering::SeqCst)
}

fn status_kind_name(kind: i32) -> &'static str {
    match kind {
        0 => "idle",
        1 => "syncing",
        2 => "progress",
        3 => "error",
        4 => "auth_required",
        _ => "unknown",
    }
}

// ---------------------------------------------------------------------------
// environment and fixture controls
// ---------------------------------------------------------------------------

struct Env<'a> {
    api: &'a Api,
    dav: String,
    control: String,
    corpus: String,
    report: Report,
    detail: String,
    code: String,
}

impl<'a> Env<'a> {
    fn ctl(&self, route: &str, body: &[u8]) -> Option<HttpResponse> {
        http_post(&self.control, route, body)
    }

    fn ctl_simple(&self, route: &str) -> bool {
        self.ctl(route, &[])
            .map(|res| res.status == 200)
            .unwrap_or(false)
    }

    fn scratch(&self, name: &str) -> PathBuf {
        let base = std::env::var_os("TEMP")
            .or_else(|| std::env::var_os("TMPDIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let dir = base
            .join("KylinDriver")
            .join("samples")
            .join(&self.report.language)
            .join(format!("{name}-{stamp}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn new_client_dir(&self, dir: &Path) -> (*mut kd::kd_client, i32) {
        let text = cstr(&dir.to_string_lossy());
        let mut config: kd::kd_client_config = unsafe { std::mem::zeroed() };
        config.data_dir = text.as_ptr();
        config.interval_ms = 0;
        config.log_level = 0;
        let mut out: *mut kd::kd_client = std::ptr::null_mut();
        let code = call!(self.api.client_new, &config, &mut out);
        (out, code)
    }

    fn new_client(&self, name: &str) -> (*mut kd::kd_client, i32) {
        let dir = self.scratch(name);
        self.new_client_dir(&dir)
    }

    fn connect(&self, client: *mut kd::kd_client, password: &str) -> (*mut kd::kd_provider, i32) {
        let kind = cstr("webdav");
        let label = cstr("Sample DAV");
        let endpoint = cstr(&self.dav);
        let username = cstr(USER);
        let secret = cstr(password);
        let request = kd::kd_connect_request {
            kind: kind.as_ptr(),
            label: label.as_ptr(),
            endpoint: endpoint.as_ptr(),
            username: username.as_ptr(),
            password: secret.as_ptr(),
        };
        let mut out: *mut kd::kd_provider = std::ptr::null_mut();
        let code = call!(self.api.provider_connect, client, &request, &mut out);
        (out, code)
    }

    fn connect_default(&self, client: *mut kd::kd_client) -> (*mut kd::kd_provider, i32) {
        self.connect(client, PASSWORD)
    }

    fn get_exact(
        &self,
        client: *mut kd::kd_client,
        provider: *mut kd::kd_provider,
        path: &str,
    ) -> (i32, Vec<u8>) {
        let text = cstr(path);
        let mut needed = 0u64;
        let code = call!(
            self.api.get,
            client,
            provider,
            text.as_ptr(),
            std::ptr::null_mut::<u8>(),
            0,
            &mut needed
        );
        if code != kd::KD_E_BUFFER_TOO_SMALL {
            return (code, Vec::new());
        }
        let mut buffer = vec![0u8; needed as usize + 1];
        let mut got = 0u64;
        let code = call!(
            self.api.get,
            client,
            provider,
            text.as_ptr(),
            buffer.as_mut_ptr(),
            needed,
            &mut got
        );
        if code != kd::KD_OK {
            return (code, Vec::new());
        }
        buffer.truncate(got as usize);
        (kd::KD_OK, buffer)
    }

    fn list_paths(
        &self,
        client: *mut kd::kd_client,
        provider: *mut kd::kd_provider,
        prefix: &str,
    ) -> (i32, Vec<String>) {
        let text = cstr(prefix);
        let mut page: kd::kd_list_page = unsafe { std::mem::zeroed() };
        let mut needed = 0u32;
        let code = call!(
            self.api.list,
            client,
            provider,
            text.as_ptr(),
            &mut page,
            std::ptr::null_mut::<c_char>(),
            0,
            &mut needed
        );
        if code != kd::KD_E_BUFFER_TOO_SMALL {
            return (code, Vec::new());
        }
        let mut buffer = vec![0u8; needed as usize + 1];
        let code = call!(
            self.api.list,
            client,
            provider,
            text.as_ptr(),
            &mut page,
            buffer.as_mut_ptr() as *mut c_char,
            needed,
            &mut needed
        );
        if code != kd::KD_OK {
            return (code, Vec::new());
        }
        let json = String::from_utf8_lossy(&buffer[..needed as usize]).into_owned();
        (kd::KD_OK, page_paths(&json))
    }

    fn remote_bytes(&self, path: &str) -> Option<Vec<u8>> {
        let res = self.ctl("/bytes", path.as_bytes())?;
        if res.status != 200 {
            return None;
        }
        Some(res.body)
    }

    fn remote_equals(&self, path: &str, data: &[u8]) -> bool {
        self.remote_bytes(path)
            .map(|remote| remote == data)
            .unwrap_or(false)
    }

    fn remote_exists(&self, path: &str) -> bool {
        self.ctl("/etag", path.as_bytes())
            .map(|res| res.status == 200)
            .unwrap_or(false)
    }

    fn wait_remote(
        &self,
        client: *mut kd::kd_client,
        provider: *mut kd::kd_provider,
        path: &str,
        data: &[u8],
        timeout_s: f64,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_s);
        while Instant::now() < deadline {
            if call!(self.api.sync, client, provider, std::ptr::null()) != kd::KD_OK {
                return false;
            }
            if self.remote_equals(path, data) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    }

    fn wait_remote_absent(
        &self,
        client: *mut kd::kd_client,
        provider: *mut kd::kd_provider,
        path: &str,
        timeout_s: f64,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_s);
        while Instant::now() < deadline {
            if call!(self.api.sync, client, provider, std::ptr::null()) != kd::KD_OK {
                return false;
            }
            if !self.remote_exists(path) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    }

    fn wait_queue_zero(&self, client: *mut kd::kd_client, timeout_s: f64) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_s);
        while Instant::now() < deadline {
            let mut pending = 0u32;
            let mut oldest = 0u64;
            if call!(self.api.queue_stats, client, &mut pending, &mut oldest) == kd::KD_OK
                && pending == 0
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    }

    fn wait_get(
        &self,
        client: *mut kd::kd_client,
        provider: *mut kd::kd_provider,
        path: &str,
        want: &[u8],
        timeout_s: f64,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_s);
        while Instant::now() < deadline {
            if call!(self.api.sync, client, provider, std::ptr::null()) != kd::KD_OK {
                return false;
            }
            let (code, got) = self.get_exact(client, provider, path);
            if code == kd::KD_OK && got == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    }

    fn sync_restore(&self, client: *mut kd::kd_client, provider: *mut kd::kd_provider) -> i32 {
        let options = kd::kd_sync_options {
            restore_probe: true,
        };
        call!(self.api.sync, client, provider, &options)
    }

    fn put_reach(
        &self,
        client: *mut kd::kd_client,
        provider: *mut kd::kd_provider,
        path: &str,
        data: &[u8],
        timeout_s: f64,
    ) -> bool {
        let text = cstr(path);
        if call!(
            self.api.put,
            client,
            provider,
            text.as_ptr(),
            data.as_ptr(),
            data.len() as u64
        ) != kd::KD_OK
        {
            return false;
        }
        self.wait_remote(client, provider, path, data, timeout_s)
    }

    fn record_hash(&mut self, path: &str, data: &[u8]) {
        let digest = sha256_hex(data);
        self.report.hash(path, &digest);
    }

    fn record_message(&mut self, code: i32, text: &str) {
        self.report.message(error_name(code), text);
    }

    fn set_code(&mut self, code: i32) {
        self.code = error_name(code).to_string();
    }

    fn case_object(&self, id: &str) -> Option<String> {
        case_objects(&self.corpus)
            .into_iter()
            .find(|object| field_str(object, "id").as_deref() == Some(id))
    }

    fn case_payload(object: &str) -> Vec<u8> {
        if let Some(text) = field_str(object, "payload_utf8") {
            return text.into_bytes();
        }
        if let Some(encoded) = field_str(object, "payload_base64") {
            return base64_decode(&encoded);
        }
        b"x".to_vec()
    }

    fn storage_inner(
        &mut self,
        client: *mut kd::kd_client,
        provider: *mut kd::kd_provider,
        put_object: &str,
        digest_object: &str,
    ) -> Result<(), String> {
        let payload = Self::case_payload(put_object);
        let path = field_str(put_object, "path").ok_or("corpus payload is unreadable")?;
        if !self.put_reach(client, provider, &path, &payload, 30.0) {
            return Err(format!("put never reached the provider: {path}"));
        }
        let (code, data) = self.get_exact(client, provider, &path);
        if code != kd::KD_OK || data != payload {
            return Err(format!("roundtrip bytes differ for {path}"));
        }
        let expected_hash = field_str(digest_object, "sha256").unwrap_or_default();
        let expected_size = field_num(digest_object, "size");
        let digest = sha256_hex(&data);
        if !expected_hash.is_empty() && digest != expected_hash {
            return Err(format!("sha256 mismatch for {path}"));
        }
        if let Some(size) = expected_size {
            if data.len() as i64 != size {
                return Err(format!(
                    "get reported {} bytes, expected {}",
                    data.len(),
                    size
                ));
            }
        }
        if !self.remote_equals(&path, &payload) {
            return Err(format!("provider did not store {path} byte-identically"));
        }
        self.record_hash(&path, &data);
        self.detail = format!("{}: {} bytes, sha256 ok", path, data.len());
        Ok(())
    }

    fn storage_case(&mut self, put_object: &str, digest_object: &str) -> bool {
        let mut client: *mut kd::kd_client = std::ptr::null_mut();
        let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
        let outcome = (|| -> Result<(), String> {
            if !self.ctl_simple("/reset") {
                return Err("setup failed".into());
            }
            let case_name = format!(
                "storage-{}",
                field_str(put_object, "id").unwrap_or_else(|| "case".to_string())
            );
            let (created, code) = self.new_client(&case_name);
            if code != kd::KD_OK {
                return Err("setup failed".into());
            }
            client = created;
            let (connected, code) = self.connect_default(client);
            if code != kd::KD_OK {
                return Err("connect failed".into());
            }
            provider = connected;
            self.storage_inner(client, provider, put_object, digest_object)
        })();
        if !provider.is_null() {
            call!(self.api.provider_free, provider);
        }
        if !client.is_null() {
            call!(self.api.client_free, client);
        }
        match outcome {
            Ok(()) => false,
            Err(message) => {
                self.detail = message;
                true
            }
        }
    }

    fn storage_ref(&mut self, put_id: &str, digest_id: &str) -> bool {
        let put_object = self.case_object(put_id);
        let digest_object = self.case_object(digest_id);
        match (put_object, digest_object) {
            (Some(put_object), Some(digest_object)) => {
                self.storage_case(&put_object, &digest_object)
            }
            _ => {
                self.detail = format!("corpus lacks {put_id} / {digest_id}");
                true
            }
        }
    }

    fn put_corpus(
        &mut self,
        client: *mut kd::kd_client,
        provider: *mut kd::kd_provider,
        id: &str,
    ) -> bool {
        let Some(object) = self.case_object(id) else {
            return false;
        };
        let Some(path) = field_str(&object, "path") else {
            return false;
        };
        let data = Self::case_payload(&object);
        if !self.put_reach(client, provider, &path, &data, 30.0) {
            return false;
        }
        self.record_hash(&path, &data);
        true
    }

    fn list_case_check(
        &mut self,
        client: *mut kd::kd_client,
        provider: *mut kd::kd_provider,
        case_id: &str,
        wanted_out: Option<&mut Vec<String>>,
    ) -> bool {
        let Some(object) = self.case_object(case_id) else {
            self.detail = format!("corpus lacks {case_id}");
            return false;
        };
        let prefix = field_str(&object, "path").unwrap_or_default();
        let wanted = field_strs(&object, "expected_paths");
        let (code, got) = self.list_paths(client, provider, &prefix);
        if code != kd::KD_OK {
            self.detail = format!("kd_list('{prefix}') failed");
            return false;
        }
        if wanted.len() != got.len() {
            self.detail = format!(
                "kd_list('{prefix}') returned {} paths, expected {}",
                got.len(),
                wanted.len()
            );
            return false;
        }
        for (want, actual) in wanted.iter().zip(got.iter()) {
            if want != actual {
                self.detail =
                    format!("kd_list('{prefix}') item differs: '{actual}', expected '{want}'");
                return false;
            }
        }
        if let Some(out) = wanted_out {
            out.extend(got);
        }
        true
    }
}

// ---------------------------------------------------------------------------
// XE cases (return true on failure, mirroring the C runner)
// ---------------------------------------------------------------------------

fn xe01(env: &mut Env) -> bool {
    let version = call!(env.api.version);
    if version != 0x0000_0100 {
        env.detail = format!("kd_version is 0x{version:08x}, expected 0x00000100");
        return true;
    }
    if env.api.symbols != 24 {
        env.detail = format!("{} of 24 core symbols resolved", env.api.symbols);
        return true;
    }
    for code in 0..=12 {
        let pointer = call!(env.api.error_message, code);
        if pointer.is_null() {
            env.detail = format!("kd_error_message({code}) is null");
            return true;
        }
        let text = unsafe { CStr::from_ptr(pointer) }
            .to_string_lossy()
            .into_owned();
        if text.is_empty() {
            env.detail = format!("kd_error_message({code}) is empty");
            return true;
        }
        env.record_message(code, &text);
    }
    env.detail = format!("abi 0x{version:08x}, 24 symbols, 13 error texts");
    false
}

fn xe02(env: &mut Env) -> bool {
    let (client, code) = env.new_client("xe02");
    if code != kd::KD_OK || client.is_null() {
        env.detail = "kd_client_new did not create a client".into();
        return true;
    }
    call!(env.api.client_free, client);
    call!(env.api.client_free, std::ptr::null_mut::<kd::kd_client>());
    let mut rejected: *mut kd::kd_client = std::ptr::null_mut();
    let code = call!(
        env.api.client_new,
        std::ptr::null::<kd::kd_client_config>(),
        &mut rejected
    );
    if code != kd::KD_E_INVALID_ARG {
        env.detail = "kd_client_new(null config) was not typed".into();
        return true;
    }
    env.detail = "create/free ok; null config typed; null free safe".into();
    false
}

fn xe03(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        let (created, code) = env.new_client("xe03");
        if code != kd::KD_OK {
            return Err("kd_client_new failed".into());
        }
        client = created;
        let mut count = 0u32;
        if call!(env.api.provider_count, client, &mut count) != kd::KD_OK || count != 5 {
            return Err(format!("kd_provider_count is {count}, expected 5"));
        }
        let mut has_webdav = false;
        for index in 0..count {
            let mut info: kd::kd_provider_info = unsafe { std::mem::zeroed() };
            if call!(env.api.provider_info_get, client, index, &mut info) != kd::KD_OK {
                return Err(format!("kd_provider_info_get({index}) failed"));
            }
            if array_text(&info.kind).is_empty()
                || array_text(&info.label).is_empty()
                || array_text(&info.display_name).is_empty()
            {
                return Err(format!("provider {index} has an empty field"));
            }
            if array_text(&info.kind) == "webdav" {
                has_webdav = true;
                if !info.available {
                    return Err("webdav is compiled in but reported unavailable".into());
                }
            }
        }
        if !has_webdav {
            return Err("webdav is missing from the registry".into());
        }
        Ok(format!("{count} providers, webdav available"))
    })();
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe04(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        let (created, code) = env.new_client("xe04");
        if code != kd::KD_OK {
            return Err("kd_client_new failed".into());
        }
        client = created;
        let mut probe: kd::kd_probe_result = unsafe { std::mem::zeroed() };
        if call!(
            env.api.provider_probe,
            client,
            cstr("webdav").as_ptr(),
            &mut probe
        ) != kd::KD_OK
            || !probe.available
        {
            return Err(format!(
                "webdav probe reported unavailable: {}",
                array_text(&probe.detail)
            ));
        }
        let mut unknown: kd::kd_probe_result = unsafe { std::mem::zeroed() };
        let kind = cstr("not-a-provider");
        let code = call!(env.api.provider_probe, client, kind.as_ptr(), &mut unknown);
        if code != kd::KD_E_INVALID_ARG && code != kd::KD_E_PROVIDER_UNAVAILABLE {
            return Err(format!(
                "unknown provider returned {code}, expected a typed error"
            ));
        }
        Ok(format!("webdav available; unknown kind typed ({code})"))
    })();
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe05(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (created, code) = env.new_client("xe05");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        client = created;
        let (connected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("connect with the right password failed".into());
        }
        provider = connected;
        if call!(env.api.provider_disconnect, client, provider) != kd::KD_OK {
            return Err("kd_provider_disconnect failed".into());
        }
        provider = std::ptr::null_mut();

        let (wrong, code) = env.connect(client, "wrong-password");
        if !wrong.is_null() {
            call!(env.api.provider_free, wrong);
        }
        if code != kd::KD_E_AUTH_REQUIRED {
            return Err(format!(
                "wrong credentials returned {code}, expected {}",
                kd::KD_E_AUTH_REQUIRED
            ));
        }
        if env.remote_bytes("notes/hello.txt").is_some() {
            return Err("wrong credentials still wrote to the provider".into());
        }
        let (reconnected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("reconnect after a bad attempt failed".into());
        }
        provider = reconnected;
        Ok("verified connect/disconnect ok; wrong password typed; nothing persisted".into())
    })();
    if !provider.is_null() {
        call!(env.api.provider_free, provider);
    }
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe06(env: &mut Env) -> bool {
    env.storage_ref("XLANG-PUT-1", "XLANG-GET-1")
}

fn xe07(env: &mut Env) -> bool {
    env.storage_ref("XLANG-PUT-2", "XLANG-GET-2")
}

fn xe08(env: &mut Env) -> bool {
    env.storage_ref("XLANG-PUT-3", "XLANG-PUT-3")
}

fn xe09(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        let object = env
            .case_object("XLANG-PUT-1")
            .ok_or("corpus lacks XLANG-PUT-1")?;
        let path = field_str(&object, "path").ok_or("corpus lacks XLANG-PUT-1")?;
        let payload = Env::case_payload(&object);
        let size = field_num(&object, "size").ok_or("corpus lacks XLANG-PUT-1")?;
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (created, code) = env.new_client("xe09");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        client = created;
        let (connected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        provider = connected;
        if !env.put_reach(client, provider, &path, &payload, 30.0) {
            return Err("put never reached the provider".into());
        }
        let mut buffer = vec![0u8; size as usize + 16];
        let text = cstr(&path);

        let mut needed = 0u64;
        let code = call!(
            env.api.get,
            client,
            provider,
            text.as_ptr(),
            std::ptr::null_mut::<u8>(),
            0,
            &mut needed
        );
        if code != kd::KD_E_BUFFER_TOO_SMALL || needed as i64 != size {
            return Err(format!(
                "cap 0 returned {}/{} bytes, expected BUFFER_TOO_SMALL/{}",
                error_name(code),
                needed,
                size
            ));
        }
        needed = 0;
        let code = call!(
            env.api.get,
            client,
            provider,
            text.as_ptr(),
            buffer.as_mut_ptr(),
            size as u64,
            &mut needed
        );
        if code != kd::KD_OK || needed as i64 != size || buffer[..size as usize] != payload[..] {
            return Err("exact-capacity read failed".into());
        }
        needed = 0;
        let code = call!(
            env.api.get,
            client,
            provider,
            text.as_ptr(),
            buffer.as_mut_ptr(),
            size as u64 + 8,
            &mut needed
        );
        if code != kd::KD_OK || needed as i64 != size || buffer[..size as usize] != payload[..] {
            return Err("padded-capacity read was not byte-identical".into());
        }
        let short = (size as u64).saturating_sub(1);
        if size > 0 {
            needed = 0;
            let code = call!(
                env.api.get,
                client,
                provider,
                text.as_ptr(),
                buffer.as_mut_ptr(),
                short,
                &mut needed
            );
            if code != kd::KD_E_BUFFER_TOO_SMALL || needed as i64 != size {
                return Err(
                    "a short buffer did not return BUFFER_TOO_SMALL with the exact length".into(),
                );
            }
        }
        Ok(format!("cap 0/{}/{}/{} all behaved", size, size + 8, short))
    })();
    if !provider.is_null() {
        call!(env.api.provider_free, provider);
    }
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe10(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (created, code) = env.new_client("xe10");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        client = created;
        let (connected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        provider = connected;
        if !env.put_corpus(client, provider, "XLANG-PUT-1")
            || !env.put_corpus(client, provider, "XLANG-PUT-2")
            || !env.put_corpus(client, provider, "XLANG-PUT-3")
        {
            return Err("corpus writes failed".into());
        }
        let mut root = Vec::new();
        if !env.list_case_check(client, provider, "XLANG-LIST-1", Some(&mut root)) {
            return Err(env.detail.clone());
        }
        if !env.list_case_check(client, provider, "XLANG-LIST-2", None) {
            return Err(env.detail.clone());
        }
        if env.report.list_order.is_empty() {
            env.report.list_order = root;
        }
        Ok("root and notes listings match the corpus".into())
    })();
    if !provider.is_null() {
        call!(env.api.provider_free, provider);
    }
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe11(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        let delete_object = env
            .case_object("XLANG-DELETE-1")
            .ok_or("corpus lacks the delete/error paths")?;
        let missing_object = env
            .case_object("XLANG-ERR-1")
            .ok_or("corpus lacks the delete/error paths")?;
        let blob =
            field_str(&delete_object, "path").ok_or("corpus lacks the delete/error paths")?;
        let missing =
            field_str(&missing_object, "path").ok_or("corpus lacks the delete/error paths")?;
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (created, code) = env.new_client("xe11");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        client = created;
        let (connected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        provider = connected;
        if !env.put_corpus(client, provider, "XLANG-PUT-1")
            || !env.put_corpus(client, provider, "XLANG-PUT-2")
            || !env.put_corpus(client, provider, "XLANG-PUT-3")
        {
            return Err("corpus writes failed".into());
        }
        let text = cstr(&blob);
        if call!(env.api.delete, client, provider, text.as_ptr()) != kd::KD_OK {
            return Err("kd_delete failed".into());
        }
        if !env.wait_remote_absent(client, provider, &blob, 20.0) {
            return Err("remote delete never reached the provider".into());
        }
        let (code, _) = env.get_exact(client, provider, &blob);
        if code != kd::KD_E_NOT_FOUND {
            return Err(format!(
                "get after delete returned {}, expected {}",
                error_name(code),
                error_name(kd::KD_E_NOT_FOUND)
            ));
        }
        let (code, _) = env.get_exact(client, provider, &missing);
        if code != kd::KD_E_NOT_FOUND {
            return Err(format!(
                "get missing returned {}, expected {}",
                error_name(code),
                error_name(kd::KD_E_NOT_FOUND)
            ));
        }
        let (code, root) = env.list_paths(client, provider, "");
        if code != kd::KD_OK {
            return Err("listing after delete failed".into());
        }
        if root.iter().any(|path| path == &blob) {
            return Err("deleted object is still listed".into());
        }
        env.set_code(kd::KD_E_NOT_FOUND);
        Ok("delete ok; post-delete and missing reads NOT_FOUND; list clean".into())
    })();
    if !provider.is_null() {
        call!(env.api.provider_free, provider);
    }
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe12(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        let traversal = field_str(
            &env.case_object("XLANG-ERR-2")
                .ok_or("corpus lacks the invalid-arg paths")?,
            "path",
        )
        .ok_or("corpus lacks the invalid-arg paths")?;
        let empty_path = field_str(
            &env.case_object("XLANG-ERR-3")
                .ok_or("corpus lacks the invalid-arg paths")?,
            "path",
        )
        .ok_or("corpus lacks the invalid-arg paths")?;
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (created, code) = env.new_client("xe12");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        client = created;
        let (connected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        provider = connected;

        let traversal_c = cstr(&traversal);
        let code = call!(
            env.api.put,
            client,
            provider,
            traversal_c.as_ptr(),
            b"x".as_ptr(),
            1
        );
        if code != kd::KD_E_INVALID_ARG {
            return Err(format!("put traversal returned {}", error_name(code)));
        }
        let (code, _) = env.get_exact(client, provider, &empty_path);
        if code != kd::KD_E_INVALID_ARG {
            return Err(format!("get empty path returned {}", error_name(code)));
        }
        let hello = cstr("notes/hello.txt");
        let mut needed = 0u64;
        let code = call!(
            env.api.get,
            client,
            provider,
            hello.as_ptr(),
            std::ptr::null_mut::<u8>(),
            64,
            &mut needed
        );
        if code != kd::KD_E_INVALID_ARG {
            return Err(format!(
                "get with a null buffer returned {}",
                error_name(code)
            ));
        }
        let code = call!(
            env.api.put,
            std::ptr::null_mut::<kd::kd_client>(),
            provider,
            hello.as_ptr(),
            b"x".as_ptr(),
            1
        );
        if code != kd::KD_E_INVALID_ARG {
            return Err(format!(
                "put with a null client returned {}",
                error_name(code)
            ));
        }
        if !env.put_corpus(client, provider, "XLANG-PUT-1") {
            return Err("client reuse after typed errors failed".into());
        }
        env.set_code(kd::KD_E_INVALID_ARG);
        Ok("traversal/empty/null buffer/null client typed; client still usable".into())
    })();
    if !provider.is_null() {
        call!(env.api.provider_free, provider);
    }
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe13(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        let object = env
            .case_object("XLANG-PUT-1")
            .ok_or("corpus lacks XLANG-PUT-1")?;
        let path = field_str(&object, "path").ok_or("corpus lacks XLANG-PUT-1")?;
        let data = Env::case_payload(&object);
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (created, code) = env.new_client("xe13");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        client = created;
        let (connected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        provider = connected;
        if !env.ctl_simple("/offline") {
            return Err("fixture went offline".into());
        }
        let text = cstr(&path);
        if call!(
            env.api.put,
            client,
            provider,
            text.as_ptr(),
            data.as_ptr(),
            data.len() as u64
        ) != kd::KD_OK
        {
            return Err("offline put failed".into());
        }
        let mut pending = 0u32;
        let mut oldest = 0u64;
        if call!(env.api.queue_stats, client, &mut pending, &mut oldest) != kd::KD_OK || pending < 1
        {
            return Err(format!(
                "offline put queued {pending} writes, expected >= 1"
            ));
        }
        if !env.ctl_simple("/online") {
            return Err("fixture stayed offline".into());
        }
        if env.sync_restore(client, provider) != kd::KD_OK {
            return Err("kd_sync after reconnect failed".into());
        }
        if !env.wait_queue_zero(client, 30.0) || !env.remote_equals(&path, &data) {
            return Err("queued write never flushed to the provider".into());
        }
        env.record_hash(&path, &data);
        Ok(format!(
            "queued {pending} while offline; flushed after reconnect"
        ))
    })();
    if !provider.is_null() {
        call!(env.api.provider_free, provider);
    }
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe14(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        let object = env
            .case_object("XLANG-PUT-1")
            .ok_or("corpus lacks XLANG-PUT-1")?;
        let path = field_str(&object, "path").ok_or("corpus lacks XLANG-PUT-1")?;
        let data = Env::case_payload(&object);
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (created, code) = env.new_client("xe14");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        client = created;
        let (connected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        provider = connected;

        let mut event: kd::kd_status_event = unsafe { std::mem::zeroed() };
        if call!(env.api.status_last, client, &mut event) != kd::KD_E_NOT_FOUND {
            return Err("kd_status_last before events did not return NOT_FOUND".into());
        }
        if call!(
            env.api.status_subscribe,
            client,
            Some(status_callback as unsafe extern "C" fn(*mut c_void, *const kd::kd_status_event)),
            std::ptr::null_mut::<c_void>()
        ) != kd::KD_OK
        {
            return Err("kd_status_subscribe failed".into());
        }
        let text = cstr(&path);
        let _ = call!(
            env.api.put,
            client,
            provider,
            text.as_ptr(),
            data.as_ptr(),
            data.len() as u64
        );
        let _ = call!(env.api.sync, client, provider, std::ptr::null());

        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline && status_seen() == 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
        let seen = status_seen();
        if seen <= 0 {
            return Err("sync emitted no status events".into());
        }
        let mut want_idle = false;
        let mut want_syncing = false;
        let count = seen.min(MAX_STATUS as i32);
        for index in 0..count as usize {
            let kind = STATUS_KINDS[index].load(Ordering::SeqCst);
            if kind == 0 {
                want_idle = true;
            }
            if kind == 1 {
                want_syncing = true;
            }
        }
        if !want_idle && !want_syncing {
            return Err("sync emitted neither idle nor syncing status events".into());
        }
        let mut retained: kd::kd_status_event = unsafe { std::mem::zeroed() };
        if call!(env.api.status_last, client, &mut retained) != kd::KD_OK {
            return Err("kd_status_last after events failed".into());
        }
        if retained.kind != 0 && retained.kind != 1 {
            return Err(format!(
                "kd_status_last retained {}, expected a sync lifecycle event",
                status_kind_name(retained.kind)
            ));
        }
        if call!(env.api.status_unsubscribe, client) != kd::KD_OK {
            return Err("kd_status_unsubscribe failed".into());
        }
        let delivered = status_seen();
        let _ = call!(env.api.sync, client, provider, std::ptr::null());
        std::thread::sleep(Duration::from_millis(500));
        if status_seen() != delivered {
            return Err("events were delivered after unsubscribe".into());
        }
        Ok(format!(
            "idle={} syncing={}; unsubscribe stopped delivery at {}",
            want_idle as i32, want_syncing as i32, delivered
        ))
    })();
    if !provider.is_null() {
        call!(env.api.provider_free, provider);
    }
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe15(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        let object = env
            .case_object("XLANG-PUT-1")
            .ok_or("corpus lacks XLANG-PUT-1")?;
        let path = field_str(&object, "path").ok_or("corpus lacks XLANG-PUT-1")?;
        let data = Env::case_payload(&object);
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (created, code) = env.new_client("xe15");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        client = created;
        let (connected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        provider = connected;

        let mut enabled = true;
        if call!(env.api.vault_status, client, provider, &mut enabled) != kd::KD_OK || enabled {
            return Err("vault reported enabled before enable".into());
        }
        let secret = cstr(PASSWORD);
        if call!(env.api.vault_enable, client, provider, secret.as_ptr()) != kd::KD_OK {
            return Err("kd_vault_enable failed".into());
        }
        let mut enabled = false;
        if call!(env.api.vault_status, client, provider, &mut enabled) != kd::KD_OK || !enabled {
            return Err("vault did not report enabled".into());
        }
        let text = cstr(&path);
        if call!(
            env.api.put,
            client,
            provider,
            text.as_ptr(),
            data.as_ptr(),
            data.len() as u64
        ) != kd::KD_OK
        {
            return Err("put under vault failed".into());
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut remote = None;
        while Instant::now() < deadline {
            let _ = call!(env.api.sync, client, provider, std::ptr::null());
            if let Some(bytes) = env.remote_bytes(&path) {
                remote = Some(bytes);
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let Some(remote) = remote else {
            return Err("sealed upload never reached the provider".into());
        };
        let plaintext = remote
            .windows("KylinDriver".len())
            .any(|window| window == b"KylinDriver")
            || remote == data;
        if plaintext {
            return Err("remote bytes are plaintext while the vault is enabled".into());
        }
        let (code, got) = env.get_exact(client, provider, &path);
        if code != kd::KD_OK || got != data {
            return Err("vault roundtrip bytes differ".into());
        }
        env.record_hash(&path, &data);
        if call!(env.api.vault_disable, client, provider, secret.as_ptr()) != kd::KD_OK {
            return Err("kd_vault_disable failed".into());
        }
        let mut enabled = true;
        if call!(env.api.vault_status, client, provider, &mut enabled) != kd::KD_OK || enabled {
            return Err("vault still reports enabled after disable".into());
        }
        if !env.wait_remote(client, provider, &path, &data, 30.0) {
            return Err("disable did not restore plaintext-at-rest".into());
        }
        Ok(format!(
            "ciphertext {} bytes, roundtrip exact, disable restored plaintext",
            remote.len()
        ))
    })();
    if !provider.is_null() {
        call!(env.api.provider_free, provider);
    }
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe16(env: &mut Env) -> bool {
    let path = "shared/notes.md";
    let alpha = b"alpha";
    let beta = b"beta";
    let gamma = b"gamma";
    let mut first: *mut kd::kd_client = std::ptr::null_mut();
    let mut second: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider_a: *mut kd::kd_provider = std::ptr::null_mut();
    let mut provider_b: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (client_a, code) = env.new_client("xe16-a");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        first = client_a;
        let (client_b, code) = env.new_client("xe16-b");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        second = client_b;
        let (a, code) = env.connect_default(first);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        provider_a = a;
        let (b, code) = env.connect_default(second);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        provider_b = b;

        let text = cstr(path);
        if call!(
            env.api.put,
            first,
            provider_a,
            text.as_ptr(),
            alpha.as_ptr(),
            alpha.len() as u64
        ) != kd::KD_OK
            || !env.wait_remote(first, provider_a, path, alpha, 20.0)
        {
            return Err("A's upload never reached the provider".into());
        }
        if call!(
            env.api.put,
            second,
            provider_b,
            text.as_ptr(),
            beta.as_ptr(),
            beta.len() as u64
        ) != kd::KD_OK
            || !env.wait_remote(second, provider_b, path, beta, 20.0)
        {
            return Err("B's upload never reached the provider".into());
        }
        if !env.wait_get(first, provider_a, path, beta, 20.0) {
            return Err("A never pulled B's newer write".into());
        }
        if call!(
            env.api.put,
            first,
            provider_a,
            text.as_ptr(),
            gamma.as_ptr(),
            gamma.len() as u64
        ) != kd::KD_OK
            || !env.wait_remote(first, provider_a, path, gamma, 20.0)
        {
            return Err("A's second upload never reached the provider".into());
        }
        if !env.wait_get(second, provider_b, path, gamma, 20.0) {
            return Err("B never pulled A's newer write".into());
        }
        env.record_hash(path, gamma);
        Ok("newer marker won in both directions (tie: local wins)".into())
    })();
    if !provider_a.is_null() {
        call!(env.api.provider_free, provider_a);
    }
    if !provider_b.is_null() {
        call!(env.api.provider_free, provider_b);
    }
    if !first.is_null() {
        call!(env.api.client_free, first);
    }
    if !second.is_null() {
        call!(env.api.client_free, second);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe17(env: &mut Env) -> bool {
    let queued_path = "notes/queued.txt";
    let queued = b"queued after restart\n";
    let mut first: *mut kd::kd_client = std::ptr::null_mut();
    let mut second: *mut kd::kd_client = std::ptr::null_mut();
    let mut third: *mut kd::kd_client = std::ptr::null_mut();
    let mut provider: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        let object = env
            .case_object("XLANG-PUT-1")
            .ok_or("corpus lacks XLANG-PUT-1")?;
        let path = field_str(&object, "path").ok_or("corpus lacks XLANG-PUT-1")?;
        let data = Env::case_payload(&object);
        if !env.ctl_simple("/reset") {
            return Err("fixture reset failed".into());
        }
        let directory = env.scratch("xe17");
        let (created, code) = env.new_client_dir(&directory);
        if code != kd::KD_OK {
            return Err("first client failed".into());
        }
        first = created;
        let (connected, code) = env.connect_default(first);
        if code != kd::KD_OK {
            return Err("initial write/sync failed".into());
        }
        provider = connected;
        let text = cstr(&path);
        if call!(
            env.api.put,
            first,
            provider,
            text.as_ptr(),
            data.as_ptr(),
            data.len() as u64
        ) != kd::KD_OK
            || !env.wait_remote(first, provider, &path, &data, 30.0)
        {
            return Err("initial write/sync failed".into());
        }
        call!(env.api.provider_free, provider);
        provider = std::ptr::null_mut();
        call!(env.api.client_free, first);
        first = std::ptr::null_mut();

        if !env.ctl_simple("/offline") {
            return Err("fixture went offline".into());
        }
        let (created, code) = env.new_client_dir(&directory);
        if code != kd::KD_OK {
            return Err("second client failed".into());
        }
        second = created;
        let (connected, code) = env.connect_default(second);
        if code != kd::KD_OK {
            return Err("offline reconnect failed".into());
        }
        provider = connected;
        let (code, got) = env.get_exact(second, provider, &path);
        if code != kd::KD_OK || got != data {
            return Err("offline read after restart did not return the synced bytes".into());
        }
        let queued_c = cstr(queued_path);
        if call!(
            env.api.put,
            second,
            provider,
            queued_c.as_ptr(),
            queued.as_ptr(),
            queued.len() as u64
        ) != kd::KD_OK
        {
            return Err("offline put after restart failed".into());
        }
        let mut pending = 0u32;
        let mut oldest = 0u64;
        if call!(env.api.queue_stats, second, &mut pending, &mut oldest) != kd::KD_OK || pending < 1
        {
            return Err("offline put after restart did not queue".into());
        }
        call!(env.api.provider_free, provider);
        provider = std::ptr::null_mut();
        call!(env.api.client_free, second);
        second = std::ptr::null_mut();

        if !env.ctl_simple("/online") {
            return Err("fixture stayed offline".into());
        }
        let (created, code) = env.new_client_dir(&directory);
        if code != kd::KD_OK {
            return Err("third client failed".into());
        }
        third = created;
        let (connected, code) = env.connect_default(third);
        if code != kd::KD_OK {
            return Err("third connect failed".into());
        }
        provider = connected;
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut drained = false;
        while Instant::now() < deadline {
            let _ = call!(env.api.sync, third, provider, std::ptr::null());
            let mut pending = 0u32;
            let mut oldest = 0u64;
            if call!(env.api.queue_stats, third, &mut pending, &mut oldest) == kd::KD_OK
                && pending == 0
                && env.remote_equals(queued_path, queued)
            {
                drained = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if !drained {
            return Err("queued write did not survive the restart and flush".into());
        }
        env.record_hash(queued_path, queued);
        Ok("offline read exact; queued write survived restart and flushed".into())
    })();
    if !provider.is_null() {
        call!(env.api.provider_free, provider);
    }
    for client in [first, second, third] {
        if !client.is_null() {
            call!(env.api.client_free, client);
        }
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe18(env: &mut Env) -> bool {
    let mut client: *mut kd::kd_client = std::ptr::null_mut();
    let mut handle: *mut kd::kd_provider = std::ptr::null_mut();
    let mut fresh: *mut kd::kd_provider = std::ptr::null_mut();
    let outcome = (|| -> Result<String, String> {
        if !env.ctl_simple("/reset") {
            return Err("setup failed".into());
        }
        let (created, code) = env.new_client("xe18");
        if code != kd::KD_OK {
            return Err("setup failed".into());
        }
        client = created;
        let (connected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("connect failed".into());
        }
        handle = connected;
        if call!(env.api.provider_disconnect, client, handle) != kd::KD_OK {
            return Err("kd_provider_disconnect failed".into());
        }
        handle = std::ptr::null_mut();
        let (reconnected, code) = env.connect_default(client);
        if code != kd::KD_OK {
            return Err("reconnect failed".into());
        }
        fresh = reconnected;
        call!(env.api.provider_free, fresh);
        fresh = std::ptr::null_mut();
        call!(
            env.api.provider_free,
            std::ptr::null_mut::<kd::kd_provider>()
        );

        let mut count = 0u32;
        if call!(env.api.provider_count, client, &mut count) != kd::KD_OK || count != 5 {
            return Err("provider registry count changed after handle free".into());
        }
        Ok("disconnect + fresh-free + free(null) safe; client alive".into())
    })();
    if !handle.is_null() {
        call!(env.api.provider_free, handle);
    }
    if !fresh.is_null() {
        call!(env.api.provider_free, fresh);
    }
    if !client.is_null() {
        call!(env.api.client_free, client);
    }
    match outcome {
        Ok(detail) => {
            env.detail = detail;
            false
        }
        Err(message) => {
            env.detail = message;
            true
        }
    }
}

fn xe19(env: &mut Env) -> bool {
    let mut recorded = 0;
    for code in 0..=12 {
        let first = call!(env.api.error_message, code);
        let second = call!(env.api.error_message, code);
        if first.is_null() {
            env.detail = format!("kd_error_message({code}) is null");
            return true;
        }
        let first_text = unsafe { CStr::from_ptr(first) }
            .to_string_lossy()
            .into_owned();
        if first_text.is_empty() {
            env.detail = format!("kd_error_message({code}) is empty");
            return true;
        }
        if second.is_null() {
            env.detail = format!("kd_error_message({code}) is null on the second read");
            return true;
        }
        let second_text = unsafe { CStr::from_ptr(second) }
            .to_string_lossy()
            .into_owned();
        if first_text != second_text {
            env.detail = format!("kd_error_message({code}) is not stable");
            return true;
        }
        env.record_message(code, &first_text);
        recorded += 1;
    }
    let _ = call!(env.api.error_message, 99);
    env.detail = format!("{recorded} stable texts; unknown code survived");
    false
}

fn xe20(env: &mut Env) -> bool {
    let root = env.scratch("xe20");
    let hidden = root.join("lib").join("libkylindriver-not-there");
    let capture = root.with_extension("stderr.txt");
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            env.detail = format!("cannot resolve this executable: {error}");
            return true;
        }
    };
    let output = Command::new(&exe)
        .arg("--probe-missing-library")
        .arg("--library")
        .arg(&hidden)
        .output();
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            env.detail = format!("cannot relaunch the sample: {error}");
            return true;
        }
    };
    let stderr_text = String::from_utf8_lossy(&output.stderr).into_owned();
    let _ = std::fs::write(&capture, &stderr_text);

    if output.status.code() != Some(2) {
        env.detail = format!(
            "hiding the library exited {:?}, expected 2: {}",
            output.status.code(),
            stderr_text
        );
        return true;
    }
    if !stderr_text.contains(&hidden.to_string_lossy().into_owned()) {
        env.detail = "the failure message did not name the library it looked for".into();
        return true;
    }
    let lib_dir = root.join("lib");
    if lib_dir.exists() {
        if let Ok(mut entries) = std::fs::read_dir(&lib_dir) {
            if entries.next().is_some() {
                env.detail = "a missing-library process still wrote content".into();
                return true;
            }
        }
    }
    env.detail = "exit 2; message names the hidden path".into();
    false
}

// ---------------------------------------------------------------------------
// corpus + runner
// ---------------------------------------------------------------------------

fn run_corpus(env: &mut Env) {
    if !env.ctl_simple("/reset") {
        env.report
            .add("OP-CORPUS", "fail", "op corpus setup failed", None);
        return;
    }
    let (mut client, code) = env.new_client("op-corpus");
    if code != kd::KD_OK {
        env.report
            .add("OP-CORPUS", "fail", "op corpus setup failed", None);
        return;
    }
    let (mut provider, code) = env.connect_default(client);
    if code != kd::KD_OK {
        env.report
            .add("OP-CORPUS", "fail", "op corpus setup failed", None);
        call!(env.api.client_free, client);
        return;
    }

    for object in case_objects(&env.corpus) {
        let id = field_str(&object, "id").unwrap_or_default();
        let op = field_str(&object, "op").unwrap_or_default();
        let path = field_str(&object, "path").unwrap_or_default();
        let expect = field_str(&object, "expect_error").unwrap_or_default();
        let code: i32;

        if op == "put" {
            let payload = Env::case_payload(&object);
            let text = cstr(&path);
            code = call!(
                env.api.put,
                client,
                provider,
                text.as_ptr(),
                payload.as_ptr(),
                payload.len() as u64
            );
            if code == kd::KD_OK {
                env.record_hash(&path, &payload);
            }
        } else if op == "get" {
            let (got_code, data) = env.get_exact(client, provider, &path);
            code = got_code;
            if code == kd::KD_OK {
                if let Some(expected_hash) = field_str(&object, "sha256") {
                    if !expected_hash.is_empty() && sha256_hex(&data) != expected_hash {
                        env.report.add(&id, "fail", "get sha256 mismatch", None);
                        continue;
                    }
                }
                env.record_hash(&path, &data);
            }
        } else if op == "list" {
            let (got_code, paths) = env.list_paths(client, provider, &path);
            code = got_code;
            if code == kd::KD_OK {
                let wanted = field_strs(&object, "expected_paths");
                if wanted != paths {
                    env.report.add(&id, "fail", "listing order differs", None);
                    continue;
                }
                if path.is_empty() && !paths.is_empty() && env.report.list_order.is_empty() {
                    env.report.list_order = paths.clone();
                }
            }
        } else if op == "delete" {
            let text = cstr(&path);
            code = call!(env.api.delete, client, provider, text.as_ptr());
        } else {
            env.report.add(&id, "fail", "unknown corpus op", None);
            continue;
        }

        if !expect.is_empty() {
            let typed = error_name(code);
            if code != kd::KD_OK && typed == expect {
                env.report
                    .add(&id, "pass", "typed error matched", Some(typed));
            } else {
                let detail = format!("expected {expect}, got {typed}");
                env.report.add(&id, "fail", &detail, None);
            }
        } else if code == kd::KD_OK {
            env.report
                .add(&id, "pass", "operation matched the corpus", None);
        } else {
            env.report.add(&id, "fail", "operation failed", None);
        }
    }

    env.wait_queue_zero(client, 20.0);
    call!(env.api.provider_free, provider);
    call!(env.api.client_free, client);
    client = std::ptr::null_mut();
    provider = std::ptr::null_mut();
    let _ = (client, provider);
}

fn run_e2e(env: &mut Env) {
    run_corpus(env);

    macro_rules! case {
        ($id:expr, $function:ident) => {{
            env.detail.clear();
            env.code.clear();
            status_reset();
            let failed = $function(env);
            let detail = env.detail.clone();
            let code = env.code.clone();
            if failed {
                env.report.add($id, "fail", &detail, None);
            } else if code.is_empty() {
                env.report.add($id, "pass", &detail, Some("KD_OK"));
            } else {
                env.report.add($id, "pass", &detail, Some(&code));
            }
        }};
    }

    case!("XE-01", xe01);
    case!("XE-02", xe02);
    case!("XE-03", xe03);
    case!("XE-04", xe04);
    case!("XE-05", xe05);
    case!("XE-06", xe06);
    case!("XE-07", xe07);
    case!("XE-08", xe08);
    case!("XE-09", xe09);
    case!("XE-10", xe10);
    case!("XE-11", xe11);
    case!("XE-12", xe12);
    case!("XE-13", xe13);
    case!("XE-14", xe14);
    case!("XE-15", xe15);
    case!("XE-16", xe16);
    case!("XE-17", xe17);
    case!("XE-18", xe18);
    case!("XE-19", xe19);
    case!("XE-20", xe20);
}

/// The shared sample entry point. Returns the process exit code.
pub fn main_entry(args: Vec<String>) -> i32 {
    let mut report_arg: Option<String> = None;
    let mut library_arg: Option<String> = None;
    let mut probe_missing = false;
    for index in 1..args.len() {
        match args[index].as_str() {
            "--help" | "-h" => {
                println!("usage: {} --self-test [--report <path>] [--library <path>]", args[0]);
                println!(
                    "environment: KYLINDRIVER_E2E_STUB, KYLINDRIVER_E2E_CONTROL, \
                     KYLINDRIVER_CASE_LIST"
                );
                return 0;
            }
            "--probe-missing-library" => probe_missing = true,
            "--library" if index + 1 < args.len() => {
                library_arg = args.get(index + 1).cloned();
            }
            "--report" if index + 1 < args.len() => {
                index_to_report(&mut report_arg, &args, index);
            }
            _ => {}
        }
    }

    let api = match Api::load(library_arg.as_deref()) {
        Ok(api) => api,
        Err(searched) => {
            eprintln!("cannot load the KylinDriver slice; searched: {searched}");
            return 2;
        }
    };
    if probe_missing {
        return 0;
    }

    let dav = match std::env::var("KYLINDRIVER_E2E_STUB") {
        Ok(value) => value,
        Err(_) => {
            eprintln!(
                "KYLINDRIVER_E2E_STUB and KYLINDRIVER_E2E_CONTROL must be set \
                 (start test/e2e/sample_stub.py --json)"
            );
            return 2;
        }
    };
    let control = match std::env::var("KYLINDRIVER_E2E_CONTROL") {
        Ok(value) => value,
        Err(_) => {
            eprintln!(
                "KYLINDRIVER_E2E_STUB and KYLINDRIVER_E2E_CONTROL must be set \
                 (start test/e2e/sample_stub.py --json)"
            );
            return 2;
        }
    };

    let case_path = std::env::var("KYLINDRIVER_CASE_LIST")
        .unwrap_or_else(|_| "test/case_lists/core.json".to_string());
    let corpus = match std::fs::read_to_string(&case_path) {
        Ok(text) => text,
        Err(_) => {
            eprintln!("cannot read the shared corpus at {case_path}");
            return 2;
        }
    };
    let report_path = match report_arg.or_else(|| std::env::var("KYLINDRIVER_REPORT_PATH").ok()) {
        Some(path) => path,
        None => {
            eprintln!("pass --report <path> or set KYLINDRIVER_REPORT_PATH");
            return 2;
        }
    };

    let language =
        std::env::var("KYLINDRIVER_SAMPLE_LANGUAGE").unwrap_or_else(|_| "rust".to_string());
    let platform =
        std::env::var("KYLINDRIVER_PLATFORM").unwrap_or_else(|_| host_platform().to_string());
    let wrapper_version =
        std::env::var("KYLINDRIVER_WRAPPER_VERSION").unwrap_or_else(|_| "0.1.0".to_string());
    let core_version =
        std::env::var("KYLINDRIVER_CORE_VERSION").unwrap_or_else(|_| "unknown".to_string());

    let mut env = Env {
        api: &api,
        dav,
        control,
        corpus,
        report: Report {
            language,
            platform,
            wrapper_version,
            core_version,
            cases: Vec::new(),
            hashes: Vec::new(),
            list_order: Vec::new(),
            messages: Vec::new(),
        },
        detail: String::new(),
        code: String::new(),
    };

    run_e2e(&mut env);

    let failed = env
        .report
        .cases
        .iter()
        .filter(|entry| entry.status != "pass")
        .count();
    let report_target = PathBuf::from(&report_path);
    let written = env.report.write(&report_target).is_ok();
    println!(
        "sample {}: {} cases, {} failed -> {}",
        env.report.language,
        env.report.cases.len(),
        failed,
        report_path
    );
    if written && failed == 0 {
        0
    } else {
        1
    }
}

fn index_to_report(slot: &mut Option<String>, args: &[String], index: usize) {
    if let Some(value) = args.get(index + 1) {
        *slot = Some(value.clone());
    }
}
