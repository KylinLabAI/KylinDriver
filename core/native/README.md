# native

Platform-native bridges compiled into the platform binary and exposed through
the same provider trait as the Rust connectors:

- **iCloud (CloudKit)** — `icloud/KDICloudBridge.swift`, for iOS and macOS only.
  iCloud has no web API; this connector stores data in the app's own iCloud
  container and is absent from other platforms' binaries.
- **HUAWEI Drive** — no native bridge exists in v0.1; every native platform,
  OHOS included, uses the REST connector in `../local/src/connector/huawei.rs`.

Native bridges contain transport and platform-auth code only. Sync policy,
conflict resolution, and encryption stay in the Rust kernel.

## iCloud bridge contract

`icloud/KDICloudBridge.swift` is compiled into a static archive by
`core/local/build.rs` and linked into `libkylindriver` only when the
`icloud-bridge` cargo feature is on:

```bash
KYLINDRIVER_CARGO_FEATURES=icloud-bridge python scripts/build.py build
```

The feature is off by default so the standard test gate and non-Apple builds
never need the Swift toolchain; `scripts/build.py` refuses
`KYLINDRIVER_CARGO_FEATURES=icloud-bridge` outside a macOS/iOS host.

- **Protocol** — one JSON request in, one JSON reply out, over
  `kd_icloud_call` / `kd_icloud_free` (`core/local/src/connector/icloud.rs`
  owns the Rust half). Error replies carry the numeric code of
  `tech_design.md §3.8`, so a bridge failure arrives typed instead of as a
  string. Those two symbols are internal to `libkylindriver`: they appear in no
  generated header and are not part of the C ABI.
- **Storage model** — one `CKRecord` of type `KDFile` per path in the app's
  private database, addressed by a record name derived from the path (SHA-256
  hex). Resolving a path therefore uses a strongly consistent fetch, never a
  query: CloudKit updates query indexes asynchronously, so a query can report a
  just-written path as missing and the kernel would honour that as a real
  deletion. A file uploaded through the chunked ops is stored as
  `chunked = 1` metadata plus one `KDFilePart` record per part (record name
  `<file record name>.<session>.p<index>`, fields `path`, `session`, `part`,
  `content`; `KDFile` then carries no asset). The part name is a pure function
  of (path, session, index), so a replayed `writePart` overwrites the
  acknowledged bytes instead of minting a second record, while an overwrite
  stages its parts under a new session *beside* the committed file rather than
  on top of it — a failed or aborted overwrite cannot corrupt the version still
  being served, and aborting a session whose commit already landed is a no-op
  because that session's parts are the live file. Parts are the committed
  file's bytes: `writeCommit` proves every part of its session landed before it
  publishes the metadata record, so a large file never becomes one oversized
  CloudKit asset.
- **Resumable transfer** — uploads open a session (`writeBegin`, reply carries
  the session token), replay parts (`writePart`), and publish only when every
  part of that session is present (`writeCommit`); abandoned sessions are
  dropped with `writeAbort`. The kernel's chunk manifest persists the cursor and
  session token, so a crash resumes at the last acknowledged part. Downloads
  plan their geometry (`readBegin`: size, `chunked`, part count, part size) and
  fetch bounded slices (`readPart`); an inline asset written by another client
  is sliced out of the file CloudKit already materialised on disk, so reading a
  large file never loads it whole into memory. Reads reject parts whose session
  does not match the committed metadata, so leftovers from an abandoned upload
  can never be served as file content.
- **Version marker** — `"{modificationDateMs}|{recordChangeTag}"`, the timestamp
  zero-padded to a fixed width so lexicographic order equals numeric. CloudKit
  documents `recordChangeTag` as an unordered token that only distinguishes two
  versions of one record, while the kernel ranks markers lexicographically
  (`Lww::decide`), so the server timestamp is the ordering key and the tag is
  replayed by the bridge as its own optimistic guard
  (`.ifServerRecordUnchanged` → `KD_E_STALE`). Writes, chunked commits, and
  chunked session opens are guarded server-side; deletes use a best-effort
  client-side check (CloudKit has no delete token).
- **Limits** — every CloudKit operation carries a request timeout (30s) and a
  reply deadline (90s); on a deadline the bridge cancels the operation and
  returns `KD_E_NETWORK` rather than pinning the caller's thread, which
  `kd_client_free` joins. The inline `read` / `write` ops cross base64 bodies up
  to 16 MiB in both directions and refuse larger bodies with `KD_E_UNSUPPORTED`;
  callers above that size use the chunked ops, whose part size is 16 MiB. A
  chunked upload therefore also needs the part-record `path` field to be
  Queryable (cleanup of abandoned parts queries it); reads and commits do not
  depend on that index, and a cleanup query that fails (for example because the
  index is not deployed) leaves orphan parts that hold quota but can never be
  served as content.
- **Container schema** — the bridge does not create the schema. The container
  must define the `KDFile` record type with `path` (`String`) marked
  **Queryable** and **Sorts First** (the list query filters and sorts on it),
  `size` (`Int64`), `mtimeMs` (`Int64`), `content` (`Asset`), `chunked`
  (`Int64`), `chunkCount` (`Int64`), `chunkSize` (`Int64`), `chunkSession`
  (`String`), plus the `KDFilePart` record type with `path` (`String`,
  **Queryable**), `session` (`String`), `part` (`Int64`), `mtimeMs` (`Int64`),
  and `content` (`Asset`), and be deployed to production. A missing type or
  index fails reads, writes, and the list query with `unknownEntityType` /
  `queryBadFields`; the only operation that merely degrades is orphan-part
  cleanup, which is best effort and never affects correctness (see Limits).
- **Host requirements** — the app must hold the
  `com.apple.developer.icloud-container-identifiers` entitlement; the first
  identifier in that array names the container. `KD_ICLOUD_CONTAINER_ID`
  overrides it for a host that holds several containers, but a shipped app
  cannot set its own environment, so the entitlement is the real source. A
  missing container or entitlement makes `probe` report
  `KD_E_PROVIDER_UNAVAILABLE`, so the chooser hides the row instead of failing
  mid-sync.
- **Verification status** — the Rust tests drive the connector through a faithful
  `FakeCloudKit` transport double (path-derived record names, non-monotonic
  change tags, composite fixed-width markers, opaque cursors, staged parts,
  typed failures), so the connector/protocol half is proven, including
  multi-part upload, replay, abort, refused partial commits, and part-assembled
  reads. The CloudKit-specific surface the double cannot reach — the
  `path ==/BEGINSWITH` predicate, the Queryable/Sorts-First index acceptance,
  `.ifServerRecordUnchanged` → `KD_E_STALE` round trip, the operation
  timeouts/`cancel()`, the CKAsset byte round trip, the `KDFilePart` record
  round trip and `CKFetchRecordsOperation` batching, the shape of the
  server-assigned `modificationDate`, and the inline-asset slice path
  (`FileHandle` over `CKAsset.fileURL`) — still needs one pass against a real
  entitled, signed container before an iCloud build ships. A green test suite
  does not by itself prove the live wire contract.

## Apple delivery lanes

The Apple lanes turn the feature on, so the binaries they publish actually carry
a CloudKit provider:

- `.github/workflows/ci.yml` — the RC `build-libs` job sets
  `KYLINDRIVER_CARGO_FEATURES=icloud-bridge` on the darwin/ios rows only, so the
  staged `darwin-arm64` / `darwin-x64` slices carry the bridge. The `test` job
  stays unbridged on purpose: the wrapper samples link the plain core, and only
  the delivered slices are bridged.
- `.github/workflows/release.yml` — the official `build-libs` job does the same,
  so the released darwin slices are bridged too.
- `.woodpecker/ci-macos.yaml` — exports the feature before the darwin builds,
  keeps it on for the `ios-arm64` slice, and unsets it before the Android slice
  (the feature is Apple-only).

A slice built without the feature has no CloudKit provider at all: the Rust
connector is present but its bridge symbols are missing, so the provider never
registers. There is no runtime switch.

Residual: these rows need macOS runners with Xcode and a provisioned CloudKit
container. The desktop host this repository is developed on cannot compile,
link or execute the Swift bridge, so the lane configuration is review-only
there.
