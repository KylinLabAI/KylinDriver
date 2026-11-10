# KylinDriver

Open-source **BYOS (Bring Your Own Storage)** client storage SDK for third-party apps.

## Overview

KylinDriver gives an app one storage API — `put` / `get` / `list` / `delete` /
`sync` — over the storage the **user** already owns: a home NAS or Jianguoyun via
WebDAV, the app's iCloud container, Google Drive, OneDrive, or HUAWEI Drive. The
host app stays stateless and free of storage lock-in, while users decide where
their data lives.

The SDK is local-first: reads and writes hit the local copy, an offline queue
survives restarts, and a scheduled sync worker aligns the local copy with the
chosen provider. An optional zero-knowledge vault encrypts content before it
leaves the device, so the storage provider only ever sees ciphertext.

## Features

- **One API, five provider families in v0.1** — WebDAV (NAS + Jianguoyun),
  iCloud (CloudKit app container, iOS/macOS), Google Drive, OneDrive, HUAWEI
  Drive. Every provider implements the same connector contract.
- **Client-only OAuth 2.0 PKCE** — no backend is required; the integrating app
  supplies its own vendor credentials and tokens stay in the platform secure
  store: Keychain, Credential Manager, libsecret, and the HUKS keystore on OHOS.
  Hosts can still inject their own `ClientConfig.cred_store`, and
  `KYLINDRIVER_CRED_STORE=memory` keeps tests hermetic.
- **Local-first and offline-capable** — durable local cache plus an offline
  write queue that flushes on reconnect without dropping writes.
- **Predictable conflict rule** — Last-Write-Wins with the remote etag/version
  as the primary signal, local mtime as fallback, and a local tie-break.
  Per-record metadata is versioned (`policy_version`) so multi-device features
  can be added without a destructive migration.
- **Optional zero-knowledge encryption** — AES-256-GCM content encryption with
  an Argon2id-derived key; the target storage only sees ciphertext.
- **Copy-paste integration UI** — a native `pickProvider()` chooser and a
  `StorageStatusCard` that reports idle / syncing / error.
- **One compute core, many hosts** — a single Rust kernel behind a stable C ABI
  (`libkylindriver` + `kylindriver.h`) with zero-compute wrappers for
  Dart/Flutter, Swift, Kotlin, ArkTS, Java, Node, Web/WASM, Python, and Go.
- **Apache-2.0** — free for indie and development use.

## Repository layout

| Path | Purpose |
|------|---------|
| `core/` | Single compute layer: Rust kernel (`local/`, including the connectors in `local/src/connector/`), provider design notes (`cloud/`), platform-native bridges (`native/`) |
| `wrappers/` | Thin per-language bindings over the C ABI (`dart`, `swift`, `kotlin`, `arkts`, `java`, `node`, `js-lite`, `python`, `go`, `cpp`, `rust`) |
| `examples/` | Integration demos: `core_only_cpp` (C ABI directly), `dart_with_core`, `dart_with_wrapper` |
| `test/` | Centralized tests: peer suites (`core/`, `wrappers/`, `unit/`, `integration/`, `e2e/`), the strict external-consumer E2E subtree (`e2e/consumer/`), shared `runners/`, `case_lists/`, `fixtures/`, `tools/`, and the `test/README.md` suite map |
| `docs/` | `references.md` pointer plus `engineering` / `production` links into the centralized doc repo |
| `scripts/` | Unified build entrypoint (`scripts/build.py`, added by the release-build stage) |
| `build/` | The single artifact root (gitignored, created by the build) |

## Integration paths

| If you… | Use | You get |
|---------|-----|---------|
| Control the host language and want zero runtime dependencies | `core/` C ABI / prebuilt `libkylindriver` | Full `StorageClient` control, no wrapper |
| Build a Flutter/Dart app | `wrappers/dart` | FFI binding + chooser/status UI bindings |
| Build a native Apple app | `wrappers/swift` | Swift Package over the dylib, including the iCloud bridge |
| Build an Android or JVM app | `wrappers/kotlin` | JNI binding |
| Build a HarmonyOS app | `wrappers/arkts` | ArkTS binding over a NAPI shim, shipped as a `.har` |
| Build a desktop JVM app | `wrappers/java` | JNA binding over the dylib/DLL |
| Build a Node.js / Electron app | `wrappers/node` | N-API binding over the dylib |
| Build for the web | `wrappers/js-lite` | Core compiled to WASM: local-first in memory (put/get/list, queue, privacy lock); remote provider sync pending host transport |
| Build a Python service or tool | `wrappers/python` | `ctypes` binding |
| Build a Go service | `wrappers/go` | `cgo` binding |

The core is delivered as prebuilt `os-arch` binaries. Consumers never compile
the Rust core and never `git`-depend on this repo's source.

## Documentation

Authored documentation lives in the centralized `kylin_app` repo and is surfaced
here through `docs/engineering` and `docs/production` (machine-specific links,
not committed). The single entry point is
[docs/references.md](docs/references.md) — it also explains the one-time
`kylin_app` clone needed to make the links resolve.

Start with:

- [docs/engineering/requirement.md](docs/engineering/requirement.md) — what the SDK must do
- [docs/engineering/solution.md](docs/engineering/solution.md) — architecture and module division
- [docs/engineering/tech_design.md](docs/engineering/tech_design.md) — C ABI, DDL, sequences, state machines

## Getting Started

### Prerequisites

Work on only the layer you need:

| You're working on… | You need |
|--------------------|----------|
| **Core** (`core/`) | Rust `stable` (pinned by `rust-toolchain.toml`) |
| **Dart wrapper** (`wrappers/dart`, Dart examples) | Flutter 3.47.x / Dart 3 |
| **Swift wrapper** (`wrappers/swift`) | Swift 5.9+ and Xcode (iOS/macOS) |
| **Kotlin wrapper** (`wrappers/kotlin`) | JDK 17+ |
| **ArkTS wrapper** (`wrappers/arkts`) | DevEco Studio 5 / OHOS SDK (`OHOS_NDK` or `DEVECO_SDK_HOME`), `ohpm` |
| **Java wrapper** (`wrappers/java`) | JDK 17+ and Gradle (JNA supplied by the module) |
| **Node wrapper** (`wrappers/node`) | Node.js 20 LTS |
| **Web wrapper** (`wrappers/js-lite`) | Node.js 20 LTS + the `wasm32-unknown-unknown` Rust target |
| **Python wrapper** (`wrappers/python`) | Python 3.11+ |
| **Go wrapper** (`wrappers/go`) | Go 1.22+ and a C toolchain (`cgo`) |
| **Build tooling / CI** | Python 3.11+ (stdlib only) |

### First run

```bash
git clone https://gitee.com/KylinLab/KylinDriver
cd KylinDriver

# Documentation only: clone the centralized doc repo so docs/* resolve.
git clone https://gitee.com/KylinLab/kylin_app "$KYLIN_APP_DIR"

# Verify the toolchain that applies to your layer.
rustc --version      # core
python --version     # build tooling
```

### Build

`scripts/build.py` is the single entry point (Python 3.11+, stdlib only):

```bash
python scripts/build.py build     # cargo build + cbindgen header
python scripts/build.py test      # contract suites + fmt + clippy + tests + case lists + Python + E2E
python scripts/build.py package   # -> build/<platform>/<config>/ + build/dist/
python scripts/build.py test --e2e --version v0.1.0-rc1 --strict  # consumer E2E (published bytes)
```

The `--e2e` option of `build` / `test` drives the strict external-consumer
subtree in `test/e2e/consumer/`: it declares the pin, commits real published
asset evidence and restores the published artifact through `kyart install
--frozen` once a real committed lock exists — never the local build tree. Until
that lock is generated, the stage fails closed instead of reporting a green run.

Never hand-run `cargo` / `flutter` / `npm` per directory; CI runs
`python scripts/build.py test` and `package` on ubuntu-22.04, macos-14, and
windows-2022.

## Usage

The v0.1 surface is one client object per app, one provider chosen by the user,
and a status stream for the UI:

- `pickProvider()` — show the native chooser and persist the user's choice.
- `put(path, bytes)` / `get(path)` / `list(prefix)` / `delete(path)` — local-first
  operations; the sync worker reconciles with the provider.
- `sync()` — run a sync pass now (a scheduler also runs periodic passes).
- `StorageStatusCard` — bind to the status stream (`idle` / `syncing` / `error`).

The exact signatures per language are defined in
[docs/engineering/module/storage-api.md](docs/engineering/module/storage-api.md)
and [docs/engineering/module/ffi-adapter.md](docs/engineering/module/ffi-adapter.md).

## Development

`scripts/build.py` is the only build entrypoint. Run `python scripts/build.py test`
before opening a PR; it enforces formatting, clippy, the Rust test suite, the
shared case lists, and the packaged-artifact E2E suite. `python scripts/build.py
package` produces the `build/<platform>/<config>/` tree and stages the
deliverables into `build/dist/`.

Tests are centralized under `test/`; [`test/README.md`](test/README.md) is the suite map with one runner entry per suite:

- `test/unit/`, `test/integration/` — offline contract suites (run by `build.py test`)
- `test/e2e/consumer/` — strict external-consumer E2E subtree (11-app matrix, C01–C09, committed declaration + published-asset evidence, fail-closed lock gate)
- `test/core/` — Rust kernel tests
- `test/wrappers/` — per-wrapper conformance tests
- `test/runners/` — language runners that execute the shared case lists
- `test/case_lists/` — cross-language consistency cases (`core.json`)
- `test/fixtures/` — shared fixtures (generated artifacts stay in the system temp folder)

## Contributing

1. Read [AGENTS.md](AGENTS.md) and the design docs listed in
   [docs/references.md](docs/references.md) before changing code.
2. Create a feature branch; `master` is the default branch.
3. Keep the C ABI stable. Update the design doc first when a signature or
   behavior changes, then the code and tests.
4. Run the relevant tests before opening a PR, and describe the platform impact.

## License

Apache License 2.0 — see [LICENSE](LICENSE).
