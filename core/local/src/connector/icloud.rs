//! iCloud (CloudKit) connector and its native-bridge boundary (tech_design.md §3.6).
//!
//! Apple exposes no web API for iCloud, so this connector crosses a narrow
//! JSON-over-C boundary into a Swift bridge
//! (`core/native/icloud/KDICloudBridge.swift`) that is compiled into Apple
//! binaries only. One operation is one request and one response, which keeps
//! struct layout out of the boundary and lets every platform exercise the
//! protocol with a fake bridge.
//!
//! Without the bridge (non-Apple binaries, or an Apple binary built without
//! `--features icloud-bridge`) `probe` reports unavailable and every operation
//! returns `KD_E_PROVIDER_UNAVAILABLE`, so the chooser hides the row instead of
//! failing mid-sync.

use crate::connector::Connector;
use crate::error::{KdCode, KdError, Result};
use crate::model::{Page, ProbeInfo, RemoteEntry};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Chooser label. iCloud is honestly scoped to the app's own container (§3.12).
pub const ICLOUD_LABEL: &str = "iCloud Drive (CloudKit container)";

/// Request side of the bridge protocol. Field names are camelCase because the
/// Swift bridge is the other end of this contract.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "camelCase")]
enum BridgeRequest<'a> {
    Probe,
    List {
        prefix: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        cursor: Option<&'a str>,
    },
    Read {
        path: &'a str,
    },
    Write {
        path: &'a str,
        /// Content as base64: the bridge is a platform-local boundary, and the
        /// kernel already hands file content around as one buffer.
        data: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        expect: Option<&'a str>,
    },
    Delete {
        path: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        expect: Option<&'a str>,
    },
}

/// Response side of the bridge protocol. `code` uses the append-only numeric
/// table of tech_design.md §3.8, so a bridge failure arrives typed.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct BridgeResponse {
    ok: bool,
    code: i32,
    message: String,
    available: bool,
    detail: String,
    entries: Vec<BridgeEntry>,
    next: Option<String>,
    data: Option<String>,
    marker: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeEntry {
    path: String,
    #[serde(default)]
    size: i64,
    #[serde(default)]
    mtime_ms: Option<i64>,
    #[serde(default)]
    marker: Option<String>,
}

/// The platform seam: every CloudKit operation crosses it as one JSON request.
///
/// A transport returns the provider's version marker verbatim; the connector
/// never parses it. For CloudKit the bridge owns the format — an ordering key
/// plus the `recordChangeTag` it replays as its own optimistic guard — because
/// only the bridge knows what CloudKit's token means.
pub trait CloudKitTransport: Send + Sync {
    fn call(&self, request: &str) -> Result<String>;
}

/// Bridge absent from this binary: report it, never pretend to store data.
pub struct UnavailableTransport {
    detail: String,
}

impl UnavailableTransport {
    pub fn new(detail: impl Into<String>) -> UnavailableTransport {
        UnavailableTransport {
            detail: detail.into(),
        }
    }
}

impl Default for UnavailableTransport {
    fn default() -> Self {
        UnavailableTransport::new(
            "iCloud requires the CloudKit bridge compiled into an Apple binary \
             (ios/macos) plus the app's iCloud container entitlement",
        )
    }
}

impl CloudKitTransport for UnavailableTransport {
    fn call(&self, _request: &str) -> Result<String> {
        Err(KdError::unavailable(self.detail.clone()))
    }
}

/// True when this binary carries the linked Swift bridge.
pub fn bridge_linked() -> bool {
    cfg!(all(feature = "icloud-bridge", target_vendor = "apple"))
}

fn default_transport() -> Arc<dyn CloudKitTransport> {
    #[cfg(all(feature = "icloud-bridge", target_vendor = "apple"))]
    {
        Arc::new(linked::LinkedCloudKit)
    }
    #[cfg(not(all(feature = "icloud-bridge", target_vendor = "apple")))]
    {
        Arc::new(UnavailableTransport::default())
    }
}

/// CloudKit-backed connector. Paths are virtual: CloudKit stores records, not
/// folders, so every listed entry is a record and `is_dir` is always false.
pub struct ICloudConnector {
    transport: Arc<dyn CloudKitTransport>,
}

impl ICloudConnector {
    pub fn new() -> ICloudConnector {
        ICloudConnector {
            transport: default_transport(),
        }
    }

    pub fn with_transport(transport: Arc<dyn CloudKitTransport>) -> ICloudConnector {
        ICloudConnector { transport }
    }

    fn perform(&self, request: &BridgeRequest<'_>) -> Result<BridgeResponse> {
        let payload = serde_json::to_string(request)
            .map_err(|err| KdError::internal(format!("iCloud request encoding failed: {err}")))?;
        let raw = self.transport.call(&payload)?;
        let response: BridgeResponse = serde_json::from_str(&raw).map_err(|err| {
            KdError::internal(format!("CloudKit bridge returned malformed JSON: {err}"))
        })?;
        if response.ok {
            return Ok(response);
        }
        let message = if response.message.trim().is_empty() {
            "CloudKit bridge reported a failure without a reason".to_string()
        } else {
            response.message
        };
        // A failure that omits `code` decodes to 0, and 0 is `KdCode::Ok` — which
        // the FFI would report as success with an unwritten out-pointer. A
        // failure without a code is a bridge bug, so it gets a real error (§3.8).
        let code = if response.code == 0 {
            KdCode::Internal
        } else {
            KdCode::from_i32(response.code)
        };
        Err(KdError::new(code, message))
    }
}

impl Default for ICloudConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl Connector for ICloudConnector {
    fn kind(&self) -> &'static str {
        "icloud"
    }

    /// Availability is probed at runtime (§3.6): a linked bridge without the
    /// container entitlement reports unavailable instead of failing later.
    fn probe(&self) -> Result<ProbeInfo> {
        let (available, detail) = match self.perform(&BridgeRequest::Probe) {
            Ok(response) => (response.available, response.detail),
            Err(err) => (false, err.message),
        };
        Ok(ProbeInfo {
            kind: "icloud".into(),
            label: ICLOUD_LABEL.into(),
            available,
            detail,
        })
    }

    fn list(&self, prefix: &str, cursor: Option<&str>) -> Result<Page> {
        let response = self.perform(&BridgeRequest::List { prefix, cursor })?;
        let entries = response
            .entries
            .into_iter()
            .filter(|entry| !entry.path.trim().is_empty())
            .map(|entry| RemoteEntry {
                path: entry.path,
                marker: entry.marker.filter(|marker| !marker.trim().is_empty()),
                mtime: entry.mtime_ms,
                size: entry.size,
                is_dir: false,
            })
            .collect();
        Ok(Page {
            entries,
            next: response.next.filter(|next| !next.is_empty()),
        })
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let response = self.perform(&BridgeRequest::Read { path })?;
        let data = response
            .data
            .ok_or_else(|| KdError::internal("CloudKit bridge returned no content"))?;
        BASE64.decode(data.as_bytes()).map_err(|err| {
            KdError::internal(format!(
                "CloudKit bridge content is not valid base64: {err}"
            ))
        })
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Option<&str>) -> Result<Option<String>> {
        let data = BASE64.encode(bytes);
        let response = self.perform(&BridgeRequest::Write {
            path,
            data: &data,
            expect,
        })?;
        Ok(response.marker.filter(|marker| !marker.trim().is_empty()))
    }

    /// Deleting a record that is already gone is a success, whatever `expect`
    /// said — the requested end state (absent) already holds. This matches the
    /// other connectors (WebDAV `404 -> Ok`, Google/OneDrive the same), which the
    /// kernel relies on: `sync.rs` has no Stale branch for deletes, so a Stale
    /// here would be retried to the dead-letter limit and never drop the local
    /// record. A genuine conflict — the record still exists under a different
    /// change tag — arrives from the bridge as Stale, not NotFound, and is kept.
    fn delete(&self, path: &str, expect: Option<&str>) -> Result<()> {
        match self.perform(&BridgeRequest::Delete { path, expect }) {
            Ok(_) => Ok(()),
            Err(err) if err.code == KdCode::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

/// The Swift bridge linked into Apple binaries (`--features icloud-bridge`).
#[cfg(all(feature = "icloud-bridge", target_vendor = "apple"))]
mod linked {
    use super::{CloudKitTransport, KdCode, KdError, Result};

    extern "C" {
        /// Runs one bridge request. On success the bridge owns `*response` and
        /// the caller must release it with `kd_icloud_free`.
        fn kd_icloud_call(
            request: *const u8,
            request_len: usize,
            response: *mut *mut u8,
            response_len: *mut usize,
        ) -> i32;
        fn kd_icloud_free(response: *mut u8, response_len: usize);
    }

    pub(super) struct LinkedCloudKit;

    impl CloudKitTransport for LinkedCloudKit {
        fn call(&self, request: &str) -> Result<String> {
            let mut response: *mut u8 = std::ptr::null_mut();
            let mut response_len: usize = 0;
            let status = unsafe {
                kd_icloud_call(
                    request.as_ptr(),
                    request.len(),
                    &mut response,
                    &mut response_len,
                )
            };
            if status != 0 {
                // A non-zero status is the bridge's own small request-status
                // space (distinct from a reply `code`): 1 is a request it could
                // not even parse (a caller bug), anything else is ours.
                let code = if status == 1 {
                    KdCode::InvalidArg
                } else {
                    KdCode::Internal
                };
                return Err(KdError::new(
                    code,
                    format!("CloudKit bridge refused the request (status {status})"),
                ));
            }
            if response.is_null() {
                return Err(KdError::internal(
                    "CloudKit bridge returned no response buffer",
                ));
            }
            let bytes = unsafe { std::slice::from_raw_parts(response, response_len).to_vec() };
            unsafe { kd_icloud_free(response, response_len) };
            String::from_utf8(bytes).map_err(|err| {
                KdError::internal(format!("CloudKit bridge returned invalid UTF-8: {err}"))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Scripted bridge: replays one canned reply and records the requests.
    struct Stub {
        reply: Result<String>,
        seen: Mutex<Vec<String>>,
    }

    impl Stub {
        fn ok(reply: &str) -> Arc<Stub> {
            Arc::new(Stub {
                reply: Ok(reply.to_string()),
                seen: Mutex::new(Vec::new()),
            })
        }

        fn failing(err: KdError) -> Arc<Stub> {
            Arc::new(Stub {
                reply: Err(err),
                seen: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl CloudKitTransport for Stub {
        fn call(&self, request: &str) -> Result<String> {
            self.seen.lock().unwrap().push(request.to_string());
            match &self.reply {
                Ok(reply) => Ok(reply.clone()),
                Err(err) => Err(KdError::new(err.code, err.message.clone())),
            }
        }
    }

    fn connector(stub: &Arc<Stub>) -> ICloudConnector {
        ICloudConnector::with_transport(stub.clone())
    }

    /// Only meaningful for a binary that has no linked bridge; the linked case is
    /// covered by `icloud_linked_bridge_answers_with_a_typed_verdict`.
    #[cfg(not(all(feature = "icloud-bridge", target_vendor = "apple")))]
    #[test]
    fn probe_without_a_bridge_is_typed_and_honest() {
        let probe = ICloudConnector::new().probe().unwrap();
        assert!(!probe.available);
        assert!(probe.detail.contains("CloudKit"), "{}", probe.detail);
        assert_eq!(
            ICloudConnector::new().read("a").unwrap_err().code,
            KdCode::ProviderUnavailable
        );
        assert!(!bridge_linked());
    }

    #[test]
    fn probe_reports_the_bridge_verdict() {
        let stub = Stub::ok(
            r#"{"ok":true,"available":false,"detail":"CloudKit container is not entitled"}"#,
        );
        let probe = connector(&stub).probe().unwrap();
        assert!(!probe.available);
        assert_eq!(probe.detail, "CloudKit container is not entitled");
        assert_eq!(stub.requests(), vec![r#"{"op":"probe"}"#.to_string()]);
    }

    #[test]
    fn probe_degrades_to_unavailable_when_the_bridge_fails() {
        let stub = Stub::failing(KdError::internal("bridge crashed"));
        let probe = connector(&stub).probe().unwrap();
        assert!(!probe.available);
        assert_eq!(probe.detail, "bridge crashed");
    }

    #[test]
    fn requests_carry_the_operation_and_skip_absent_fields() {
        let stub = Stub::ok(r#"{"ok":true,"marker":"ct9"}"#);
        let marker = connector(&stub).write("notes/a.txt", b"one", None).unwrap();
        assert_eq!(marker.as_deref(), Some("ct9"));
        assert_eq!(
            stub.requests(),
            vec![r#"{"op":"write","path":"notes/a.txt","data":"b25l"}"#.to_string()]
        );

        // A conditional delete carries `expect`; an unconditional one omits it.
        connector(&stub).delete("notes/a.txt", Some("ct7")).unwrap();
        connector(&stub).delete("notes/a.txt", None).unwrap();
        assert_eq!(
            stub.requests()[1..],
            [
                r#"{"op":"delete","path":"notes/a.txt","expect":"ct7"}"#,
                r#"{"op":"delete","path":"notes/a.txt"}"#
            ]
        );
    }

    #[test]
    fn blank_markers_and_blank_paths_never_reach_the_sync_engine() {
        let stub = Stub::ok(
            r#"{"ok":true,"entries":[{"path":"a.txt","size":1,"marker":"ct1"},{"path":"  "}],"next":""}"#,
        );
        let page = connector(&stub).list("", None).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].path, "a.txt");
        assert_eq!(page.entries[0].marker.as_deref(), Some("ct1"));
        assert!(!page.entries[0].is_dir);
        assert!(page.next.is_none());

        let stub = Stub::ok(r#"{"ok":true,"marker":"  "}"#);
        assert!(connector(&stub)
            .write("a.txt", b"x", None)
            .unwrap()
            .is_none());
    }

    #[test]
    fn bridge_failure_maps_to_the_typed_code() {
        let stub = Stub::ok(r#"{"ok":false,"code":7,"message":"serverRecordChanged"}"#);
        let err = connector(&stub)
            .write("a.txt", b"x", Some("ct1"))
            .unwrap_err();
        assert_eq!(err.code, KdCode::Stale);
        assert_eq!(err.message, "serverRecordChanged");
    }

    #[test]
    fn delete_of_a_gone_record_succeeds_whatever_the_expectation() {
        // NotFound is the requested end state, so both a bare and an expected
        // delete succeed — matching WebDAV's 404 -> Ok, which the kernel's
        // delete path (no Stale branch) relies on to avoid dead-lettering.
        let gone = Stub::ok(r#"{"ok":false,"code":3,"message":"record not found"}"#);
        connector(&gone).delete("a.txt", None).unwrap();
        connector(&gone).delete("a.txt", Some("ct1")).unwrap();
        // A genuine conflict — the record exists under another tag — arrives as
        // Stale from the bridge and is kept.
        let moved = Stub::ok(r#"{"ok":false,"code":7,"message":"record changed"}"#);
        assert_eq!(
            connector(&moved)
                .delete("a.txt", Some("ct1"))
                .unwrap_err()
                .code,
            KdCode::Stale
        );
    }

    #[test]
    fn malformed_bridge_output_is_an_internal_error() {
        let stub = Stub::ok("not json");
        assert_eq!(
            connector(&stub).read("a.txt").unwrap_err().code,
            KdCode::Internal
        );
    }
}
