# wrappers/js-lite — Web / WASM wrapper

A thin JavaScript binding over the KylinDriver core **compiled to
`wasm32-unknown-unknown`** via `wasm-bindgen`. Unlike every other wrapper (which
`dlopen`s the prebuilt native `libkylindriver` over the C ABI), js-lite ships the
core itself as a `.wasm` module, so it is its own standalone cargo crate (it has an
empty `[workspace]` table and is excluded from the root workspace and the host test
gate).

## What works today

The full **local-first core, in memory**: `put` / `get` / `list` / `delete`, the
durable queue, last-write-wins merge, status events, and the privacy lock
(AES-GCM + Argon2). `connect` / `connect_webdav` persist the provider row locally and
skip live verification, so the local pipeline is real and testable.

**Remote provider I/O is not wired yet.** Every kind resolves to an
`UnavailableConnector`, so a server read or sync flush returns the typed error
`KD_E_PROVIDER_UNAVAILABLE` (code 4) instead of pretending to work. Step 2 adds a
JS-`fetch`-backed `Connector` and registers it — no core change. See
[`docs/js-lite-wasm-port.md`](../../docs/js-lite-wasm-port.md).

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
- `test/smoke.test.mjs` — `node --test` suite.
