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
//!
//! Transfers above the bridge's 16 MiB inline limit travel in parts: uploads
//! open a resumable session (`writeBegin`), replay idempotent parts
//! (`writePart`), and publish only after every part of the session is proven
//! present (`writeCommit`); reads plan their geometry (`readBegin`) and fetch
//! bounded slices (`readPart`). The kernel's chunk manifest therefore survives
//! a crash with the provider-side parts already landed.

use crate::connector::{chunk_plan, chunk_range, Connector};
use crate::error::{KdCode, KdError, Result};
use crate::model::{ChunkSession, Page, ProbeInfo, RemoteEntry};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Chooser label. iCloud is honestly scoped to the app's own container (§3.12).
pub const ICLOUD_LABEL: &str = "iCloud Drive (CloudKit container)";

/// Bodies at or below this size cross the bridge inline; larger reads assemble
/// their bytes from bounded `readBegin` / `readPart` replies (plan §9.2 R-05).
pub const ICLOUD_INLINE_LIMIT: u64 = 16 * 1024 * 1024;

/// Part size for chunked transfers. One part is one bounded bridge request, so
/// the host's memory does not grow with the file.
pub const ICLOUD_CHUNK_SIZE: u64 = 16 * 1024 * 1024;

/// Base64 length of one 16 MiB body plus slack. A reply above this is a broken
/// bridge, not a file, and must not be decoded into an unbounded buffer.
const ICLOUD_MAX_INLINE_REPLY: usize = 24 * 1024 * 1024;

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
    /// Plan a bounded read: the bridge answers with the size, whether the bytes
    /// live in parts, and the part geometry.
    ReadBegin {
        path: &'a str,
    },
    /// One bounded slice of a file.
    ReadPart {
        path: &'a str,
        part: i64,
    },
    /// Open a resumable upload; the reply carries the session token every
    /// `WritePart` must replay.
    WriteBegin {
        path: &'a str,
        total: u64,
        count: i64,
        #[serde(rename = "chunkSize")]
        chunk_size: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        expect: Option<&'a str>,
    },
    /// One idempotent part upload.
    WritePart {
        path: &'a str,
        session: &'a str,
        part: i64,
        data: &'a str,
    },
    /// Publish the file once every part of the session has landed.
    WriteCommit {
        path: &'a str,
        session: &'a str,
        count: i64,
        total: u64,
        #[serde(rename = "chunkSize")]
        chunk_size: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        expect: Option<&'a str>,
    },
    /// Drop the session's staged parts.
    WriteAbort {
        path: &'a str,
        session: &'a str,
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
    /// Chunked transfer metadata (`readBegin` / `writeBegin`).
    session: Option<String>,
    size: Option<i64>,
    chunked: Option<bool>,
    count: Option<i64>,
    chunk_size: Option<i64>,
}

impl BridgeResponse {
    /// Decodes the base64 body of a read reply.
    fn content(&self, what: &str) -> Result<Vec<u8>> {
        let data = self.data.as_deref().ok_or_else(|| {
            KdError::internal(format!("CloudKit bridge returned no content for {what}"))
        })?;
        if data.len() > ICLOUD_MAX_INLINE_REPLY {
            return Err(KdError::internal(format!(
                "{what}: bridge reply carries {} bytes of base64, above the \
                 {ICLOUD_MAX_INLINE_REPLY}-byte bound",
                data.len()
            )));
        }
        BASE64.decode(data.as_bytes()).map_err(|err| {
            KdError::internal(format!(
                "CloudKit bridge content is not valid base64: {err}"
            ))
        })
    }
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
    chunk_size: u64,
}

impl ICloudConnector {
    pub fn new() -> ICloudConnector {
        ICloudConnector {
            transport: default_transport(),
            chunk_size: ICLOUD_CHUNK_SIZE,
        }
    }

    pub fn with_transport(transport: Arc<dyn CloudKitTransport>) -> ICloudConnector {
        ICloudConnector {
            transport,
            chunk_size: ICLOUD_CHUNK_SIZE,
        }
    }

    /// Test seam: a smaller part size exercises multi-part transfers without
    /// 16 MiB bodies. Production callers use [`ICloudConnector::new`].
    pub fn with_transport_and_chunk_size(
        transport: Arc<dyn CloudKitTransport>,
        chunk_size: u64,
    ) -> ICloudConnector {
        ICloudConnector {
            transport,
            chunk_size: if chunk_size == 0 {
                ICLOUD_CHUNK_SIZE
            } else {
                chunk_size
            },
        }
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
        let meta = self.perform(&BridgeRequest::ReadBegin { path })?;
        let size = meta.size.unwrap_or(0).max(0);
        if !meta.chunked.unwrap_or(false) && size <= ICLOUD_INLINE_LIMIT as i64 {
            let response = self.perform(&BridgeRequest::Read { path })?;
            return response.content(path);
        }
        // A part-stored or oversized file arrives in bounded windows: the host
        // never holds the whole CloudKit payload in one bridge reply.
        let count = meta.count.unwrap_or(0);
        if count <= 0 {
            return Err(KdError::internal(format!(
                "{path}: CloudKit reports {size} bytes but no parts"
            )));
        }
        let chunk_size = meta
            .chunk_size
            .filter(|size| *size > 0)
            .unwrap_or(ICLOUD_CHUNK_SIZE as i64);
        let mut bytes = Vec::new();
        for part in 0..count {
            let response = self.perform(&BridgeRequest::ReadPart { path, part })?;
            let data = response.content(path)?;
            if data.len() as i64 > chunk_size {
                return Err(KdError::internal(format!(
                    "{path}: part {part} exceeds the reported {chunk_size}-byte chunk size"
                )));
            }
            bytes.extend_from_slice(&data);
        }
        if bytes.len() as i64 != size {
            return Err(KdError::internal(format!(
                "{path}: assembled {} of {size} bytes",
                bytes.len()
            )));
        }
        Ok(bytes)
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Option<&str>) -> Result<Option<String>> {
        // CloudKit refuses an inline body above 16 MiB, so a normal write of a
        // large file rides the same resumable part protocol the explicit chunk
        // API uses. The retry of a failed write starts a fresh session; parts
        // name themselves by index, so a replay overwrites instead of duplicating.
        if bytes.len() as u64 > ICLOUD_INLINE_LIMIT {
            let session = self.begin_chunked(path, bytes.len() as u64, expect)?;
            for part in 0..session.total_parts {
                let (start, end) = chunk_range(&session, part)?;
                if let Err(err) =
                    self.write_chunk(&session, part, &bytes[start as usize..end as usize])
                {
                    let _ = self.abort_chunked(&session);
                    return Err(err);
                }
            }
            return self.finish_chunked(&session, expect);
        }
        let data = BASE64.encode(bytes);
        let response = self.perform(&BridgeRequest::Write {
            path,
            data: &data,
            expect,
        })?;
        Ok(response.marker.filter(|marker| !marker.trim().is_empty()))
    }

    /// Opens a CloudKit upload session. The bridge validates the geometry and
    /// mints the session token every part replays (plan §9.2 R-05).
    fn begin_chunked(&self, path: &str, total: u64, expect: Option<&str>) -> Result<ChunkSession> {
        let mut session = chunk_plan(path, total, self.chunk_size)?;
        let response = self.perform(&BridgeRequest::WriteBegin {
            path,
            total,
            count: session.total_parts,
            chunk_size: session.chunk_size,
            expect,
        })?;
        session.session_ref = response
            .session
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| KdError::internal("CloudKit bridge opened no upload session"))?;
        Ok(session)
    }

    fn write_chunk(&self, session: &ChunkSession, part: i64, bytes: &[u8]) -> Result<()> {
        let (start, end) = chunk_range(session, part)?;
        if bytes.len() as u64 != end - start {
            return Err(KdError::invalid(format!(
                "{}: part {part} expected {} bytes, got {}",
                session.path,
                end - start,
                bytes.len()
            )));
        }
        let data = BASE64.encode(bytes);
        self.perform(&BridgeRequest::WritePart {
            path: &session.path,
            session: &session.session_ref,
            part,
            data: &data,
        })?;
        Ok(())
    }

    fn finish_chunked(
        &self,
        session: &ChunkSession,
        expect: Option<&str>,
    ) -> Result<Option<String>> {
        let response = self.perform(&BridgeRequest::WriteCommit {
            path: &session.path,
            session: &session.session_ref,
            count: session.total_parts,
            total: session.total_size as u64,
            chunk_size: session.chunk_size,
            expect,
        })?;
        Ok(response.marker.filter(|marker| !marker.trim().is_empty()))
    }

    fn abort_chunked(&self, session: &ChunkSession) -> Result<()> {
        if session.session_ref.trim().is_empty() {
            return Ok(());
        }
        self.perform(&BridgeRequest::WriteAbort {
            path: &session.path,
            session: &session.session_ref,
        })?;
        Ok(())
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
    fn chunked_begin_and_parts_carry_the_bridge_session() {
        let begin = Stub::ok(r#"{"ok":true,"session":"s-1"}"#);
        let session = connector(&begin)
            .begin_chunked("big/a.bin", 10, Some("ct1"))
            .unwrap();
        assert_eq!(session.session_ref, "s-1");
        assert_eq!(
            begin.requests(),
            vec![
                r#"{"op":"writeBegin","path":"big/a.bin","total":10,"count":1,"chunkSize":16777216,"expect":"ct1"}"#
                    .to_string()
            ]
        );

        let part = Stub::ok(r#"{"ok":true}"#);
        connector(&part)
            .write_chunk(&session, 0, b"0123456789")
            .unwrap();
        assert_eq!(
            part.requests(),
            vec![
                r#"{"op":"writePart","path":"big/a.bin","session":"s-1","part":0,"data":"MDEyMzQ1Njc4OQ=="}"#
                    .to_string()
            ]
        );

        let commit = Stub::ok(r#"{"ok":true,"marker":"ct9"}"#);
        let marker = connector(&commit).finish_chunked(&session, None).unwrap();
        assert_eq!(marker.as_deref(), Some("ct9"));
        assert_eq!(
            commit.requests(),
            vec![
                r#"{"op":"writeCommit","path":"big/a.bin","session":"s-1","count":1,"total":10,"chunkSize":16777216}"#
                    .to_string()
            ]
        );

        let abort = Stub::ok(r#"{"ok":true}"#);
        connector(&abort).abort_chunked(&session).unwrap();
        assert_eq!(
            abort.requests(),
            vec![r#"{"op":"writeAbort","path":"big/a.bin","session":"s-1"}"#.to_string()]
        );
    }

    #[test]
    fn chunked_begin_without_a_session_token_is_an_internal_error() {
        let stub = Stub::ok(r#"{"ok":true}"#);
        assert_eq!(
            connector(&stub)
                .begin_chunked("a.bin", 5, None)
                .unwrap_err()
                .code,
            KdCode::Internal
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
