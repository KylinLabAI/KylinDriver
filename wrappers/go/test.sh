#!/usr/bin/env sh
# Format, vet and test the Go wrapper.
#
# This is a cgo package, so it links its own copy of libkylindriver at build
# time. The shared library comes from the app-owned build bundle; the test
# binary and its module are copied into one temp bundle before running, so no
# module-location environment variable is needed.

set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)

# `build.py` lays the core out as build/<os>-<arch>/<config>/lib/<library>.
uname_slug() {
    arch=$(uname -m)
    case "$arch" in
        arm64|aarch64) arch=arm64 ;;
        *) arch=x64 ;;
    esac
    case "$(uname -s)" in
        Darwin) echo "darwin-$arch" ;;
        MINGW*|MSYS*|CYGWIN*) echo "windows-$arch" ;;
        *) echo "linux-$arch" ;;
    esac
}
slug=$(uname_slug)
config=${KYLINDRIVER_CONFIG:-release}
case "$slug" in
    windows-*) libname=kylindriver.dll ;;
    darwin-*) libname=libkylindriver.dylib ;;
    *) libname=libkylindriver.so ;;
esac
lib="$repo/build/$slug/$config/lib/$libname"
if [ ! -f "$repo/build/include/kylindriver.h" ] || [ ! -f "$lib" ]; then
    echo "building the core first (no header or no libkylindriver yet)" >&2
    python3 "$repo/scripts/build.py" --config "$config" build --lang rust
fi
if [ ! -f "$lib" ]; then
    echo "native module $libname was not staged at $lib" >&2
    exit 2
fi

# The integration tests connect a throwaway WebDAV provider. Without the memory
# credential store those credentials would land in the developer's real OS
# keychain, which is what every other wrapper suite in this repo prevents.
KYLINDRIVER_CRED_STORE=${KYLINDRIVER_CRED_STORE:-memory}

libdir=$(dirname "$lib")
CGO_LDFLAGS="-L$libdir${CGO_LDFLAGS:+ $CGO_LDFLAGS}"
case "$(uname -s)" in
    Darwin|Linux) CGO_LDFLAGS="$CGO_LDFLAGS -Wl,-rpath,$libdir" ;;
esac
export CGO_LDFLAGS KYLINDRIVER_CRED_STORE

cd "$here"

unformatted=$(gofmt -l .)
if [ -n "$unformatted" ]; then
    echo "gofmt would change: $unformatted" >&2
    exit 1
fi

go vet ./...

bundle="${TMPDIR:-${TEMP:-/tmp}}/KylinDriver/go-test-$$"
mkdir -p "$bundle"
trap 'rm -rf "$bundle"' EXIT
case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*)
        go test -c -o "$bundle/kylindriver.test.exe" .
        cp "$lib" "$bundle/"
        "$bundle/kylindriver.test.exe" -test.v "$@"
        ;;
    *)
        go test -c -o "$bundle/kylindriver.test" .
        "$bundle/kylindriver.test" -test.v "$@"
        ;;
esac
