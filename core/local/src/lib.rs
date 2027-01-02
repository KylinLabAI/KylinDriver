#![allow(non_camel_case_types)]
//! KylinDriver BYOS client storage SDK core.
//!
//! One local-first storage client with a C ABI, five provider families behind a
//! single connector trait, a durable offline queue, LWW conflict resolution, and
//! an optional zero-knowledge privacy lock.

pub mod api;
pub mod connector;
pub mod content;
pub mod cred;
pub mod error;
// Every extern "C" entry point is a raw-pointer boundary whose contract is
// documented once in `docs/engineering/module/ffi-adapter.md`; repeating a
// `# Safety` block on all 20 functions would only duplicate that contract.
#[allow(clippy::missing_safety_doc)]
pub mod ffi;
pub mod logger;
pub mod meta;
pub mod model;
pub mod oauth;
pub mod relay;
pub mod sync;
pub mod vault;

pub use api::{
    normalize_path, ClientConfig, ConnectRequest, ListItem, ListPage, StorageClient, SyncOptions,
};
pub use connector::{Connector, KindInfo, KINDS};
#[cfg(feature = "native")]
pub use content::FsBlobStore;
pub use content::{BlobStore, MemoryBlobStore};
pub use error::{KdCode, KdError, Result};
pub use logger::{Level, Logger};
pub use model::{
    ChunkManifest, Lww, Page, ProbeInfo, ProviderConfig, QueueItem, Record, RemoteEntry,
    StatusEvent, StatusKind, Winner, POLICY_VERSION, SCHEMA_VERSION,
};

/// Semantic version from the crate manifest.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Packed `0x00MMmmpp` version for `kd_version()`.
pub const fn version_packed() -> u32 {
    let major = 0u32;
    let minor = 1u32;
    let patch = 2u32;
    (major << 16) | (minor << 8) | patch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_manifest() {
        assert_eq!(VERSION, "0.1.2");
        assert_eq!(version_packed(), 0x0000_0102);
    }

    #[test]
    fn public_api_is_reachable() {
        let config = ClientConfig::new(std::env::temp_dir().to_string_lossy().to_string());
        assert_eq!(config.interval_ms, 60_000);
        assert_eq!(KINDS.len(), 5);
        assert_eq!(normalize_path("a/b").unwrap(), "a/b");
    }
}
