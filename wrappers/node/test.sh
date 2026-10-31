#!/bin/sh
#
# Builds the N-API addon, then runs the three Node suites.
#
# The unit suite always runs. The two suites that call the core skip themselves
# when libkylindriver cannot be loaded, unless KYLINDRIVER_REQUIRE_LIBRARY=1 is
# set (what CI uses), so a missing binary is reported as a failure rather than a
# quietly green suite. See test/support.js.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
sh "$here/build.sh"

node_bin=${NODE:-node}
if ! command -v "$node_bin" >/dev/null 2>&1; then
    echo "node not found - install Node 20 LTS or newer, or set NODE" >&2
    exit 1
fi

# Run the suites by name. `node --test` with no arguments also picks up
# test/support.js and test/webdav-*.js, which are fixtures, not tests, and the
# stub process exits as soon as it is loaded on its own.
cd "$here"
KYLINDRIVER_CRED_STORE=${KYLINDRIVER_CRED_STORE:-memory} \
    "$node_bin" --test \
    test/test-wrapper-unit.js \
    test/test-handle-protocol.js \
    test/test-integration.js
