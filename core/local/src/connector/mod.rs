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

    fn begin_chunked(&self, _path: &str, _total: u64) -> Result<ChunkSession> {
        Err(KdError::unsupported(
            "chunked upload is not implemented by this connector",
        ))
    }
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
}
