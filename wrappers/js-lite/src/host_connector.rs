//! Host-provided transport for the web (WASM) build.
//!
//! The kernel is blocking by design (repo rule: no async runtime), while a
//! browser `fetch` resolves asynchronously — a Promise cannot be awaited
//! inside a blocking `Connector` call. The host therefore registers an object
//! whose methods answer **synchronously**. In a browser that means running the SDK
//! in a worker (where synchronous XHR is still permitted) or bridging to one; on
//! Node any synchronous source works.
//!
//! Object contract — all methods are synchronous and may throw an `Error` carrying
//! a numeric `code` from the ABI table (defaults to `KD_E_NETWORK`):
//!
//! | method | arguments | returns |
//! |---|---|---|
//! | `probe()` | — | `{ available, detail }` (optional) |
//! | `list(prefix, cursor)` | `string`, `string \| null` | `{ items: [{ path, size, marker, mtime, isDir }], next }` |
//! | `read(path)` | `string` | `Uint8Array`, or `null` for not-found |
//! | `write(path, bytes, expect)` | `string`, `Uint8Array`, `string \| null` | new marker, or `null` |
//! | `delete(path, expect)` | `string`, `string \| null` | — |

use kylindriver::connector::{Connector, KindInfo};
use kylindriver::error::{KdCode, KdError, Result};
use kylindriver::model::{Page, ProbeInfo, RemoteEntry};
use wasm_bindgen::{JsCast, JsValue};

/// A `Connector` that forwards every call to a host object (plan §9.1 R-01).
pub struct HostConnector {
    info: &'static KindInfo,
    host: JsValue,
}

// SAFETY: `js_sys` values are neither `Send` nor `Sync`, but wasm32 is
// single-threaded and calls only happen on the JS thread driving the client.
unsafe impl Send for HostConnector {}
// SAFETY: as above.
unsafe impl Sync for HostConnector {}

impl HostConnector {
    pub fn new(info: &'static KindInfo, host: JsValue) -> HostConnector {
        HostConnector { info, host }
    }

    fn function(&self, method: &str) -> Option<js_sys::Function> {
        js_sys::Reflect::get(&self.host, &JsValue::from_str(method))
            .ok()
            .and_then(|value| value.dyn_into().ok())
    }

    fn invoke(&self, method: &str, args: &[JsValue]) -> Result<JsValue> {
        let function = self.function(method).ok_or_else(|| {
            KdError::invalid(format!("host transport does not implement `{method}`"))
        })?;
        let argv = js_sys::Array::new();
        for arg in args {
            argv.push(arg);
        }
        function
            .apply(&self.host, &argv)
            .map_err(|err| host_error(&err, method))
    }
}

/// Map a thrown JS value onto the ABI error table. Anything without a numeric
/// `code` is a transport failure (`KD_E_NETWORK`).
fn host_error(value: &JsValue, method: &str) -> KdError {
    let message = value
        .as_string()
        .or_else(|| property(value, "message").and_then(|m| m.as_string()))
        .unwrap_or_else(|| format!("host transport `{method}` failed"));
    let code = property(value, "code")
        .and_then(|c| c.as_f64())
        .map(|c| KdCode::from_i32(c as i32))
        // A thrown value is a failure, so `code: 0` (or none) is a transport error.
        .filter(|code| *code != KdCode::Ok)
        .unwrap_or(KdCode::Network);
    KdError::new(code, message)
}

fn property(value: &JsValue, name: &str) -> Option<JsValue> {
    js_sys::Reflect::get(value, &JsValue::from_str(name))
        .ok()
        .filter(|v| !v.is_undefined() && !v.is_null())
}

fn string_field(value: &JsValue, name: &str) -> Option<String> {
    property(value, name).and_then(|v| v.as_string())
}

fn number_field(value: &JsValue, name: &str) -> Option<i64> {
    property(value, name)
        .and_then(|v| v.as_f64())
        .map(|n| n as i64)
}

impl Connector for HostConnector {
    fn kind(&self) -> &'static str {
        self.info.kind
    }

    fn probe(&self) -> Result<ProbeInfo> {
        let (available, detail) = self
            .function("probe")
            .map(|_| -> Result<(bool, String)> {
                let value = self.invoke("probe", &[])?;
                let available = property(&value, "available")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let detail = string_field(&value, "detail").unwrap_or_else(|| "host transport".to_string());
                Ok((available, detail))
            })
            .transpose()?
            .unwrap_or((true, "host transport".to_string()));
        Ok(ProbeInfo {
            kind: self.info.kind.to_string(),
            label: self.info.label.to_string(),
            available,
            detail,
        })
    }

    fn list(&self, prefix: &str, cursor: Option<&str>) -> Result<Page> {
        let value = self.invoke(
            "list",
            &[
                JsValue::from_str(prefix),
                cursor.map(JsValue::from_str).unwrap_or(JsValue::NULL),
            ],
        )?;
        let items: js_sys::Array = property(&value, "items")
            .and_then(|items| items.dyn_into().ok())
            .ok_or_else(|| KdError::invalid("host transport `list` must return { items }"))?;
        let mut entries = Vec::with_capacity(items.length() as usize);
        for item in items.iter() {
            entries.push(RemoteEntry {
                path: string_field(&item, "path").unwrap_or_default(),
                marker: string_field(&item, "marker"),
                mtime: number_field(&item, "mtime"),
                size: number_field(&item, "size").unwrap_or(0),
                is_dir: property(&item, "isDir")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            });
        }
        Ok(Page {
            entries,
            // An empty cursor means "no more pages"; a non-empty one would loop
            // forever because the walk stops only on `None`.
            next: string_field(&value, "next").filter(|next| !next.is_empty()),
        })
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let value = self.invoke("read", &[JsValue::from_str(path)])?;
        if value.is_null() || value.is_undefined() {
            return Err(KdError::not_found(format!("{path} is not on the remote")));
        }
        let bytes: js_sys::Uint8Array = value
            .dyn_into()
            .map_err(|_| KdError::invalid("host transport `read` must return a Uint8Array"))?;
        Ok(bytes.to_vec())
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Option<&str>) -> Result<Option<String>> {
        let payload = js_sys::Uint8Array::new_with_length(bytes.len() as u32);
        payload.copy_from(bytes);
        let value = self.invoke(
            "write",
            &[
                JsValue::from_str(path),
                payload.into(),
                expect.map(JsValue::from_str).unwrap_or(JsValue::NULL),
            ],
        )?;
        Ok(value.as_string().filter(|m| !m.is_empty()))
    }

    fn delete(&self, path: &str, expect: Option<&str>) -> Result<()> {
        self.invoke(
            "delete",
            &[
                JsValue::from_str(path),
                expect.map(JsValue::from_str).unwrap_or(JsValue::NULL),
            ],
        )?;
        Ok(())
    }
}
