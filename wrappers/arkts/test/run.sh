#!/bin/sh
# Test entry point for the ArkTS wrapper.
#
# The surface suite is a plain Node script: it needs no OHOS SDK, so it runs on
# every desktop host. The hypium suite needs an OHOS device/emulator and an
# hvigor project; `wrappers/arkts` is a HAR module, not a project, so that suite
# is run from `samples/sample-ohos-test`, which depends on this module.

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

if command -v node >/dev/null 2>&1; then
    node --test "$SCRIPT_DIR"/*.test.mjs
else
    echo "[kylindriver] SKIP: node not found; surface suite not run" >&2
fi

echo "[kylindriver] SKIP: on-device hypium suite runs from samples/sample-ohos-test"
