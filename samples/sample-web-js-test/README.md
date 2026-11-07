# sample-web-js-test

Browser sample for the KylinDriver WASM binding (`wrappers/js-lite`). It runs the
local-first subset of the shared corpus (`test/case_lists/core.json`) in a real
browser and produces the frozen report (`schema: 1`) that
`test/runners/report.py` diffs in `XL-03` mode.

## Requirements

- the `wasm32-unknown-unknown` Rust target and a `wasm-bindgen` CLI matching
  `wrappers/js-lite/Cargo.toml` (`=0.2.99`)
- any static file server; the page must be served from the repo root so
  `../../build/...` and `../../test/...` resolve

## Build

```sh
cargo build --manifest-path wrappers/js-lite/Cargo.toml \
  --target wasm32-unknown-unknown --release
mkdir -p build/wasm32/browser/pkg
wasm-bindgen --target web \
  --out-dir build/wasm32/browser/pkg \
  build/wasm32/release/obj/wasm32-unknown-unknown/release/kylindriver_js_lite.wasm
```

`--target web` is required: the sample imports the module as an ES module and
awaits its `init()`. The Node lane (`wrappers/js-lite/test`) keeps using
`--target nodejs`.

## Run

```sh
python3 -m http.server 8080            # from the repo root
# open http://127.0.0.1:8080/samples/sample-web-js-test/?self-test=1
```

The page prints one row per case and offers the report as a JSON download.
`?wasm=<url>` overrides the module location when the slice lives elsewhere.

## Harness contract

| Exit | Meaning |
|---|---|
| 0 | every case passed (the page reports `N cases, 0 failed`) |
| 1 | at least one case failed (the row and the report record which) |
| 2 | setup failed: the module or the corpus could not be loaded |

`selfTest()` in `runner.js` is exported, so a browser harness can call it without
the page UI and read the report object directly.

## Coverage boundary

`XL-03` compares only the corpus subset the WASM wrapper executes. The browser
has no synchronous transport, so a cache miss answers `KD_E_PROVIDER_UNAVAILABLE`
instead of `KD_E_NOT_FOUND` (the documented local-only edge); `XE-20` is `skip`
because a page cannot hide the module it imported. The report records both
facts rather than omitting them.
