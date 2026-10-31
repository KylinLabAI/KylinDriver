#!/usr/bin/env bash
# Build the js-lite wrapper to WebAssembly and generate Node-runnable bindings.
# Requires: the `wasm32-unknown-unknown` target and a matching `wasm-bindgen` CLI
# (pinned to =0.2.99 in Cargo.toml). No wasm-pack needed.
set -euo pipefail
cd "$(dirname "$0")"

cargo build --target wasm32-unknown-unknown --release
wasm-bindgen --target nodejs \
  --out-dir pkg \
  target/wasm32-unknown-unknown/release/kylindriver_js_lite.wasm

# The generated bindings are CommonJS. Pin pkg/ to commonjs so Node treats those
# .js files as CJS even though the wrapper package itself is an ES module.
printf '{ "type": "commonjs" }\n' > pkg/package.json

echo "Built pkg/ (nodejs target). Run: npm test"
