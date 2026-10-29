# cloud

Cloud connector sources that compile into the same Rust kernel and shared
library:

- **WebDAV** — NAS (Synology / QNAP / TrueNAS / Nextcloud / ownCloud / Seafile)
  and Jianguoyun, using HTTP with Basic/Digest auth.
- **Google Drive** — REST + OAuth 2.0 PKCE.
- **OneDrive** — Microsoft Graph + OAuth 2.0 PKCE.
- **HUAWEI Drive** — Drive Kit REST + HMS OAuth 2.0 PKCE
  (`core/local/src/connector/huawei.rs`): sign-in reuses the shared PKCE core,
  logical paths resolve to `fileId`s from the drive root, and the provider's
  revision token is the LWW marker replayed as `If-Match`. Resumable chunked
  uploads are not implemented yet — `begin_chunked` reports `KD_E_UNSUPPORTED`.
  HUAWEI mobile (OHOS) uses the native bridge in `../native/`.

Every connector implements the same provider trait, so `StorageClient` behaves
identically regardless of backend. Remote version markers (etag / version id)
are the primary input to the LWW conflict rule.
