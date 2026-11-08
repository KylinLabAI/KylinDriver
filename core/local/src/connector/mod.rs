//! Provider connectors behind one trait (tech_design.md §3.3).

// The reqwest-based connectors need sockets and threads, which the browser/WASM
// build does not have, so they are native-only. `icloud` has no network dependency
// (a host bridge) and stays compiled so `runtime_probe` can answer availability.
#[cfg(feature = "native")]
pub mod cloud;
#[cfg(feature = "native")]
pub mod huawei;
pub mod icloud;
#[cfg(feature = "native")]
pub mod webdav;

use crate::error::{KdError, Result};
use crate::model::{ChunkSession, Page, ProbeInfo};

/// Every storage backend implements this trait. All methods are blocking and
/// thread-safe; the sync worker owns retry policy, not the connector.
pub trait Connector: Send + Sync {
    fn kind(&self) -> &'static str;

    /// Availability and honest display metadata for the chooser.
    fn probe(&self) -> Result<ProbeInfo>;

    fn list(&self, prefix: &str, cursor: Option<&str>) -> Result<Page>;

    fn read(&self, path: &str) -> Result<Vec<u8>>;

    /// Write bytes. `expect` is the last known marker for an optimistic write.
    /// Returns the new marker when the provider supplies one.
    fn write(&self, path: &str, bytes: &[u8], expect: Option<&str>) -> Result<Option<String>>;

    fn delete(&self, path: &str, expect: Option<&str>) -> Result<()>;

    /// Open a resumable upload session for `total` bytes (plan §9.4 R-14).
    /// The session is persisted by the caller, so a later process can resume
    /// with `write_chunk` from the part it had reached.
    ///
    /// `expect` is the last known remote marker. Providers that can express a
    /// conditional session refuse to open one when the remote object changed
    /// (Google Drive `If-Match` on resumable initiation; OneDrive pre-checks the
    /// item). Providers without a conditional session (WebDAV, Drive Kit)
    /// ignore it here and apply it as `If-Match` on the final commit of
    /// `finish_chunked`.
    fn begin_chunked(
        &self,
        _path: &str,
        _total: u64,
        _expect: Option<&str>,
    ) -> Result<ChunkSession> {
        Err(KdError::unsupported(
            "chunked upload is not implemented by this connector",
        ))
    }

    /// Upload one zero-based part of `session`. Idempotent per part: replaying a
    /// part that already landed must not corrupt the object.
    fn write_chunk(&self, _session: &ChunkSession, _part: i64, _bytes: &[u8]) -> Result<()> {
        Err(KdError::unsupported(
            "chunked upload is not implemented by this connector",
        ))
    }

    /// Commit the session. Returns the new remote marker when the provider
    /// supplies one.
    ///
    /// `expect` is re-applied at commit time: WebDAV and Drive Kit send it as
    /// `If-Match` on the final write, while Google Drive and OneDrive compare it
    /// against the committed object because their session protocol cannot carry a
    /// conditional header.
    fn finish_chunked(
        &self,
        _session: &ChunkSession,
        _expect: Option<&str>,
    ) -> Result<Option<String>> {
        Err(KdError::unsupported(
            "chunked upload is not implemented by this connector",
        ))
    }

    /// Drop the session and any staged parts. Best effort: never masks the
    /// original error.
    fn abort_chunked(&self, _session: &ChunkSession) -> Result<()> {
        Ok(())
    }
}

/// Part geometry for one zero-based part: `[start, end)` in bytes.
pub fn chunk_range(session: &ChunkSession, part: i64) -> Result<(u64, u64)> {
    if session.chunk_size <= 0 || session.total_parts <= 0 || session.total_size <= 0 {
        return Err(KdError::invalid("chunk session has no parts"));
    }
    if part < 0 || part >= session.total_parts {
        return Err(KdError::invalid(format!(
            "chunk part {part} is outside 0..{}",
            session.total_parts
        )));
    }
    let start = part as u64 * session.chunk_size as u64;
    let end = ((part + 1) as u64 * session.chunk_size as u64).min(session.total_size as u64);
    Ok((start, end))
}

/// Plan a session for `total` bytes using the provider's preferred part size.
/// `session_ref` is filled in by the provider.
pub fn chunk_plan(path: &str, total: u64, chunk_size: u64) -> Result<ChunkSession> {
    if total == 0 {
        return Err(KdError::invalid("chunked upload requires a non-empty body"));
    }
    if chunk_size == 0 {
        return Err(KdError::internal("chunk size must be positive"));
    }
    let total_parts = total.div_ceil(chunk_size);
    Ok(ChunkSession {
        path: path.to_string(),
        session_ref: String::new(),
        chunk_size: chunk_size as i64,
        total_parts: total_parts as i64,
        total_size: total as i64,
    })
}

/// `Content-Range: bytes <start>-<end>/<total>` for one part (end inclusive),
/// shared by the providers that speak HTTP range chunks.
pub fn content_range(start: u64, end_exclusive: u64, total: u64) -> String {
    let end_inclusive = end_exclusive.saturating_sub(1);
    format!("bytes {start}-{end_inclusive}/{total}")
}

/// Hidden sibling tree for staged parts. Keeping every stage under one
/// dedicated directory means user files can never be mistaken for a part, and
/// listings can hide the tree wholesale.
pub const STAGING_PREFIX: &str = ".kylindriver-staging/";

/// Address of a staged part object for providers without a resumable session
/// protocol (WebDAV, Drive Kit). Parts live under [`STAGING_PREFIX`] and the
/// final commit is one atomic write of the reassembled object.
pub fn staged_part_path(path: &str, part: i64) -> String {
    format!(
        "{STAGING_PREFIX}{}.kdpart{part}",
        path.trim_start_matches('/')
    )
}

/// True for any path inside the hidden staging tree, which listings must omit.
pub fn is_staging_path(path: &str) -> bool {
    path.trim_start_matches('/').starts_with(STAGING_PREFIX)
}

/// Compile-time provider registry. The chooser reads this list; unavailable
/// kinds stay visible only through `probe` and are hidden by the UI.
#[derive(Debug, Clone, Copy)]
pub struct KindInfo {
    pub kind: &'static str,
    pub label: &'static str,
    pub display_name: &'static str,
    pub auth_kind: &'static str,
    pub available: bool,
    pub detail: &'static str,
}

pub const KINDS: [KindInfo; 5] = [
    KindInfo {
        kind: "webdav",
        label: "WebDAV",
        display_name: "WebDAV / NAS",
        auth_kind: "basic",
        available: true,
        detail: "Synology, QNAP, TrueNAS, Nextcloud, ownCloud, Seafile, Jianguoyun",
    },
    KindInfo {
        kind: "google_drive",
        label: "Google Drive",
        display_name: "Google Drive",
        auth_kind: "pkce",
        available: true,
        detail: "drive.file scope, app-created files only",
    },
    KindInfo {
        kind: "onedrive",
        label: "OneDrive",
        display_name: "Microsoft OneDrive",
        auth_kind: "pkce",
        available: true,
        detail: "Microsoft Graph, app-folder scope",
    },
    KindInfo {
        kind: "huawei_drive",
        label: "HUAWEI Drive",
        display_name: "HUAWEI Drive",
        auth_kind: "pkce",
        available: true,
        detail: "Drive Kit, HMS account sign-in",
    },
    KindInfo {
        kind: "icloud",
        label: "iCloud Drive",
        display_name: "iCloud Drive (CloudKit container)",
        auth_kind: "icloud_container",
        available: false,
        detail: "requires the Apple CloudKit bridge and entitlement",
    },
];

pub fn kind_info(kind: &str) -> Option<&'static KindInfo> {
    KINDS.iter().find(|k| k.kind == kind)
}

pub fn require_kind(kind: &str) -> Result<&'static KindInfo> {
    kind_info(kind).ok_or_else(|| KdError::invalid(format!("unknown provider kind: {kind}")))
}

/// Availability this binary can actually offer for `kind`.
///
/// Every kind is decided at build time, except iCloud: its bridge must be linked
/// into the binary *and* the host app must hold the container entitlement, both
/// runtime properties (tech_design.md §3.6). `None` means the registry flag is
/// the answer; `Some` is a live probe that overrides it.
pub fn runtime_probe(kind: &str) -> Option<ProbeInfo> {
    match kind {
        "icloud" => Some(
            icloud::ICloudConnector::new()
                .probe()
                .unwrap_or_else(|err| ProbeInfo {
                    kind: "icloud".into(),
                    label: icloud::ICLOUD_LABEL.into(),
                    available: false,
                    detail: err.message,
                }),
        ),
        _ => None,
    }
}

/// A connector for a provider kind that this build does not ship. Every
/// operation returns a typed error instead of silently degrading.
pub struct UnavailableConnector {
    info: &'static KindInfo,
}

impl UnavailableConnector {
    pub fn new(info: &'static KindInfo) -> UnavailableConnector {
        UnavailableConnector { info }
    }

    fn err(&self) -> KdError {
        KdError::unavailable(format!(
            "{} is not available: {}",
            self.info.display_name, self.info.detail
        ))
    }
}

impl Connector for UnavailableConnector {
    fn kind(&self) -> &'static str {
        self.info.kind
    }

    fn probe(&self) -> Result<ProbeInfo> {
        Ok(ProbeInfo {
            kind: self.info.kind.to_string(),
            label: self.info.display_name.to_string(),
            available: false,
            detail: self.info.detail.to_string(),
        })
    }

    fn list(&self, _prefix: &str, _cursor: Option<&str>) -> Result<Page> {
        Err(self.err())
    }

    fn read(&self, _path: &str) -> Result<Vec<u8>> {
        Err(self.err())
    }

    fn write(&self, _path: &str, _bytes: &[u8], _expect: Option<&str>) -> Result<Option<String>> {
        Err(self.err())
    }

    fn delete(&self, _path: &str, _expect: Option<&str>) -> Result<()> {
        Err(self.err())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_all_five_families() {
        assert_eq!(KINDS.len(), 5);
        for kind in [
            "webdav",
            "google_drive",
            "onedrive",
            "huawei_drive",
            "icloud",
        ] {
            assert!(kind_info(kind).is_some(), "missing {kind}");
        }
        assert!(kind_info("webdav").unwrap().available);
        assert!(kind_info("google_drive").unwrap().available);
        assert!(kind_info("onedrive").unwrap().available);
        assert!(kind_info("huawei_drive").unwrap().available);
        // iCloud needs the Apple CloudKit bridge and stays unavailable here.
        assert!(!kind_info("icloud").unwrap().available);
    }

    #[test]
    fn unavailable_connector_is_typed() {
        let info = kind_info("onedrive").unwrap();
        let c = UnavailableConnector::new(info);
        assert!(!c.probe().unwrap().available);
        assert_eq!(
            c.list("", None).unwrap_err().code,
            crate::error::KdCode::ProviderUnavailable
        );
        assert_eq!(
            c.read("a").unwrap_err().code,
            crate::error::KdCode::ProviderUnavailable
        );
    }

    #[test]
    fn unknown_kind_is_invalid_arg() {
        assert_eq!(
            require_kind("dropbox").unwrap_err().code,
            crate::error::KdCode::InvalidArg
        );
    }

    #[test]
    fn chunk_plan_splits_into_whole_parts() {
        let session = chunk_plan("a/b.bin", 25, 10).unwrap();
        assert_eq!(session.total_parts, 3);
        assert_eq!(session.total_size, 25);
        assert_eq!(chunk_range(&session, 0).unwrap(), (0, 10));
        assert_eq!(chunk_range(&session, 1).unwrap(), (10, 20));
        assert_eq!(chunk_range(&session, 2).unwrap(), (20, 25));
        assert_eq!(
            chunk_range(&session, 3).unwrap_err().code,
            crate::error::KdCode::InvalidArg
        );
        assert_eq!(
            chunk_range(&session, -1).unwrap_err().code,
            crate::error::KdCode::InvalidArg
        );
        assert_eq!(
            chunk_plan("empty", 0, 10).unwrap_err().code,
            crate::error::KdCode::InvalidArg
        );
    }

    #[test]
    fn content_range_is_inclusive() {
        assert_eq!(content_range(0, 10, 25), "bytes 0-9/25");
        assert_eq!(content_range(20, 25, 25), "bytes 20-24/25");
    }

    #[test]
    fn staged_parts_live_in_one_hidden_tree() {
        assert_eq!(
            staged_part_path("docs/report.pdf", 7),
            ".kylindriver-staging/docs/report.pdf.kdpart7"
        );
        assert!(is_staging_path(
            ".kylindriver-staging/docs/report.pdf.kdpart7"
        ));
        assert!(!is_staging_path("docs/report.pdf"));
    }
}
