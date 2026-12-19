# wrappers/js-lite — Web / WASM wrapper

A thin JavaScript binding over the KylinDriver core **compiled to
`wasm32-unknown-unknown`** via `wasm-bindgen`. Unlike every other wrapper (which
`dlopen`s the prebuilt native `libkylindriver` over the C ABI), js-lite ships the
core itself as a `.wasm` module, so it is its own standalone cargo crate (it has an
empty `[workspace]` table and is excluded from the root workspace and the host test
gate).

## What works today

The full **local-first core**: `put` / `get` / `list` / `delete`, the durable queue,
last-write-wins merge, status events, and the privacy lock (AES-GCM + Argon2).
`connect` / `connect_webdav` persist the provider row locally and skip live
verification, so the local pipeline is real and testable.

**Persistence is host-supplied.** `KdClient.withStorage(kv, blobs)` takes two
**synchronous** store objects (contracts in `src/host_storage.rs`) — e.g. a
IndexedDB/localStorage-backed metadata map plus OPFS content files addressed by the
kernel's sha256 ref. Both survive a reload, so `configured_providers()` rediscovers a
previous session. A plain `new KdClient()` keeps everything in process memory.

**Remote I/O is host-supplied.** Call
`client.attach_transport(providerId, transport)` with a **synchronous** connector
object (`list`/`read`/`write`/`delete`; see `src/host_connector.rs`). The kernel is
blocking by design while `fetch` is asynchronous, so in a browser the SDK must run in
a worker (where synchronous XHR is allowed) or be bridged to one. After attaching,
remote reads, merged listings, and sync flushes reach the host's store for real.

Without a transport every kind resolves to an `UnavailableConnector`, so a server
read or sync flush returns the typed error `KD_E_PROVIDER_UNAVAILABLE` (code 4)
instead of pretending to work. See
[`docs/engineering/js-lite-wasm-port.md`](../../docs/engineering/js-lite-wasm-port.md).

**Cloud sign-in (Google Drive / OneDrive / HUAWEI Drive).** `KdClient.oauth_start(kind)`
returns the PKCE authorize URL to open, and `oauth_complete(redirectUrl)` exchanges
the code; the tokens are persisted so a later `connect(kind, …)` attaches them to a
provider row. The token POST goes through the **synchronous** host HTTP object passed
to `KdClient.withStorageAndOAuth(kv, blobs, http, { clientIds, redirectUris })` — an
object with `postForm(url, fields) → { status, body }` (contract in
`src/host_http.rs`). The cloud REST connector itself stays host-side and is
registered with the same `attach_transport()` seam as WebDAV; it reads its token
with `oauth_credential(providerId)` and refreshes it with `oauth_refresh(providerId)`.
The public OAuth client ids come from `clientIds` (e.g. `{ google_drive: "…" }`) and
a browser supplies a redirect URI it can actually receive through `redirectUris`
(the native loopback default is not reachable from a browser); no client secret is
involved. Residual runtime requirement: a real OAuth app registration per provider
and a synchronous `fetch`/XHR shim (a worker), neither of which this repo can
supply.

## Build

Requires the `wasm32-unknown-unknown` Rust target and a `wasm-bindgen` CLI matching
the pinned crate version (`=0.2.99`).

```sh
rustup target add wasm32-unknown-unknown
npm run build          # cargo build --target wasm32 + wasm-bindgen --target nodejs → pkg/
```

## Test

`npm test` runs a **real runtime** smoke test under Node — it loads the generated
`pkg/` wasm and exercises the local-first round-trip, the typed-unavailable boundary,
a sync problem card, the privacy-lock rejection, and the byte-identical §4.1 / §4.6 UI
copy. No browser needed.

```sh
npm test
```

## Layout

- `src/lib.rs` — `#[wasm_bindgen] KdClient` over the local-first surface.
- `ui/chooser.js`, `ui/status-card.js` — byte-identical §4.1 / §4.6 copy.
- `build-wasm.sh` — build + wasm-bindgen; writes `pkg/package.json` (`commonjs`) so
  Node loads the generated bindings under this ESM package.
- `test/smoke.test.mjs`, `test/transport.test.mjs`, `test/persistence.test.mjs` —
  `node --test` suites (local-first, host transport, host persistence).
