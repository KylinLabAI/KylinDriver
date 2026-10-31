#!/bin/sh
#
# Builds the Node wrapper: the hand-written N-API shim (native/) into
# build/napi/kylindriver_napi.node.
#
# No node-gyp, no napi-rs and no network: the Node headers already shipped with
# the local Node install plus `cc` are enough, and the shim is plain C. The
# core is NOT linked here - it is resolved with `dlopen` at run time from
# lib/native.js, exactly like the Python, Dart, Swift and Kotlin wrappers, so a
# host swaps the prebuilt libkylindriver without relinking this addon. See README.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
out="${KYLINDRIVER_OUT_DIR:-$repo/build/node}"
header_dir="$repo/build/include"

if [ ! -f "$header_dir/kylindriver.h" ]; then
    echo "missing $header_dir/kylindriver.h - run 'python3 scripts/build.py build' at the repo root first" >&2
    exit 1
fi

node_bin=${NODE:-node}
if ! command -v "$node_bin" >/dev/null 2>&1; then
    echo "node not found - install Node 20 LTS or newer, or set NODE" >&2
    exit 1
fi

# Node headers live next to the binary that was installed with it
# (<prefix>/include/node). An official tarball, nvm and most distros all put
# them there; NODE_INCLUDE_DIR overrides for a source build in a prefix that
# does not ship them.
if [ -n "${NODE_INCLUDE_DIR:-}" ]; then
    node_include=$NODE_INCLUDE_DIR
else
    node_include=$("$node_bin" -p \
        "require('path').join(require('path').dirname(process.execPath), '..', 'include', 'node')")
fi

if [ ! -f "$node_include/node_api.h" ]; then
    echo "node_api.h not found under $node_include - install the Node development headers or set NODE_INCLUDE_DIR" >&2
    exit 1
fi

case "$(uname -s)" in
    Darwin)
        addon=kylindriver_napi.node
        link_flags="-dynamiclib -undefined dynamic_lookup"
        ;;
    *)
        addon=kylindriver_napi.node
        link_flags="-shared"
        ;;
esac

mkdir -p "$out"

echo "building $out/$addon"
# -Wall -Wextra only, like the other wrapper builds: the Node and cbindgen
# headers are not warning-free (opaque handles use a zero-length array), so a
# foreign warning would fail an otherwise correct build.
# shellcheck disable=SC2086
cc -O2 -std=c11 -fPIC -Wall -Wextra \
    -DNODE_GYP_MODULE_NAME=kylindriver_napi \
    -DBUILDING_NODE_EXTENSION \
    -I "$node_include" -I "$header_dir" \
    $link_flags \
    -o "$out/$addon" \
    "$here/native/kylindriver_napi.c"

echo "ok: $out/$addon"
