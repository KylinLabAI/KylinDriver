# cloud

Cloud connector sources that compile into the same Rust kernel and shared
library:

- **WebDAV** — NAS (Synology / QNAP / TrueNAS / Nextcloud / ownCloud / Seafile)
  and Jianguoyun, using HTTP with Basic/Digest auth.
- **Google Drive** — REST + OAuth 2.0 PKCE.
- **OneDrive** — Microsoft Graph + OAuth 2.0 PKCE.
- **HUAWEI Drive** — Drive Kit REST + HMS OAuth; OHOS uses the native bridge in
  `../native/`.

Every connector implements the same provider trait, so `StorageClient` behaves
identically regardless of backend. Remote version markers (etag / version id)
are the primary input to the LWW conflict rule.
