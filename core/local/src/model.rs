//! Core data model shared by the metadata store, connectors, sync engine, and API.

use crate::error::{KdError, Result};
use serde::{Deserialize, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};

pub const STATE_CLEAN: &str = "clean";
pub const STATE_LOCAL_DIRTY: &str = "local_dirty";
pub const STATE_REMOTE_CHANGED: &str = "remote_changed";
pub const STATE_CONFLICT_RESOLVED: &str = "conflict_resolved";
pub const STATE_PENDING_DOWNLOAD: &str = "pending_download";

pub const PROVIDER_AVAILABLE: &str = "available";
pub const PROVIDER_CONNECTING: &str = "connecting";
pub const PROVIDER_CONNECTED: &str = "connected";
pub const PROVIDER_AUTH_REQUIRED: &str = "auth_required";
pub const PROVIDER_DISABLED: &str = "disabled";

pub const OP_PUT: &str = "put";
pub const OP_DELETE: &str = "delete";

pub const SCHEMA_VERSION: i64 = 2;
pub const POLICY_VERSION: i64 = 1;

/// Unix milliseconds.
pub fn now_ms() -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        // `SystemTime::now()` aborts on wasm32-unknown-unknown; the browser exposes
        // the wall clock as milliseconds since the epoch through `Date.now()`.
        js_sys::Date::now() as i64
    }
}

/// Per-path sync state (tech_design.md §2.1.2.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub provider_id: String,
    pub path: String,
    pub content_ref: Option<String>,
    pub size: i64,
    pub local_mtime: i64,
    pub remote_marker: Option<String>,
    pub remote_mtime: Option<i64>,
    pub last_sync_at: Option<i64>,
    pub state: String,
    pub policy_version: i64,
}

impl Record {
    pub fn new_local(provider_id: &str, path: &str, content_ref: &str, size: i64) -> Record {
        Record {
            provider_id: provider_id.to_string(),
            path: path.to_string(),
            content_ref: Some(content_ref.to_string()),
            size,
            local_mtime: now_ms(),
            remote_marker: None,
            remote_mtime: None,
            last_sync_at: None,
            state: STATE_LOCAL_DIRTY.to_string(),
            policy_version: POLICY_VERSION,
        }
    }

    pub fn is_clean(&self) -> bool {
        self.state == STATE_CLEAN
    }

    pub fn is_local_dirty(&self) -> bool {
        self.state == STATE_LOCAL_DIRTY
    }
}

/// A configured provider instance (tech_design.md §2.1.2.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub root_uri: String,
    pub auth_kind: String,
    pub cred_ref: Option<String>,
    pub vault_enabled: bool,
    pub vault_salt: Option<Vec<u8>>,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl ProviderConfig {
    pub fn new(
        id: &str,
        kind: &str,
        label: &str,
        auth_kind: &str,
        cred_ref: Option<String>,
    ) -> ProviderConfig {
        let now = now_ms();
        ProviderConfig {
            id: id.to_string(),
            kind: kind.to_string(),
            label: label.to_string(),
            root_uri: format!("store://{id}/"),
            auth_kind: auth_kind.to_string(),
            cred_ref,
            vault_enabled: false,
            vault_salt: None,
            status: PROVIDER_CONNECTED.to_string(),
            created_at: now,
            updated_at: now,
        }
    }
}

/// Durable offline write queue item (tech_design.md §2.1.2.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    pub id: i64,
    pub provider_id: String,
    pub path: String,
    pub op: String,
    pub content_ref: Option<String>,
    pub enqueued_at: i64,
    pub attempts: i64,
    pub next_retry_at: Option<i64>,
    pub last_error: Option<String>,
    pub client_id: String,
}

impl QueueItem {
    pub fn new(
        provider_id: &str,
        path: &str,
        op: &str,
        content_ref: Option<String>,
        client_id: &str,
    ) -> QueueItem {
        QueueItem {
            id: 0,
            provider_id: provider_id.to_string(),
            path: path.to_string(),
            op: op.to_string(),
            content_ref,
            enqueued_at: now_ms(),
            attempts: 0,
            next_retry_at: None,
            last_error: None,
            client_id: client_id.to_string(),
        }
    }
}

/// Resumable upload manifest (tech_design.md §2.1.2.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkManifest {
    pub provider_id: String,
    pub path: String,
    pub total_size: i64,
    pub chunk_size: i64,
    pub total_parts: i64,
    pub cursor: i64,
    pub session_ref: Option<String>,
    /// SHA-256 of the body being uploaded. A resume is only valid for the same
    /// bytes, so the driver refuses to splice a stale cursor onto new content.
    pub content_hash: Option<String>,
    pub updated_at: i64,
}

/// One remote entry returned by a connector listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteEntry {
    pub path: String,
    pub marker: Option<String>,
    pub mtime: Option<i64>,
    pub size: i64,
    pub is_dir: bool,
}

/// One page of remote entries. `next` is provider-defined (WebDAV: none).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub entries: Vec<RemoteEntry>,
    pub next: Option<String>,
}

impl Page {
    pub fn empty() -> Page {
        Page {
            entries: Vec::new(),
            next: None,
        }
    }
}

/// Result of probing a provider kind before connecting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub kind: String,
    pub label: String,
    pub available: bool,
    pub detail: String,
}

/// Handle returned by a chunked-upload begin call and replayed for every part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkSession {
    pub path: String,
    /// Provider-side handle: a resumable session URL, a file id, or a
    /// staged-part address. Never a secret.
    pub session_ref: String,
    pub chunk_size: i64,
    pub total_parts: i64,
    pub total_size: i64,
}

/// Status event kinds (tech_design.md §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum StatusKind {
    Idle = 0,
    Syncing = 1,
    Progress = 2,
    Error = 3,
    AuthRequired = 4,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusEvent {
    pub kind: StatusKind,
    pub provider_id: String,
    pub pending: u32,
    pub total: u32,
    pub error_code: i32,
    pub message: String,
}

impl StatusEvent {
    pub fn new(kind: StatusKind, provider_id: &str, pending: u32, total: u32) -> StatusEvent {
        StatusEvent {
            kind,
            provider_id: provider_id.to_string(),
            pending,
            total,
            error_code: 0,
            message: String::new(),
        }
    }

    pub fn with_message(mut self, message: impl Into<String>) -> StatusEvent {
        self.message = message.into();
        self
    }

    pub fn with_error(mut self, code: i32, message: impl Into<String>) -> StatusEvent {
        self.error_code = code;
        self.message = message.into();
        self
    }
}

/// Last-writer-wins decision (tech_design.md §3.3/§6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Winner {
    Local,
    Remote,
}

pub struct Lww;

impl Lww {
    /// Decide which side wins: remote marker -> mtime -> local tie-break.
    ///
    /// Never compares local wall clock with a remote timestamp without a stored
    /// reference: when the remote marker is unchanged, local wins.
    ///
    /// When a marker is composite (`"key|detail"`), only the part before the
    /// first `|` is the content-version comparison key — e.g. OneDrive stores
    /// `"{cTag}|{eTag}"`, and a metadata-only remote change keeps the cTag, so
    /// it must not be seen as a content change. Markers without `|` (Google
    /// `md5:version`) compare as a whole.
    pub fn decide(local: &Record, remote: &RemoteEntry) -> Winner {
        match (&local.remote_marker, &remote.marker) {
            (Some(lm), Some(rm)) if lm != rm => {
                let lk = lm.split('|').next().unwrap_or(lm.as_str());
                let rk = rm.split('|').next().unwrap_or(rm.as_str());
                if rk > lk {
                    Winner::Remote
                } else {
                    Winner::Local
                }
            }
            (Some(_), Some(_)) => Winner::Local,
            _ => Self::decide_by_mtime(local, remote),
        }
    }

    fn decide_by_mtime(local: &Record, remote: &RemoteEntry) -> Winner {
        match (local.remote_mtime, remote.mtime) {
            (Some(lm), Some(rm)) if rm > lm => Winner::Remote,
            _ => Winner::Local,
        }
    }
}

/// Exponential backoff with full jitter (tech_design.md §6.2).
pub fn backoff_ms(attempts: i64) -> i64 {
    use rand::Rng;
    let base: i64 = 4_000;
    let cap: i64 = 300_000;
    let exp = attempts.clamp(0, 16) as u32;
    let ceiling = base.saturating_mul(1_i64 << exp.min(16)).min(cap);
    if ceiling <= 1 {
        return 1;
    }
    rand::thread_rng().gen_range(1..=ceiling)
}

/// Normalize a logical storage path, accepting `store://<provider>/<path>` URIs.
///
/// This is the single gate for every path that crosses the API or comes back
/// from a remote listing: NUL bytes and `..` segments are rejected so a
/// server-controlled href can never escape the provider root.
pub fn normalize_path(uri: &str) -> Result<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Err(KdError::invalid("path is empty"));
    }
    let without_scheme = if let Some(rest) = trimmed.strip_prefix("store://") {
        match rest.split_once('/') {
            Some((_provider, path)) => path,
            None => "",
        }
    } else {
        trimmed
    };
    if without_scheme.contains('\0') {
        return Err(KdError::invalid("path contains a NUL byte"));
    }
    let normalized = without_scheme.replace('\\', "/");
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(KdError::invalid("path traversal is not allowed"));
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err(KdError::invalid("path is empty"));
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(marker: Option<&str>, mtime: Option<i64>) -> Record {
        Record {
            provider_id: "p".into(),
            path: "a.txt".into(),
            content_ref: None,
            size: 0,
            local_mtime: 1000,
            remote_marker: marker.map(str::to_string),
            remote_mtime: mtime,
            last_sync_at: None,
            state: STATE_LOCAL_DIRTY.into(),
            policy_version: POLICY_VERSION,
        }
    }

    fn remote(marker: Option<&str>, mtime: Option<i64>) -> RemoteEntry {
        RemoteEntry {
            path: "a.txt".into(),
            marker: marker.map(str::to_string),
            mtime,
            size: 0,
            is_dir: false,
        }
    }

    #[test]
    fn marker_ordering_decides() {
        assert_eq!(
            Lww::decide(&rec(Some("v1"), None), &remote(Some("v2"), None)),
            Winner::Remote
        );
        assert_eq!(
            Lww::decide(&rec(Some("v2"), None), &remote(Some("v1"), None)),
            Winner::Local
        );
    }

    #[test]
    fn unchanged_marker_local_wins() {
        assert_eq!(
            Lww::decide(
                &rec(Some("same"), Some(10)),
                &remote(Some("same"), Some(99))
            ),
            Winner::Local
        );
    }

    #[test]
    fn missing_markers_fall_back_to_mtime() {
        assert_eq!(
            Lww::decide(&rec(None, Some(10)), &remote(None, Some(20))),
            Winner::Remote
        );
        assert_eq!(
            Lww::decide(&rec(None, Some(20)), &remote(None, Some(10))),
            Winner::Local
        );
        assert_eq!(
            Lww::decide(&rec(None, Some(10)), &remote(None, Some(10))),
            Winner::Local
        );
        assert_eq!(
            Lww::decide(&rec(None, None), &remote(None, None)),
            Winner::Local
        );
    }

    #[test]
    fn backoff_is_bounded() {
        for attempts in 0..40 {
            let ms = backoff_ms(attempts);
            assert!((1..=300_000).contains(&ms), "attempts={attempts} ms={ms}");
        }
    }
}
