//! iCloud (CloudKit) connector gate (tech_design.md §3.6).
//!
//! The CloudKit bridge is a Swift target compiled only into Apple binaries and
//! wired in by the host app. This module supplies the typed gate: on every
//! platform without the bridge, `probe` reports unavailable and operations
//! return `KD_E_PROVIDER_UNAVAILABLE`; the chooser hides the row.

use crate::connector::{Connector, KindInfo};
use crate::error::{KdError, Result};
use crate::model::{ChunkSession, Page, ProbeInfo};

pub struct ICloudConnector;

impl ICloudConnector {
    pub fn new() -> ICloudConnector {
        ICloudConnector
    }

    fn err(&self) -> KdError {
        KdError::unavailable(
            "iCloud Drive requires the CloudKit bridge and a provisioning entitlement",
        )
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

    fn probe(&self) -> Result<ProbeInfo> {
        Ok(ProbeInfo {
            kind: "icloud".into(),
            label: "iCloud Drive (CloudKit container)".into(),
            available: false,
            detail: "CloudKit bridge is not linked into this binary".into(),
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

    fn begin_chunked(&self, _path: &str, _total: u64) -> Result<ChunkSession> {
        Err(self.err())
    }
}

/// Descriptor lookup used by the chooser path.
pub fn icloud_descriptor() -> Option<&'static KindInfo> {
    crate::connector::kind_info("icloud")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_is_honest_and_typed() {
        let c = ICloudConnector::new();
        let probe = c.probe().unwrap();
        assert!(!probe.available);
        assert!(probe.detail.contains("CloudKit"));
        assert_eq!(
            c.read("a").unwrap_err().code,
            crate::error::KdCode::ProviderUnavailable
        );
    }
}
