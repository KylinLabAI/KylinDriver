#!/usr/bin/env sh
# Format, vet and test the Go wrapper.
#
# This is a cgo package, so it links its own copy of libkylindriver at build
# time: the shared library must exist before `go test` starts, and the loader
# must be able to find it at run time. The repo build entry produces both, and
# the two exports below point the loader at it without touching a system path.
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
        MINGW*|MSYS*|CYGWIN*) echo "windows-x64" ;;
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
lib=${KYLINDRIVER_LIBRARY:-"$repo/build/$slug/$config/lib/$libname"}
if [ ! -f "$repo/build/include/kylindriver.h" ] || [ ! -f "$lib" ]; then
    echo "building the core first (no header or no libkylindriver yet)" >&2
    python3 "$repo/scripts/build.py" --config "$config" build --lang rust
    lib="$repo/build/$slug/$config/lib/$libname"
fi

# The integration tests connect a throwaway WebDAV provider. Without the memory
# credential store those credentials would land in the developer's real OS
# keychain, which is what every other wrapper suite in this repo prevents.
KYLINDRIVER_CRED_STORE=${KYLINDRIVER_CRED_STORE:-memory}

libdir=$(dirname "$lib")
DYLD_LIBRARY_PATH="$libdir${DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}"
LD_LIBRARY_PATH="$libdir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
CGO_LDFLAGS="-L$libdir${CGO_LDFLAGS:+ $CGO_LDFLAGS}"
export DYLD_LIBRARY_PATH LD_LIBRARY_PATH CGO_LDFLAGS KYLINDRIVER_CRED_STORE

cd "$here"

unformatted=$(gofmt -l .)
if [ -n "$unformatted" ]; then
    echo "gofmt would change: $unformatted" >&2
    exit 1
fi

go vet ./...
exec go test -count=1 "$@" ./...
