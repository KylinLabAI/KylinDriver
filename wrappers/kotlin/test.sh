#!/bin/sh
#
# Builds the wrapper, then runs the integration suite against the real
# libkylindriver through the JNI shim.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
out="${KYLINDRIVER_OUT_DIR:-$repo/build/kotlin}"
sh "$here/build.sh"

kotlinc_bin=${KOTLINC:-kotlinc}
"$kotlinc_bin" "$here/src/main/kotlin" "$here/src/test/kotlin" \
    -jvm-target 17 -include-runtime -d "$out/kylindriver-tests.jar"

# `user.dir` must be the wrapper root so the shim resolves the repo build tree
# and walks up from there; the throwaway WebDAV password is kept out of the OS
# keychain by the memory credential store.
cd "$here"
KYLINDRIVER_CRED_STORE=memory \
    java -cp "$out/kylindriver-tests.jar" io.kylinlab.kylindriver.TestMainKt
