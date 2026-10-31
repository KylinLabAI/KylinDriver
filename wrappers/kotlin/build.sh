#!/bin/sh
#
# Builds the Kotlin/JVM wrapper: the JNI shim (native/) and the jar.
#
# No Gradle and no network: `cc` plus the `kotlinc` already installed on the
# machine are enough. The jar ships only this package on purpose (no embedded
# stdlib, so it cannot shadow the host's kotlin-stdlib version) — the host
# supplies kotlin-stdlib, which an Android app already does. See README.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
out="${KYLINDRIVER_OUT_DIR:-$repo/build/kotlin}"
header_dir="$repo/build/include"

if [ ! -f "$header_dir/kylindriver.h" ]; then
    echo "missing $header_dir/kylindriver.h - run 'python3 scripts/build.py build' at the repo root first" >&2
    exit 1
fi

if [ -n "${JAVA_HOME:-}" ]; then
    java_home=$JAVA_HOME
else
    # macOS resolves `java` to the /usr/bin/java stub, whose `dirname/../` is `/`,
    # so consult its JDK locator first. The dirname walk still covers Linux and a
    # JDK that is genuinely the `java` on the PATH.
    java_home=""
    if [ -x /usr/libexec/java_home ]; then
        java_home=$(/usr/libexec/java_home 2>/dev/null || true)
    fi
    if [ -z "$java_home" ] || [ ! -f "$java_home/include/jni.h" ]; then
        java_home=$(cd "$(dirname "$(command -v java)")/.." && pwd)
    fi
fi
if [ ! -f "$java_home/include/jni.h" ]; then
    echo "jni.h not found under $java_home/include - set JAVA_HOME to a JDK (not a JRE)" >&2
    exit 1
fi

kotlinc_bin=${KOTLINC:-kotlinc}
if ! command -v "$kotlinc_bin" >/dev/null 2>&1; then
    echo "kotlinc not found - install Kotlin 1.9+ or set KOTLINC" >&2
    exit 1
fi

case "$(uname -s)" in
    Darwin)
        platform=darwin
        shim=libkylindriver_jni.dylib
        link_flags="-dynamiclib"
        ;;
    *)
        platform=linux
        shim=libkylindriver_jni.so
        link_flags="-shared"
        ;;
esac

mkdir -p "$out/jni" "$out/kotlin"

# -Wall -Wextra only: the JNI headers themselves are not warning-free on every
# toolchain, so a foreign warning would fail an otherwise correct build.
cc -O2 -fPIC -Wall -Wextra $link_flags \
    -I"$header_dir" -I"$java_home/include" -I"$java_home/include/$platform" \
    -o "$out/jni/$shim" "$here/native/kylindriver_jni.c"

"$kotlinc_bin" "$here/src/main/kotlin" -jvm-target 17 -d "$out/kotlin/kylindriver.jar"

echo "shim:     $out/jni/$shim"
echo "kotlin:   $out/kotlin/kylindriver.jar"
