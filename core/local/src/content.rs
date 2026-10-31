//! Content-addressed blob store: on-disk cache on native, in-memory on wasm.
//!
//! The sync engine and public API only ever touch stored bytes through this seam,
//! so the browser build (no `std::fs`) keeps content in memory while native builds
//! keep the durable content-addressed cache (tech_design.md §3.5, §4).

use crate::error::{KdError, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
#[cfg(feature = "native")]
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Content-addressed store. `write` returns the reference (sha256 hex) recorded as a
/// record's `content_ref`; `read`/`exists`/`remove` address bytes by that reference.
pub trait BlobStore: Send + Sync {
    fn write(&self, bytes: &[u8]) -> Result<String>;
    fn read(&self, content_ref: &str) -> Result<Vec<u8>>;
    fn exists(&self, content_ref: &str) -> bool;
    fn remove(&self, content_ref: &str) -> Result<()>;
}

/// SHA-256 hex content reference, shared by both backends so a blob written on one
/// is addressable identically on the other.
fn content_ref_for(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// In-memory store for hosts without a filesystem (the browser/WASM build). Content
/// lives for the process lifetime only — the honest persistence the web target
/// offers until a durable host backend (IndexedDB/OPFS) is wired.
#[derive(Default)]
pub struct MemoryBlobStore {
    map: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemoryBlobStore {
    pub fn new() -> MemoryBlobStore {
        MemoryBlobStore::default()
    }
}

impl BlobStore for MemoryBlobStore {
    fn write(&self, bytes: &[u8]) -> Result<String> {
        let content_ref = content_ref_for(bytes);
        let mut map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("blob store poisoned"))?;
        map.entry(content_ref.clone())
            .or_insert_with(|| bytes.to_vec());
        Ok(content_ref)
    }

    fn read(&self, content_ref: &str) -> Result<Vec<u8>> {
        let map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("blob store poisoned"))?;
        map.get(content_ref)
            .cloned()
            .ok_or_else(|| KdError::storage(format!("blob {content_ref} is missing")))
    }

    fn exists(&self, content_ref: &str) -> bool {
        self.map
            .lock()
            .map(|map| map.contains_key(content_ref))
            .unwrap_or(false)
    }

    fn remove(&self, content_ref: &str) -> Result<()> {
        let mut map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("blob store poisoned"))?;
        map.remove(content_ref);
        Ok(())
    }
}

/// Filesystem store: content-addressed files under `dir`, written through a temp
/// file and renamed into place so a torn write never surfaces as a valid blob.
#[cfg(feature = "native")]
pub struct FsBlobStore {
    dir: PathBuf,
}

#[cfg(feature = "native")]
impl FsBlobStore {
    pub fn new(dir: &Path) -> Result<FsBlobStore> {
        std::fs::create_dir_all(dir)?;
        Ok(FsBlobStore {
            dir: dir.to_path_buf(),
        })
    }

    fn path(&self, content_ref: &str) -> PathBuf {
        self.dir.join(content_ref)
    }
}

#[cfg(feature = "native")]
impl BlobStore for FsBlobStore {
    fn write(&self, bytes: &[u8]) -> Result<String> {
        let content_ref = content_ref_for(bytes);
        let final_path = self.path(&content_ref);
        if final_path.exists() {
            return Ok(content_ref);
        }
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self
            .dir
            .join(format!(".{}.{}.tmp", content_ref, uuid::Uuid::new_v4()));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &final_path)?;
        Ok(content_ref)
    }

    fn read(&self, content_ref: &str) -> Result<Vec<u8>> {
        std::fs::read(self.path(content_ref))
            .map_err(|_| KdError::storage(format!("blob {content_ref} is missing")))
    }

    fn exists(&self, content_ref: &str) -> bool {
        self.path(content_ref).exists()
    }

    fn remove(&self, content_ref: &str) -> Result<()> {
        match std::fs::remove_file(self.path(content_ref)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(KdError::storage(format!("cannot remove blob: {err}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_is_content_addressed_and_dedupes() {
        let store = MemoryBlobStore::new();
        let first = store.write(b"payload").unwrap();
        assert_eq!(first, content_ref_for(b"payload"));
        assert!(store.exists(&first));
        assert_eq!(store.read(&first).unwrap(), b"payload");
        // Rewriting identical bytes returns the same ref and keeps one copy.
        let second = store.write(b"payload").unwrap();
        assert_eq!(first, second);
        store.remove(&first).unwrap();
        assert!(!store.exists(&first));
        assert_eq!(
            store.read(&first).unwrap_err().code,
            crate::error::KdCode::Storage
        );
    }

    #[test]
    fn memory_store_missing_read_is_storage_error() {
        let store = MemoryBlobStore::new();
        assert_eq!(
            store.read("nope").unwrap_err().code,
            crate::error::KdCode::Storage
        );
        // Removing a blob that is not there is not an error.
        assert!(store.remove("nope").is_ok());
    }
}
