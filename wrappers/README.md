# wrappers/

Thin, zero-compute bindings over the `libkylindriver` C ABI. A wrapper may
register UI bindings (`pickProvider()` panel, `StorageStatusCard`), marshal
arguments, and forward calls — it must never reimplement storage, sync,
conflict, or crypto logic.

| Wrapper | Host | Distribution |
|---------|------|--------------|
| `dart/` | Flutter / Dart | pub.dev package |
| `swift/` | iOS / macOS | Swift Package |
| `kotlin/` | Android / JVM | Maven artifact |
| `node/` | Node.js / Electron | npm package (N-API over the dylib) |
| `js-lite/` | Web / WASM | npm package (wasm-bindgen) |
| `python/` | CPython | Python package (`ctypes`) |
| `go/` | Go hosts | Go module (`cgo`) |

The core is delivered as prebuilt `os-arch` binaries; consumers never compile
the Rust core themselves. `js-lite` is the exception: it runs the core compiled
to `wasm32-unknown-unknown` with in-memory metadata and blob backends (SQLite and
`std::fs` are not available in the browser). Today it delivers the local-first core
in memory — put/get/list, queue, LWW, and the privacy lock; remote provider I/O
returns typed-unavailable until a host-`fetch` connector is registered (step 2), so
no line here claims live cloud sync from the browser. See
[`docs/engineering/js-lite-wasm-port.md`](../docs/engineering/js-lite-wasm-port.md).
