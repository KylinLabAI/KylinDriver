# Changelog

## 0.1.0

- Initial release: thin Dart/Flutter binding over the `libkylindriver` C ABI (no
  storage, sync, conflict or crypto logic lives in this package).
- `StorageClient` mirror of the five core operations (`connect`, `put`, `get`,
  `delete`, `sync`) plus the status stream.
- Copy-paste UI: the `pickProvider()` storage chooser and the
  `StorageStatusCard` sync indicator.
- Connectors surfaced by the core: WebDAV, Google Drive, OneDrive and HUAWEI
  Drive; iCloud (CloudKit) only where the native bridge is compiled in.
