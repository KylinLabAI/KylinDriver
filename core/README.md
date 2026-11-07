# core/

The single compute layer of KylinDriver. Every connector, chunked upload,
conflict decision, encryption operation, and offline-queue transition happens
here; language wrappers only forward calls across the C ABI.

## Layout

| Path | Purpose |
|------|---------|
| `local/` | Local-first Rust kernel: `StorageClient` API, sync engine, offline queue, crypto vault, FFI adapter |
| `cloud/` | Provider design notes: WebDAV (NAS + Jianguoyun), Google Drive, OneDrive, HUAWEI Drive. The Rust implementations live in `local/src/connector/` |
| `native/` | Platform-native bridges compiled into the platform binary: iCloud (CloudKit) on iOS/macOS only. HUAWEI Drive has no native bridge in v0.1 (REST connector only) |

The Rust sources build one shared library, `libkylindriver.{so,dylib,dll}`, plus
the generated C header `kylindriver.h`. The C ABI is the only cross-language
contract, so every wrapper produces byte-identical results.

## Rules

- `core/` MUST stay standalone — it never imports or depends on a wrapper.
- Connector logic, chunking, LWW conflict resolution, encryption, and queue
  handling live here; wrappers must not reimplement any of it.
- Tokens and passphrases are never persisted by the core in plaintext; they are
  referenced through the host platform's secure store.
