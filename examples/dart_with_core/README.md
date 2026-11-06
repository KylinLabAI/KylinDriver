# dart_with_core

Minimal Dart host that calls the `libkylindriver` C ABI directly through
`dart:ffi` — no language wrapper, no Rust toolchain at run time. It lists the
compiled-in providers and, when credentials are supplied, connects a WebDAV
account and put / get / deletes one item (local-first, like
`examples/core_only_cpp`).

## Build the core

From the repository root:

```bash
python scripts/build.py build          # or python3 on macOS/Linux
```

That writes `build/<os-arch>/release/lib/libkylindriver.{dll,so,dylib}`.

## Run

```bash
cd examples/dart_with_core
dart pub get

KYLINDRIVER_LIBRARY=<repo>/build/<os-arch>/release/lib/libkylindriver.dll \
  dart run bin/main.dart ./kd-data
```

Add the WebDAV round-trip:

```bash
KYLINDRIVER_LIBRARY=<repo>/build/<os-arch>/release/lib/libkylindriver.dll \
  dart run bin/main.dart ./kd-data https://nas.example/dav/ alice app-password
```

`KYLINDRIVER_LIBRARY` is required so the example never silently picks up a
build-tree or stale copy. The endpoint must be a WebDAV collection URL. `kd_put`
and `kd_delete` return before the network upload; the sync worker flushes in
the background.

## Why two Dart examples

This one shows the "consume the prebuilt core" lane (`dart:ffi` only). The
sibling [`dart_with_wrapper`](../dart_with_wrapper) shows the Flutter lane with
`package:kylindriver`, the `pickProvider()` chooser and the
`StorageStatusCard` indicator.
