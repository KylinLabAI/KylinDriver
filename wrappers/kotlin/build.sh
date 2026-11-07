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

# Android row (opt-in): point KYLINDRIVER_ANDROID_NDK at an NDK install, run the
# repo build for the android-arm64 core slice first, then this script packages an
# `.aar` whose `jni/arm64-v8a/` carries both the shim and the core. The shim is
# loaded with `System.loadLibrary`; it then loads the core from its own
# directory, so an app needs no paths.
if [ -n "${KYLINDRIVER_ANDROID_NDK:-}" ]; then
    ndk=$KYLINDRIVER_ANDROID_NDK
    android_config=${KYLINDRIVER_ANDROID_CONFIG:-release}
    case "$(uname -s)" in
        Darwin) ndk_host=darwin-x86_64 ;;
        *) ndk_host=linux-x86_64 ;;
    esac
    ndk_bin="$ndk/toolchains/llvm/prebuilt/$ndk_host/bin"
    clang="$ndk_bin/aarch64-linux-android21-clang"
    if [ ! -x "$clang" ]; then
        echo "Android NDK clang not found at $clang - set KYLINDRIVER_ANDROID_NDK to an NDK r23+ install" >&2
        exit 1
    fi

    # The staged slice `python3 scripts/build.py build --platform android-arm64
    # --lang rust --allow-cross` writes; a stale config name is a loud failure
    # rather than an `.aar` without a core.
    core_so="$repo/build/android-arm64/$android_config/stage/core/lib/android/arm64/libkylindriver.so"
    if [ ! -f "$core_so" ]; then
        core_so=$(find "$repo/build/android-arm64" -name libkylindriver.so 2>/dev/null | head -n 1 || true)
    fi
    if [ -z "$core_so" ] || [ ! -f "$core_so" ]; then
        echo "missing the android-arm64 core slice - run 'python3 scripts/build.py build --platform android-arm64 --lang rust --allow-cross' first" >&2
        exit 1
    fi

    # Android always loads `libkylindriver_jni.so`, so the host suffix from the
    # desktop row (`$shim` is `.dylib` on macOS) must not leak into the AAR.
    android_shim=libkylindriver_jni.so
    android_jni="$out/android/jni"
    mkdir -p "$android_jni"
    # The NDK sysroot supplies `jni.h`; the JDK's copy is host-specific
    # (`include/linux` on Linux, `include/darwin` on macOS, `include/win32`
    # on Windows) and the Android ABI needs the NDK's platform definitions.
    "$clang" -O2 -fPIC -Wall -Wextra -shared \
        -I"$header_dir" \
        -o "$android_jni/$android_shim" "$here/native/kylindriver_jni.c"

    # An AAR is a zip: manifest + classes.jar + `jni/`. `jar` is the JDK's own
    # archiver, so packaging adds no tool.
    aar_root="$out/android/aar"
    rm -rf "$aar_root" "$out/android/kylindriver.aar"
    mkdir -p "$aar_root/jni/arm64-v8a"
    cat > "$aar_root/AndroidManifest.xml" <<'XML'
<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="io.kylinlab.kylindriver" />
XML
    cp "$out/kotlin/kylindriver.jar" "$aar_root/classes.jar"
    cp "$android_jni/$android_shim" "$aar_root/jni/arm64-v8a/$android_shim"
    cp "$core_so" "$aar_root/jni/arm64-v8a/libkylindriver.so"
    jar cf "$out/android/kylindriver.aar" -C "$aar_root" .

    echo "android:  $out/android/kylindriver.aar"
fi
