# cloud

Provider design notes for the cloud connectors. The Rust implementations live
in the kernel crate (`../local/src/connector/`), not in this folder:

| Provider | Implementation |
|----------|----------------|
| WebDAV | `../local/src/connector/webdav.rs` |
| Google Drive | `../local/src/connector/cloud.rs` |
| OneDrive | `../local/src/connector/cloud.rs` |
| HUAWEI Drive | `../local/src/connector/huawei.rs` |

Provider summary:

- **WebDAV** — NAS (Synology / QNAP / TrueNAS / Nextcloud / ownCloud / Seafile)
  and Jianguoyun, using HTTP with Basic/Digest auth.
- **Google Drive** — REST + OAuth 2.0 PKCE.
- **OneDrive** — Microsoft Graph + OAuth 2.0 PKCE.
- **HUAWEI Drive** — Drive Kit REST + HMS OAuth 2.0 PKCE: sign-in reuses the
  shared PKCE core, logical paths resolve to `fileId`s from the drive root, and
  the provider's revision token is the LWW marker replayed as `If-Match`.
  Resumable chunked uploads are not implemented yet — `begin_chunked` reports
  `KD_E_UNSUPPORTED`. Every native platform, OHOS included, uses this REST
  connector; there is no OHOS native bridge in v0.1.

Every connector implements the same provider trait, so `StorageClient` behaves
identically regardless of backend. Remote version markers (etag / version id)
are the primary input to the LWW conflict rule.
