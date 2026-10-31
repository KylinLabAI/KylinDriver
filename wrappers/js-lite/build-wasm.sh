#!/usr/bin/env bash
# Build the js-lite wrapper to WebAssembly and generate Node-runnable bindings.
# Requires: the `wasm32-unknown-unknown` target and a matching `wasm-bindgen` CLI
# (pinned to =0.2.99 in Cargo.toml). No wasm-pack needed.
#
# Output goes to the single build root, never next to the sources:
# `scripts/build.py` passes KYLINDRIVER_OUT_DIR / CARGO_TARGET_DIR; a manual run
# derives the same layout from the host.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)

case "$(uname -s)" in
    Darwin) os=darwin ;;
    *) os=linux ;;
esac
case "$(uname -m)" in
    x86_64) arch=x64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) arch=$(uname -m) ;;
esac
slug="$os-$arch"

out="${KYLINDRIVER_OUT_DIR:-$repo/build/$slug/release/pkg/js-lite}"
target_dir="${CARGO_TARGET_DIR:-$repo/build/$slug/release/obj}"

mkdir -p "$out"

# Without this the manual path (no CARGO_TARGET_DIR) makes cargo write into
# wrappers/js-lite/target/ while wasm-bindgen reads the build root.
export CARGO_TARGET_DIR="$target_dir"

cd "$here"
cargo build --target wasm32-unknown-unknown --release
wasm-bindgen --target nodejs \
  --out-dir "$out" \
  "$target_dir/wasm32-unknown-unknown/release/kylindriver_js_lite.wasm"

# The generated bindings are CommonJS. Pin the output dir to commonjs so Node
# treats those .js files as CJS even though the wrapper package itself is an ES
# module.
printf '{ "type": "commonjs" }\n' > "$out/package.json"

echo "Built $out (nodejs target). Run: node --test test/*.test.mjs"
