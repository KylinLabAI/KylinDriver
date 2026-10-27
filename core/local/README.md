# local

Local-first Rust kernel sources (crate `kylindriver`): the `StorageClient`
surface, provider registry, sync engine, offline write queue, LWW conflict
resolver, crypto vault, and the C-ABI adapter.

- All reads and writes hit the local copy first; the network is only used by the
  sync worker.
- Per-record sync metadata is versioned (`policy_version`, remote etag/version,
  local mtime, last-synced snapshot) so multi-device features can be added
  without a destructive migration.
- This directory is part of the Rust core — it is NOT a C/C++ library and has no
  CMake build.
