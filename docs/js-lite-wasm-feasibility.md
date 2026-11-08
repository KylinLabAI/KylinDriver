# js-lite (Web/WASM) wrapper — feasibility assessment

> **Superseded — delivered.** This was the pre-implementation assessment. The core
> WASM port it recommended has since landed; see
> [`js-lite-wasm-port.md`](js-lite-wasm-port.md) for the delivered architecture and
> how blockers B1–B6 were resolved. The analysis below is kept as the decision record
> of *why* a dedicated port (not a thin wrapper) was required.

- **Task:** TASK-405 — assess whether the `wrappers/js-lite` thin wrapper + UI
  bindings can be delivered, the way the Dart/Swift/Kotlin/Node/Go wrappers were.
- **Scope of this document:** a feasibility decision, **not** an implementation.
  No js-lite wrapper or core change is introduced here.
- **Verdict:** **Not feasible as a thin wrapper.** js-lite is *not* the same kind
  of binding as the other five languages, and the core does not currently build or
  run for `wasm32-unknown-unknown`. Delivering "Web/WASM" requires a dedicated
  **core WASM port** work stream first. Details, evidence, and options below.

## 1. What "js-lite" was defined to be

The repo describes js-lite as the browser/web build of the kernel, distinct from
the Node wrapper:

- `README.md:62` — "Build for the web | `wrappers/js-lite` | **wasm-bindgen build
  of the core**".
- `README.md:96` — "Web wrapper (`wrappers/js-lite`) | Node.js 20 LTS + the
  **`wasm32-unknown-unknown` Rust target**".
- `wrappers/README.md:14,19-20` — js-lite = "Web / WASM", an npm package
  (wasm-bindgen), "runs the core compiled to `wasm32-unknown-unknown` and uses a
  host-callback metadata backend".

So js-lite means: **compile the Rust core itself to a browser `.wasm`** and expose
it through wasm-bindgen/JS. That is a different integration model from every other
wrapper, which (per the SDK doctrine) does **not** compile the core — it
links/`dlopen`s the prebuilt native `libkylindriver` over the C ABI (e.g. the Node
row `README.md:61`, "N-API binding over the dylib", and the
`wrappers/{node,swift,kotlin,go,dart}` sources, which all call the `kd_*` C ABI).
A browser cannot `dlopen` a native dylib, so that shared model does not apply to
js-lite; the core has to be *ported*, not *wrapped*.

## 2. How this was verified (empirical, not from docs)

Toolchain present: `wasm32-unknown-unknown` target installed and `wasm-bindgen`
on PATH (`rustup target list --installed`).

1. `cargo build -p kylindriver --target wasm32-unknown-unknown --lib --release`
   → **fails** at the first blocker (`getrandom`), reproduced below.
2. `cargo tree -p kylindriver --target wasm32-unknown-unknown` → for the wasm
   target `rusqlite` + `libsqlite3-sys` and `reqwest` are **still pulled in**
   (unconditional dependencies); `keyring` correctly drops out.
3. A throwaway probe crate (`getrandom`+`rusqlite`+`reqwest`) built for
   `wasm32-unknown-unknown` in isolation confirms blocker #2 (SQLite) and shows
   `getrandom`+`js` compiles clean. `uuid` v4 (`Cargo.toml:32`) is a second RNG
   dependency that likewise needs an explicit wasm randomness feature.
4. `grep` over `scripts/build.py`, `.github/workflows/`, and the workspace
   `Cargo.toml` → **no** wasm target, wasm feature, or js-lite build/test step
   exists in the tooling or CI today.

## 3. Findings — what is already WASM-ready vs. blocked

### 3.1 Partially prepared for wasm at assessment time (both seams are wired now)

- **Credentials (green — already injectable).** `core/local/src/cred.rs:58-114`
  gates the native keychain behind `#[cfg(not(target_arch = "wasm32"))]`, and
  `Cargo.toml:36-43` attaches `keyring` only per-OS. On `wasm32-unknown-unknown`
  `keyring` is not a dependency at all, so there is no keychain symbol to satisfy.
  The host supplies credentials through `config.cred_store` (the `api.rs:228-230`
  wasm fallback returns an in-memory store) — a real runtime seam.
- **Metadata store abstraction (design-only when this was written; wired by the delivered port).**
  `core/local/src/meta.rs:1` documents "SQLite on native, host-callback KV on wasm"
  and defines a `MetaStore` trait with both a SQLite backend and a
  `HostKvStore`/`HostKv`/`MemoryKv` host-callback backend (`meta.rs:724,671`, with a
  `meta.rs:1122` conformance test). At assessment time it was **not wired for runtime
  selection:** `StorageClient::new` hard-coded `Arc::new(SqliteStore::open(..))` (`api.rs:152-161`),
  `ClientConfig` had no metadata-injection field (it now carries `host_kv`/`blob_store` at
  `api.rs:71-75`; at assessment time it held only `cred_store`/`logger`), and although the
  C ABI declares `kv_get/set/del/list` callbacks (`ffi.rs:54-58`) `kd_client_new` did not
  consume them, so a wasm build would still have constructed the SQLite store. **The core
  WASM port resolved this
  (blocker B2):** with `--no-default-features` on `wasm32-unknown-unknown`,
  `StorageClient::new` constructs `HostKvStore`, whose inner KV defaults to `MemoryKv`
  unless the host injects persistence, and the js-lite surface exposes that as
  `KdClient.withStorage(kv, blobs)` — see [`js-lite-wasm-port.md`](js-lite-wasm-port.md) §3 and
  `wrappers/js-lite/src/host_storage.rs`.

### 3.2 Blockers (all resolved by the delivered port; the table records the pre-port state)

Every row below was fixed one-for-one when the port landed — see
[`js-lite-wasm-port.md`](js-lite-wasm-port.md) §3 for the resolutions.

| # | Blocker | Evidence | Severity | Fix class |
|---|---------|----------|----------|-----------|
| B1 | `getrandom` and `uuid` needed a wasm randomness source | build error `…you may need to enable the "js" feature` (getrandom, first wasm failure); `uuid` v4 (`Cargo.toml:32`) requires a source via its `js`/`rng-getrandom`/`rng-rand` feature on `wasm32-unknown-unknown` | Small | config: enable `getrandom/js` **and** a `uuid` randomness feature (`js`/`rng-getrandom`), or drop `uuid::new_v4` on wasm |
| B2 | `rusqlite` (bundled) was an unconditional dependency and its C build failed on wasm | probe: `libsqlite3-sys` build script invokes `clang --target=wasm32-unknown-unknown … -DSQLITE_THREADSAFE=1 -D_POSIX_THREAD_SAFE_FUNCTIONS …sqlite3.c` → non-zero; and the store was hard-wired (`api.rs:152-161`) | Large | make SQLite **optional** behind a cargo feature AND wire a runtime selector to `HostKvStore` (see 3.1); or a WASI + single-threaded in-memory SQLite build |
| B3 | All connectors use **blocking** `reqwest` | `connector/webdav.rs:13`, `connector/cloud.rs:16`, `connector/huawei.rs:19` all `use reqwest::blocking::Client` | Large | browser has no sockets/threads — replace transport with a **host-callback HTTP backend** (fetch from JS) or a `wasm-bindgen-futures` async path; mirrors how credentials were abstracted (the metadata abstraction was not yet wired at assessment time — see 3.1; the port now exposes the host-transport seam via `attach_transport`, while remote provider I/O remains R-03) |
| B4 | Sync engine runs a background OS-thread worker | `sync.rs:192` `thread::spawn`; `SyncEngine::shutdown` joins that worker (`sync.rs:965`, called by `kd_client_free`) | Large | `std::thread` on `wasm32-unknown-unknown` compiles but **panics at runtime** (no OS threads in the browser), so the worker and its join cannot run — re-architect to a **host-driven pass** (JS calls `sync_pass` on a timer) rather than an internal worker thread |
| B5 | The delivery model is a C-ABI native lib, not `.wasm` | `Cargo.toml:10-12` `crate-type = ["rlib","cdylib","staticlib"]`; every other wrapper links `libkylindriver` over `build/include/kylindriver.h` | Medium | js-lite needs its **own** `#[wasm_bindgen]` JS surface + linear-memory marshalling; it cannot reuse the `kd_*` C header wrappers |
| B6 | Local blob content store + file logger use `std::fs`/`data_dir` directly | `api.rs:157-159` `create_dir_all` of `kylindriver/` + `blobs/`; the blob seam is now `BlobStore` (`sync.rs:935-940`, `content.rs`); `FileLogger` `logger.rs:63` `create_dir_all`+`OpenOptions`; 13 `std::fs` sites crate-wide, none wasm-gated at assessment time | Large | the browser has no `std::fs` — add a **host content store** (IndexedDB/OPFS/callback, `HostKv`-shaped) and route logging through a host `Logger`; `StorageClient::new` must not require a real `data_dir` |

B2–B4 and B6 are the dominant cost: four subsystems (storage metadata, HTTP
transport, background sync, and the local blob content store + file logger) would
each need a wasm-safe backend, and the core's crate structure/features would need to
branch native vs. wasm. B1 and B5 are comparatively small once B2–B4/B6 are done.

## 4. Options

- **Option A — Commit to a core WASM port (the documented js-lite).** Do B1–B6 as a
  separate architecture task *before* any wrapper: feature-gate + wire SQLite out,
  abstract HTTP behind a host transport, replace the worker thread with a
  host-driven sync pass, add a host content store in place of `std::fs`, and add a
  wasm-bindgen layer. This is a multi-feature engineering effort, not a thin
  wrapper, and changes the "single C ABI" premise for the web target.
- **Option B — Redefine "js-lite" as a native-lib binding for a lightweight JS
  engine** (e.g. QuickJS/Fiu) that can link `libkylindriver` through the engine's
  C-FFI. This reuses the existing C ABI with near-zero core change — the same shape
  as the Node wrapper — and is feasible now. But it is *not* a browser `.wasm`
  build, so it contradicts `README.md:62/96` unless those lines are reworded, and
  it largely duplicates `wrappers/node`.
- **Option C — Target `wasm32-wasip1` (WASI) instead of the browser.** WASI gives a
  filesystem (helps SQLite) but still lacks `std::thread`/raw sockets the blocking
  `reqwest` and the sync worker need, and WASI is not what a web page loads. Does
  not serve the stated "Web wrapper" use case.

## 5. Recommendation

Do **not** implement js-lite as a thin wrapper in this batch — it is not one, and a
half-built browser target would ship a broken promise. Recommended sequence:

1. Record the decision (this document + tracker) and **open a dedicated
   "core WASM port" task** covering B1–B6 (feature-gated + wired-out SQLite, host
   HTTP transport, host-driven sync, host content store, wasm-bindgen surface) with
   its own design review.
2. Decide between the browser-`.wasm` promise (Option A) and the lighter
   "embed native lib in a small JS engine" (Option B); if B, reword `README.md:62`
   and `README.md:96` so they stop describing a wasm-bindgen build.
3. Only after the port lands, add `wrappers/js-lite` + the ui_design §4.1 chooser /
   §4.6 status-card bindings on top of its JS surface.

**Superseded:** `wrappers/js-lite` is no longer a placeholder — the core WASM port
and wrapper landed (see [`js-lite-wasm-port.md`](js-lite-wasm-port.md)). The in-repo
marker is now `test/e2e/cases.json` `E2E-XLANG-3 = "e2e-pass-partial"`: the local-first
put/get/list surface, the typed-unavailable boundary (code 4), the sync problem card,
vault rejection (code 8), and the byte-identical §4.1/§4.6 copy run under `node --test`;
a remote flush stays typed-unavailable until the host attaches a transport. The
engineering tracker lives separately in `KylinLab.OPC.Engineering`
(`projects/KylinDriver/plan/kylindriver-sdk-plan.md` §3.2). The host-transport/OAuth
boundary (R-03 in §9.1) is implemented in code: the PKCE core is platform-neutral,
the token exchange runs over the host `postForm` transport, and cloud providers use
the same `attach_transport` seam; only a registered OAuth app and a synchronous
browser fetch shim remain as runtime prerequisites.

## 6. Reproduction

```sh
rustup target add wasm32-unknown-unknown            # (already installed here)
cargo build -p kylindriver --target wasm32-unknown-unknown --lib --release
# -> error: the wasm*-unknown-unknown targets are not supported by default,
#    you may need to enable the "js" feature. [getrandom]  (B1)

# After enabling getrandom/js, `uuid` (v4) is the next RNG blocker:
#   error: to use 'uuid' on 'wasm32-unknown-unknown', specify a source of
#     randomness via one of the 'js', 'rng-getrandom', or 'rng-rand' features (B1)
# With both RNG features set, the next failure is the bundled SQLite C build:
#   error: failed to run custom build command for `libsqlite3-sys`
#   clang --target=wasm32-unknown-unknown ... -DSQLITE_THREADSAFE=1
#     -D_POSIX_THREAD_SAFE_FUNCTIONS ... sqlite3.c  (exit 1)                (B2)
```

Key files inspected: `core/local/Cargo.toml`, `core/local/src/{meta,cred,api,sync}.rs`,
`core/local/src/connector/{webdav,cloud,huawei,mod}.rs`, `README.md`,
`wrappers/README.md`, `scripts/build.py`, `.github/workflows/`.
