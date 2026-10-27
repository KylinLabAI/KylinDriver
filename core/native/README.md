# native

Platform-native bridges compiled into the platform binary and exposed through
the same provider trait as the Rust connectors:

- **iCloud (CloudKit)** — Swift/ObjC bridge for iOS and macOS only. iCloud has
  no web API; this connector stores data in the app's own iCloud container and
  is absent from other platforms' binaries.
- **HUAWEI Drive Kit** — OHOS native bridge; other platforms use the REST
  connector in `../cloud/`.

Native bridges contain transport and platform-auth code only. Sync policy,
conflict resolution, and encryption stay in the Rust kernel.
