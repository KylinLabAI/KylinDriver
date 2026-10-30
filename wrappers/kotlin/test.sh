#!/bin/sh
#
# Builds the wrapper, then runs the integration suite against the real
# libkylindriver through the JNI shim.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
sh "$here/build.sh"

kotlinc_bin=${KOTLINC:-kotlinc}
"$kotlinc_bin" "$here/src/main/kotlin" "$here/src/test/kotlin" \
    -jvm-target 17 -include-runtime -d "$here/build/kotlin/kylindriver-tests.jar"

# `user.dir` must be the wrapper root so the shim resolves build/jni/... and
# walks up to the repo's target/release; the throwaway WebDAV password is kept
# out of the OS keychain by the memory credential store.
cd "$here"
KYLINDRIVER_CRED_STORE=memory \
    java -cp "$here/build/kotlin/kylindriver-tests.jar" io.kylinlab.kylindriver.TestMainKt
