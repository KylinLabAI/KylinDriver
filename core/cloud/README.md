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
  Every native platform, OHOS included, uses this REST connector; there is no
  OHOS native bridge in v0.1.

## Resumable uploads (R-14)

Every connector implements the same provider trait, so `StorageClient` behaves
identically regardless of backend. Remote version markers (etag / version id)
are the primary input to the LWW conflict rule.

`Connector` exposes a resumable contract — `begin_chunked` / `write_chunk` /
`finish_chunked` / `abort_chunked` — and `StorageClient::upload_chunked` drives
it, persisting the part cursor and a SHA-256 fingerprint of the body in the
`chunk_manifests` row. An interrupted call resumes only for the same bytes; a
different body, an explicit `restart`, or an expired provider session discards
the old session instead of splicing parts together.

- **Google Drive** — native `uploadType=resumable` sessions; each part is a
  `PUT` with `Content-Range`, and `308 Resume Incomplete` is accepted.
- **OneDrive** — native Graph `createUploadSession`; parts are `PUT` with
  `Content-Range` and `202 Accepted` is accepted.
- **WebDAV / HUAWEI Drive** — neither exposes a resumable-session protocol
  (Drive Kit v1 documents whole-object `form=content` only). These stage each
  part under the hidden `.kylindriver-staging/` tree and commit with one final
  write, then delete the staged parts. The staging tree is filtered out of every
  listing, so it never appears as user content, and `finish_chunked` treats an
  already byte-complete target as a successful commit so a crash between commit
  and cleanup cannot wedge the retry loop.

Part sizes are provider defaults (8 MiB for Drive/WebDAV/Drive Kit, 10 MiB for
Graph, both satisfying the providers' required multiples). Real-account
verification for the Drive Kit staging adapter is still outstanding.

