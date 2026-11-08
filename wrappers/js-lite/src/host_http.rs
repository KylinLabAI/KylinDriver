//! Host-supplied HTTP transport for the web (WASM) OAuth token exchange.
//!
//! The kernel is blocking by design, while a browser `fetch` resolves
//! asynchronously. The host therefore registers an object whose `postForm`
//! method answers **synchronously** — in a browser that means running the SDK
//! in a worker (where synchronous XHR is still permitted) or bridging to one;
//! on Node any synchronous implementation works.
//!
//! Object contract:
//!
//! | method | arguments | returns |
//! |---|---|---|
//! | `postForm(url, fields)` | `string`, `{ [name]: string }` | `{ status, body }` |
//!
//! `fields` is the `application/x-www-form-urlencoded` form body; the object
//! must send it as such. A thrown value becomes a `KD_E_NETWORK` error (or the
//! numeric `code` it carries), and a non-2xx `status` is returned to the core so
//! the token endpoint's error body maps onto `KD_E_AUTH_REQUIRED`.

use kylindriver::error::{KdCode, KdError, Result};
use kylindriver::oauth::TokenTransport;
use wasm_bindgen::{JsCast, JsValue};

/// A [`TokenTransport`] that forwards the token POST to a host object.
pub struct HostHttpTransport {
    host: JsValue,
}

// SAFETY: `js_sys` values are neither `Send` nor `Sync`, but wasm32 is
// single-threaded and calls only happen on the JS thread driving the client.
unsafe impl Send for HostHttpTransport {}
// SAFETY: as above.
unsafe impl Sync for HostHttpTransport {}

impl HostHttpTransport {
    pub fn new(host: JsValue) -> HostHttpTransport {
        HostHttpTransport { host }
    }
}

fn property(value: &JsValue, name: &str) -> Option<JsValue> {
    js_sys::Reflect::get(value, &JsValue::from_str(name))
        .ok()
        .filter(|v| !v.is_undefined() && !v.is_null())
}

/// Map a thrown JS value onto the ABI error table. Anything without a numeric
/// `code` is a transport failure (`KD_E_NETWORK`).
fn host_error(value: &JsValue) -> KdError {
    let message = value
        .as_string()
        .or_else(|| property(value, "message").and_then(|m| m.as_string()))
        .unwrap_or_else(|| "host HTTP transport `postForm` failed".to_string());
    let code = property(value, "code")
        .and_then(|c| c.as_f64())
        .map(|c| KdCode::from_i32(c as i32))
        .filter(|code| *code != KdCode::Ok)
        .unwrap_or(KdCode::Network);
    KdError::new(code, message)
}

impl TokenTransport for HostHttpTransport {
    fn post_form(&self, url: &str, fields: &[(&str, &str)]) -> Result<(u16, String)> {
        let function: js_sys::Function =
            property(&self.host, "postForm")
                .and_then(|f| f.dyn_into().ok())
                .ok_or_else(|| {
                    KdError::invalid("host HTTP transport does not implement `postForm`")
                })?;
        let object = js_sys::Object::new();
        for (name, value) in fields {
            js_sys::Reflect::set(
                &object,
                &JsValue::from_str(name),
                &JsValue::from_str(value),
            )
            .map_err(|_| KdError::internal("could not build the token request form"))?;
        }
        let value = function
            .call2(&self.host, &JsValue::from_str(url), &object)
            .map_err(|err| host_error(&err))?;
        let status = property(&value, "status")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u16;
        let body = property(&value, "body")
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        Ok((status, body))
    }
}
