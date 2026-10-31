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
the Rust core themselves. `js-lite` runs the core compiled to
`wasm32-unknown-unknown` and uses a host-callback metadata backend because
SQLite is not available in the browser.
