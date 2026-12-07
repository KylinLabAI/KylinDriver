# How to build and launch KylinDriver

This guide explains how to rebuild KylinDriver locally and exercise it, for feature verification and daily development.

All commands run from the repository root (the directory that contains `scripts/`). The single cross-platform entry point is `scripts/build.py` (stdlib-only Python 3.11+; macOS / Linux / Windows). KylinDriver is a **client storage SDK** (Rust core + C ABI + language bindings), so `dev` uses the `sdk` form: it builds the core and ends at the staged-artifact banner. There is no app or service to launch, so `DEV_PLAN.launch` is `None` by declaration.

---

## What this repository is

- **Classification: SDK library** — no app, no server, no daemon, therefore no ports or service configuration.
- Layers: `core/local` (Rust kernel `kylindriver`: `StorageClient`, provider registry, sync engine, offline queue, LWW, crypto vault, FFI adapter), `core/cloud` (provider design notes — the WebDAV / Google Drive / OneDrive / HUAWEI Drive connectors are implemented in `core/local/src/connector/`), `core/native` (iCloud CloudKit bridge only — HUAWEI Drive uses the REST connector).
- Bindings: `wrappers/dart`, `swift`, `kotlin`, `node`, `js-lite`, `python`, `go` — thin, zero-compute forwarders over the C ABI (`libkylindriver` + the generated `kylindriver.h`).
- Target platforms: `darwin-arm64`, `darwin-x64`, `ios-*`, `android-arm64`, `linux-*`, `windows-*`, and `wasm32` (build-time slug) for `wrappers/js-lite`.
- Consumers receive prebuilt `os-arch` binaries; they never compile the Rust core and never `git`-depend on this repo.

---

## 1. Build (most common = compile the core, regenerate the header, stage the tree)

```bash
python scripts/build.py build
```

Steps performed:

1. `cargo build` of the Rust core with `CARGO_TARGET_DIR` redirected into `build/<platform>/<config>/obj`
2. cbindgen regenerates the repo-wide header at `build/include/kylindriver.h` (a tracked handwritten `*.h` / `*.hpp` fails the build)
3. Shared library staged into `build/<platform>/<config>/lib/`
4. The script prints the built library path for callers that pass it explicitly

Key parameters:

- `--platform` defaults to `auto` = the host-native slug. A non-host-native slug is accepted for packaging only with `--allow-cross`; the Rust step still refuses to cross-compile (each OS runner builds its own slice).
- `--version` defaults to `[workspace.package] version` in the root `Cargo.toml` (`0.1.0`, normalized to `v0.1.0`). When supplied, it is gated against every probed manifest.
- `--lang` defaults to `all` (rust, dart, swift, kotlin, node, js-lite, python, go). Only `rust` and `js-lite` compile during `build`; wrapper packaging is a source copy, so `build` does not need that wrapper's toolchain.
- `--config` is a top-level option and must come **before** the subcommand: `python scripts/build.py --config debug build`.
- `--strict` makes a missing toolchain fatal (CI semantics), plus a hard `--version` / manifest-drift gate; without it you get `skip [lang]` and warnings.
- `--dry-run`, `--no-install`, `--no-package`, `--no-sdk` switch heavy steps off; `--dry-run` has zero side effects.

Prerequisites:

- Rust `stable` (pinned by `rust-toolchain.toml: channel = "stable"`).
- Python 3.11+ for the build entry, packaging, and the E2E suite.
- Per wrapper, only for the layer you touch: Flutter 3.47.x / Dart 3, Swift 5.9+ with Xcode, JDK 17+, Node.js 20 LTS, Go 1.22+ with a C toolchain (cgo), and `wasm32-unknown-unknown` + `wasm-bindgen` for `js-lite`.
- The preflight checks `cargo --version` and `rustc --version`; there is no separate install script and no external CLI at core runtime.

### Background run

The repo rule is that non-artifact scratch and caches live in the system temp directory, outside the repository (per-platform temp variables are listed in Platform notes).

---

## 2. Quick compile check without packaging

```bash
python scripts/build.py build --dry-run          # print every command, execute nothing
python scripts/build.py build --lang rust        # core only
python scripts/build.py clean                    # clears build/<p>/<c>, keeps the cache
```

Never hand-run `cargo` / `flutter` / `npm` per directory: `scripts/build.py` owns the redirect of every toolchain output into `build/`, and a bare `cargo` creates a second `target/` root.

---

## 3. Exercise the SDK (no server to launch)

### Tests

```bash
python scripts/build.py test --lang rust     # builds, packages, then runs the E2E suite
python scripts/build.py test                 # fmt + clippy + cargo test + case lists + Python + E2E
```

`test` runs `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, shared case-list validation (`test/case_lists/core.json`), the Python wrapper suite (`wrappers/python/tests`), and the packaged-artifact E2E suite (`test/e2e`). The E2E suite loads the library from the app-owned `build/<platform>/<config>/lib/` bundle and refuses a build-tree binary; when the staged package is missing it fails with an actionable message — there is no skip switch. CI does exactly this on ubuntu-22.04, macos-14 and windows-2022.

### C host example (direct C ABI)

```bash
python scripts/build.py build
cd examples/core_only_cpp
cmake -S . -B build
cmake --build build
build/kylindriver_core_only ./data https://nas.example/dav/ alice app-password
```

`CMakeLists.txt` defaults `KD_LIBRARY_DIR` to `build/<os-arch>/release/lib/`; pass `-DKD_LIBRARY_DIR=<dir>` for a `debug` config. The example lists providers, connects a WebDAV account, then performs one local-first put / get / list / delete; `kd_put` and `kd_delete` return before the network upload.

### GUI test app (`examples/rust_egui`)

```bash
cd examples/rust_egui
cargo run      # debug build + launch
cargo test     # integration tests against the linked dev library
```

This standalone crate (not a root-workspace member) resolves the prebuilt core in this order: an explicit call-site library path (a directory holding `include/kylindriver.h` + the library) → `vendor/kylindriver` (the git-ignored dev link created by `kyart link`) → the release manifest. The development path is the local co-dev loop:

```bash
python scripts/build.py build
python scripts/build.py package
python3 <kylinartifacts>/scripts/kyart.py dev register kylindriver --version 0.1.0-dev --platform <platform>
python3 <kylinartifacts>/scripts/kyart.py stage --product kylindriver \
  --version 0.1.0-dev --platform <platform> \
  --file build/dist/kylindriver-v0.1.0-<platform>.tar.gz
python3 <kylinartifacts>/scripts/kyart.py link --product kylindriver --into vendor/kylindriver
```

`<kylinartifacts>` is the KylinArtifacts checkout (resolved from `KYLIN_OPC_DIR` by the other tooling).

Then run `cargo run` from `examples/rust_egui`. Without the dev link, pass your `build/<platform>/<config>/` staging directory as the explicit library path.

### Python wrapper

```bash
python scripts/build.py build
python -m unittest discover -s wrappers/python/tests -v
```

The loader checks an explicit call-site library path (absolute path to the shared library) → `<repo>/target/{release,debug}/` → `<repo>/build/<os-arch>/<config>/lib/` → the package directory. Set `KYLINDRIVER_CRED_STORE=memory` when no OS secure store is available (headless CI does this automatically). Typical use:

```python
from kylindriver import Client

with Client("./data", interval_ms=60_000) as client:
    provider = client.connect("webdav", label="Home NAS",
                              endpoint="https://nas.example/dav/",
                              username="alice", password="app-password")
    provider.put("notes/today.md", b"hello")
    print(provider.get("notes/today.md"))
```

### Other language bindings

`wrappers/dart`, `swift`, `kotlin`, `node`, `js-lite` and `go` are consumed as packages/modules (Flutter pub package, Swift Package, Maven artifact, npm package, WASM bundle, Go module). Their in-repo test commands are dispatched by `scripts/build.py test --lang <lang>`; run them through that entry rather than by hand. Both Dart examples are committed and runnable: `examples/dart_with_core` (`bin/main.dart`, `dart:ffi` over a prebuilt core) and `examples/dart_with_wrapper` (`lib/main.dart`, Flutter over `wrappers/dart`); see their READMEs for the run steps.

There are **no fixed ports or port env vars**: the WebDAV fixtures used by the Python suite and E2E start a loopback HTTP server on an ephemeral port chosen at runtime.

---

## 4. Release / production package

```bash
python scripts/build.py package
#   -> build/<platform>/<config>/{stage,pkg} and build/dist/
```

`package` stages the per-platform core slice (`include/kylindriver.h`, `lib/<os>/<arch>/<library>`, `LICENSE`, `README.md`, `kylindriver.json`) and the thin wrapper bundles, then collects the name-gated deliverables into `build/dist/`:

- core slice: `kylindriver-v0.1.0-<platform>.tar.gz`
- wrappers: `kylindriver-v0.1.0-ts-any.tar.gz` (`node`), `-wasm-any` (`js-lite`), `-dart-any`, `-swift-any`, `-kotlin-any`, `-python-any`, `-go-any`

`_assert_thin()` fails any wrapper that embeds a native core library. Run one `package` per platform and merge the results, as CI does.

`publish` is the only network step:

```bash
python scripts/build.py publish --version v0.1.0 --strict
python scripts/build.py publish --version v0.1.0 --strict --kylinartifacts-dir <checkout> --notes-file <notes.md>
```

It reads `build/dist/` (or builds and packages first when it is empty), derives `--release-type` from the version suffix (`-rcN` → non-official), maps every asset to its KylinArtifacts slot, and attaches the annotated tag message as the release body. Tooling resolves from `--kylinartifacts-dir`, `KYLINARTIFACTS_DIR`, `<KYLIN_OPC_DIR>/KylinArtifacts`, then auto-provisions into the temp-folder cache.

---

## Key notes

- **`dev` is the `sdk` form, build-only.** It builds the core (debug); `python3 scripts/build.py dev --dry-run` prints the plan with zero side effects.
- **`build/` is the only artifact root**: `build/include/kylindriver.h`, `build/<platform>/<config>/{gen,obj,lib,bin,stage,test,pkg}`, `build/dist/`. Nothing is written to `target/`, a `dist/` beside the sources, or any wrapper directory.
- **`clean` gradient**: `clean` (current `build/<p>/<c>`), `artifact`, `obj`, `cache`, `all`; also `--level 0..3`. Only `cache` / `all` delete the temp-folder cache.
- **Environment variables**: `KYLINDRIVER_CRED_STORE=memory` (headless credential store), `KYLIN_OPC_DIR` / `KYLINARTIFACTS_DIR` / `KYLIN_ARTIFACTS_REPO` / `KYLINARTIFACTS_VERSION` (publish tooling). No module-location environment variable is read, no ports, no daemon config.
- **Runtime files** go to the system temp directory, never into the repository tree.
- **Caveats found while writing this doc**:
  - The two Dart examples are real, committed hosts: `examples/dart_with_core/bin/main.dart` calls the C ABI through `dart:ffi` (pass the built library as the explicit call-site path), and `examples/dart_with_wrapper/lib/main.dart` is the Flutter reference app over `wrappers/dart` (a `path:` dependency, for development verification).
  - `examples/rust_egui/README.md` still carries the co-dev-loop exit-gate TODO (`v0.1.0-rc1` release manifest wiring); until then the `vendor/kylindriver` dev link or an explicit call-site library directory is required.
  - Remote provider I/O in `wrappers/js-lite` is host-supplied: after `attach_transport(providerId, transport)` registers a synchronous transport, remote reads, merged listings, and sync flushes reach the host store; without one, a server operation returns the typed `KD_E_PROVIDER_UNAVAILABLE` (code 4). Because the kernel is blocking while browser `fetch` is asynchronous, the SDK must run in a worker (synchronous XHR).

---

## Platform notes

- **Python command name**: the repo's own commands use `python scripts/build.py`; the `kyart` helper is invoked with `python3`. Use whichever alias maps to a Python 3.11+ interpreter on your host.
- **Environment variables in a shell**: use per-command assignments (`VAR=value command` on POSIX shells). No module-location environment variable is needed; the SDK reads only its credential/publishing variables, so only the shell syntax differs.
- **Temp directory**: `%TEMP%` on Windows, `$TMPDIR` on macOS, `/tmp` on Linux — used for background logs and the KylinArtifacts cache.
- **Executable and library names**: executables carry `.exe` on Windows; libraries are `.dll` on Windows, `.dylib` on macOS and `.so` on Linux. Both CMake examples and E2E locate them from the platform slug, so the docs use `build/kylindriver_core_only` and `<library>` generically.
- **Windows + Visual Studio**: build the C example from a Developer shell so `cl.exe` is on `PATH`; the DLL is then copied next to the exe automatically.
- **Platform-limited wrappers**: Swift (`swift`) requires Xcode (macOS); Kotlin/Java (`kotlin`/`java`) and Node (`node`) run on any host with the matching JDK/node-gyp toolchain; `js-lite` needs the `wasm32-unknown-unknown` target.
- **CI matrix**: ubuntu-22.04, macos-14, windows-2022 — each runner builds only its own platform slice.
