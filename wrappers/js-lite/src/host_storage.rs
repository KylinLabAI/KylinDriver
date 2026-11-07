//! Host-supplied persistent storage for the web build (plan §9.2 R-02).
//!
//! IndexedDB and OPFS are asynchronous APIs and the kernel is blocking, so the
//! host supplies **synchronous** storage objects at construction time
//! (`KdClient.withStorage(kv, blobs)`). The host chooses the persistence: an
//! IndexedDB/localStorage-backed metadata map, OPFS files (via a worker's
//! `FileSystemSyncAccessHandle`) or anything else synchronous.
//!
//! Metadata `kv` contract:
//!
//! | method | arguments | returns |
//! |---|---|---|
//! | `get(key)` | `string` | stored `string`, or `null` |
//! | `set(key, value)` | `string`, `string` | — |
//! | `del(key)` | `string` | — |
//! | `list(prefix)` | `string` | `string[]` |
//!
//! Content `blobs` contract (content-addressed by the kernel's sha256 ref):
//!
//! | method | arguments | returns |
//! |---|---|---|
//! | `put(ref, bytes)` | `string`, `Uint8Array` | — |
//! | `get(ref)` | `string` | `Uint8Array`, or `null` when absent |
//! | `has(ref)` | `string` | `boolean` |
//! | `del(ref)` | `string` | — |

use kylindriver::content::{content_ref_for, BlobStore};
use kylindriver::error::{KdError, Result};
use kylindriver::meta::HostKv;
use wasm_bindgen::{JsCast, JsValue};

pub struct HostKvAdapter {
    host: JsValue,
}

impl HostKvAdapter {
    pub fn new(host: JsValue) -> HostKvAdapter {
        HostKvAdapter { host }
    }
}

pub struct HostBlobAdapter {
    host: JsValue,
}

impl HostBlobAdapter {
    pub fn new(host: JsValue) -> HostBlobAdapter {
        HostBlobAdapter { host }
    }
}

// SAFETY: `js_sys` values are neither `Send` nor `Sync`, but wasm32 is
// single-threaded and calls only happen on the JS thread driving the client.
unsafe impl Send for HostKvAdapter {}
// SAFETY: as above.
unsafe impl Sync for HostKvAdapter {}
// SAFETY: as above.
unsafe impl Send for HostBlobAdapter {}
// SAFETY: as above.
unsafe impl Sync for HostBlobAdapter {}

fn invoke(host: &JsValue, method: &str, args: &[JsValue]) -> Result<JsValue> {
    let function: js_sys::Function = js_sys::Reflect::get(host, &JsValue::from_str(method))
        .ok()
        .and_then(|value| value.dyn_into().ok())
        .ok_or_else(|| KdError::invalid(format!("host storage does not implement `{method}`")))?;
    let argv = js_sys::Array::new();
    for arg in args {
        argv.push(arg);
    }
    function
        .apply(host, &argv)
        .map_err(|err| storage_error(&err, method))
}

fn storage_error(value: &JsValue, method: &str) -> KdError {
    let message = value
        .as_string()
        .or_else(|| {
            js_sys::Reflect::get(value, &JsValue::from_str("message"))
                .ok()
                .and_then(|m| m.as_string())
        })
        .unwrap_or_else(|| format!("host storage `{method}` failed"));
    KdError::internal(message)
}

impl HostKv for HostKvAdapter {
    fn get(&self, key: &str) -> Result<Option<String>> {
        let value = invoke(&self.host, "get", &[JsValue::from_str(key)])?;
        if value.is_null() || value.is_undefined() {
            return Ok(None);
        }
        value
            .as_string()
            .map(Some)
            .ok_or_else(|| KdError::invalid("host storage `get` must return a string or null"))
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        invoke(
            &self.host,
            "set",
            &[JsValue::from_str(key), JsValue::from_str(value)],
        )?;
        Ok(())
    }

    fn del(&self, key: &str) -> Result<()> {
        invoke(&self.host, "del", &[JsValue::from_str(key)])?;
        Ok(())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let value = invoke(&self.host, "list", &[JsValue::from_str(prefix)])?;
        let keys: js_sys::Array = value
            .dyn_into()
            .map_err(|_| KdError::invalid("host storage `list` must return a string array"))?;
        let mut out = Vec::with_capacity(keys.length() as usize);
        for key in keys.iter() {
            out.push(
                key.as_string()
                    .ok_or_else(|| KdError::invalid("host storage `list` must return strings"))?,
            );
        }
        Ok(out)
    }
}

impl BlobStore for HostBlobAdapter {
    fn write(&self, bytes: &[u8]) -> Result<String> {
        let reference = content_ref_for(bytes);
        let payload = js_sys::Uint8Array::new_with_length(bytes.len() as u32);
        payload.copy_from(bytes);
        invoke(
            &self.host,
            "put",
            &[JsValue::from_str(&reference), payload.into()],
        )?;
        Ok(reference)
    }

    fn read(&self, content_ref: &str) -> Result<Vec<u8>> {
        let value = invoke(&self.host, "get", &[JsValue::from_str(content_ref)])?;
        if value.is_null() || value.is_undefined() {
            // A storage miss is retryable (quota/permission/OPFS hiccups), so it
            // must not be `not_found` — that code would burn the queue item.
            return Err(KdError::storage(format!(
                "content {content_ref} is not in host storage"
            )));
        }
        let bytes: js_sys::Uint8Array = value
            .dyn_into()
            .map_err(|_| KdError::invalid("host storage `get` must return a Uint8Array"))?;
        Ok(bytes.to_vec())
    }

    fn exists(&self, content_ref: &str) -> bool {
        invoke(&self.host, "has", &[JsValue::from_str(content_ref)])
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    }

    fn remove(&self, content_ref: &str) -> Result<()> {
        invoke(&self.host, "del", &[JsValue::from_str(content_ref)])?;
        Ok(())
    }
}
