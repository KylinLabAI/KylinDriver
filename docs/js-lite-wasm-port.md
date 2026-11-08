# Core WASM port + js-lite wrapper — delivered

- **Task:** TASK-405 — land the `wrappers/js-lite` thin web wrapper and the
  prerequisite **core WASM port** it depends on.
- **Status:** **Delivered.** This document supersedes the "Not feasible as a thin
  wrapper" verdict in
  [`js-lite-wasm-feasibility.md`](js-lite-wasm-feasibility.md). That assessment was
  correct *before* this work stream: the blockers it listed (B1–B6) are now resolved
  one-for-one, so the browser target builds, runs, and is tested. What follows maps
  each blocker to its fix and states the **honest capability boundary**.

## 1. What the web build does today

The web build runs the **full local-first core compiled to
`wasm32-unknown-unknown`**:

- put / get / list / delete over the content store (in memory by default, or the
  host's persistent backend via `KdClient.withStorage()`);
- the durable local queue, last-write-wins merge, and status events;
- the privacy lock (AES-GCM + Argon2) sealing content transparently;
- the §4.1 provider chooser and §4.6 status-card UI bindings, byte-identical to the
  Go/Dart/Swift wrappers.

`connect()` / `connect_webdav()` on wasm **persists the WebDAV provider row locally**
(credentials kept in an in-memory store) and skips live verification, so the local
pipeline is real and testable end to end.

### Honest boundary: remote I/O is host-supplied

Reaching a real server needs a transport. The kernel is blocking by design (no async
runtime), while a browser `fetch` resolves asynchronously, so the SDK cannot call
`fetch` itself. The host instead calls
`KdClient.attach_transport(providerId, transport)` with a **synchronous** connector
object — in a browser that means running the SDK in a worker, where synchronous XHR
is permitted, or bridging to one. Once attached, a remote `get`, a merged `list`, and
a sync flush reach the host's store for real (plan §9.1 R-01); the object contract is
documented in [`host_connector.rs`](../wrappers/js-lite/src/host_connector.rs).

Without a transport every provider kind still resolves to an `UnavailableConnector`,
so a remote read, a merged list, or a sync pass that must reach the server returns
the typed error `KD_E_PROVIDER_UNAVAILABLE` (code 4) rather than hanging or
fabricating bytes. The smoke test asserts exactly this: a not-cached `get` and a
`sync` flush both surface code 4, and the status card renders the "Problem syncing"
state.

The `Connector` trait plus `SyncEngine::register_connector` **is** the transport seam,
so the host transport is an additive registration: the queue, LWW, vault, and status
paths are unchanged.

## 2. The single gating switch

Native-vs-web is one cargo feature, not a scatter of `cfg` attributes:

```toml
[features]
default = ["native"]
native  = ["rusqlite", "reqwest", "md-5"]   # all three deps optional
```

- Native builds (and the `cargo test/clippy --workspace` gate) keep `default`, so
  **nothing changes** on the host: SQLite metadata, on-disk blobs, blocking `reqwest`
  connectors, the background sync worker, and the OS keychain all stay.
- The web build uses `--no-default-features`, which drops `rusqlite`/`reqwest` from
  the graph and selects the host backends (memory unless the host supplies
  persistent stores).
- `cfg(target_arch = "wasm32")` remains only for the credential/keyring seam (already
  there) and the wall clock (see B0 below).

## 3. Blocker-by-blocker resolution

| # | Blocker (from the feasibility doc) | Resolution landed here |
|---|--------------------------------------|------------------------|
| B0 | `std::time::SystemTime::now()` **aborts at runtime** on `wasm32-unknown-unknown` (not caught by a build-only check) | `model::now_ms()` uses `js_sys::Date::now()` under `cfg(target_arch = "wasm32")`; native path unchanged. Caught by the Node smoke test, which runs the real wasm. |
| B1 | `getrandom` / `uuid` need a wasm RNG | Target-specific deps: `getrandom = { 0.2, features = ["js"] }` and `uuid` `js` feature (`Cargo.toml`, `[target.'cfg(target_arch = "wasm32")'.dependencies]`). |
| B2 | Bundled SQLite is unconditional and hard-wired | `rusqlite`/`SqliteStore` gated behind `native`; `StorageClient::new` selects `HostKvStore(MemoryKv)` on wasm. The `MetaStore` abstraction is now actually wired for runtime selection. |
| B3 | Connectors use blocking `reqwest` | `cloud`/`huawei`/`webdav` modules and imports gated behind `native` (`connector/mod.rs`); `icloud` stays (no `reqwest`) so `runtime_probe` still answers. Wasm `connector_for` returns `UnavailableConnector` per kind until the host registers one — that registry is the transport seam. |
| B4 | Sync engine runs an OS-thread worker | The worker thread, `kick` channel, and `shutdown` join are `cfg(native)`. On wasm `request_sync` runs `flush_all()` **and** a `sync_pass()` inline (host-driven, no thread — matching the native worker's `handle_request`), and `start`/`kick`/`shutdown` are no-ops; a whole-pass re-entrancy flag rejects a status callback that re-enters `sync()`. |
| B5 | Delivery model is a C-ABI lib, not `.wasm` | js-lite is its **own** `#[wasm_bindgen]` surface (`KdClient`), not a reuse of the `kd_*` header. The `kd_*` C ABI and `ffi.rs` are untouched — the OAuth core now lives in the platform-neutral `oauth` module and the `kd_*` oauth methods share it, so `ffi.rs` still compiles on wasm. |
| B6 | Blob store + file logger use `std::fs` | New `content.rs`: a `BlobStore` trait with `MemoryBlobStore` (always) + `FsBlobStore` (`native`). `sync.rs`/`api.rs` talk only through the seam. Wasm uses `NullLogger` (the existing `FileLogger` is native-selected) and does **not** require a `data_dir`. |

## 4. js-lite wrapper shape

`wrappers/js-lite` is a **standalone crate** with its own `[workspace]` table, so it is
excluded from the root workspace and the host `--workspace` gate stays untouched.

- Depends on `kylindriver` by path with `default-features = false`.
- `src/lib.rs`: `#[wasm_bindgen] pub struct KdClient { inner: Arc<StorageClient> }`
  over the local-first surface (connect / put / get / list / delete / sync /
  queue_stats / vault_* / providers / last_status / subscribe_status / client_id),
  plus `oauth_start` / `oauth_complete` and the `withStorageAndOAuth` constructor.
  Structured results cross the boundary as JSON; errors cross as a JS `Error` with a
  numeric `.code`.
- `ui/chooser.js` + `ui/status-card.js` hold the byte-identical §4.1 / §4.6 copy.
- Built with `cargo build --target wasm32-unknown-unknown --release` + `wasm-bindgen
  --target nodejs` (scripted in `build-wasm.sh`); no `wasm-pack` needed.

## 5. Build & test

```sh
# Core compiles for the browser, warning-free, without the native feature set:
cargo build -p kylindriver --target wasm32-unknown-unknown \
  --no-default-features --lib --release

# js-lite → wasm + Node bindings, then the real-runtime smoke test (no browser):
cd wrappers/js-lite && npm run build && npm test
```

The Node smoke test is the runtime proof that a build-only check cannot give: it
loads the generated `pkg/` wasm and exercises put/get/list round-trips (exact bytes),
the typed-unavailable boundary (code 4), a sync pass that posts a problem card, the
privacy-lock wrong-passphrase rejection (code 8), and the byte-identical UI copy.

The native gate is unchanged and green: `python3 scripts/build.py test`.

## 6. Out of scope for this step

- **Async `fetch` transport:** the attached connector object must answer
  synchronously (a Promise cannot be awaited inside the blocking kernel); the
  contract is in `wrappers/js-lite/src/host_connector.rs`.
- **Persistent web storage:** supplied by the host through
  `KdClient.withStorage(kv, blobs)` — a synchronous metadata map
  (IndexedDB/localStorage-backed) and a content store keyed by the kernel's sha256
  ref (OPFS files via a worker's sync access handle). Both `HostKv` and `BlobStore`
  implementations are synchronous by necessity (see `src/host_storage.rs`); a
  plain `new KdClient()` still keeps everything in process memory.
- **Cloud providers on web:** implemented (plan §9.1 R-03). The OAuth 2.0 PKCE core
  is a platform-neutral module (`core/local/src/oauth.rs`); the token POST goes
  through a `TokenTransport` — `reqwest` on native, a synchronous host object on
  web (`KdClient.withStorageAndOAuth(kv, blobs, http, { clientIds, redirectUris })`).
  `oauth_start` / `oauth_complete` persist the tokens, `connect()` attaches them to
  a provider row local-first, and the cloud REST connector is registered by the
  host through the same `attach_transport()` seam as WebDAV. The host connector
  reads the token with `oauth_credential(providerId)` and refreshes it with
  `oauth_refresh(providerId)` — both use the same host transport, so a long-lived
  session survives token expiry. **Residual runtime requirement (not code):** a
  registered OAuth app per provider (client id + a redirect URI the browser can
  receive, e.g. a custom scheme or HTTPS callback page), and a synchronous
  `fetch`/XHR shim — in a browser that means a worker, because the blocking kernel
  cannot await a Promise.
