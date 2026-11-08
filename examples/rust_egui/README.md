# rust_egui — KylinDriver cross-platform test app

A minimal GUI app (`egui`/`eframe`) that integrates KylinDriver **directly over
the C ABI** (no language wrapper) and exercises one file — `data/data.md` —
through `put` / `get` / `list` / `delete` / `sync` plus the status stream.
Its only purpose is quick integration and verification on Windows, macOS, iOS,
Android and OHOS. It is not a product UI.

## How it consumes the SDK

`build.rs` resolves the prebuilt core in this order (never a build-tree binary
from `build/` — `scripts/build.py e2e`: "never trusts a build-tree binary"):

1. `KYLINDRIVER_LIB_DIR` — explicit directory override (must contain
   `include/kylindriver.h` + the library).
2. `vendor/kylindriver` — the git-ignored dev link created by `kyart link`
   (Local SDK Co-Dev Loop). **This is the development path.**
3. Release mode — the published `kylinartifacts.json` manifest; wired at the
   co-dev loop exit gate (TODO-002, v0.1.0-rc1 pre-release).

### Local SDK Co-Dev Loop (development)

From the repo root:

```bash
# producer lane — build + package the core, then warm the dev bytes (NO publish).
# The artifact keeps the manifest version; `-dev` is the store-level dev marker.
python scripts/build.py build
python scripts/build.py package
python3 "$KYLIN_OPC_DIR/KylinArtifacts/scripts/kyart.py" dev register kylindriver \
  --version 0.1.0-dev --platform darwin-x64
python3 "$KYLIN_OPC_DIR/KylinArtifacts/scripts/kyart.py" stage --product kylindriver \
  --version 0.1.0-dev --platform darwin-x64 \
  --file build/dist/kylindriver-v0.1.0-darwin-x64.tar.gz

# consumer lane — link the dev bytes into this repo (git-ignored), then check
python3 "$KYLIN_OPC_DIR/KylinArtifacts/scripts/kyart.py" link --product kylindriver \
  --into vendor/kylindriver
python3 "$KYLIN_OPC_DIR/KylinArtifacts/scripts/kyart.py" status
```

Exit gate (once integration is stable): TODO-002 pre-releases
`v0.1.0-rc1` via the official qa-release-manager workflow, the consumer bumps
`kylinartifacts.json` to it, and `kyart install` replaces the dev symlink with
the released, audited link.

## Build & run (desktop)

```bash
cd examples/rust_egui
cargo run            # debug build + launch
cargo test           # integration tests against the linked dev library
```

The crate is standalone (not a root-workspace member) so the core keeps
building without any example installed.

## Per-platform notes

| Platform | Target | Notes |
|----------|--------|-------|
| macOS | host | `.dylib` from the dev link; iCloud row shows unavailable unless the core is built with `--features icloud-bridge` and the app carries a CloudKit entitlement |
| Windows | host | MSVC links `kylindriver.lib`; run with `kylindriver.dll` beside the exe |
| Linux | host | `.so` from the dev link |
| iOS | `aarch64-apple-ios` | Xcode shell project wraps the built binary; core needs `--features icloud-bridge` for iCloud |
| Android | `aarch64-linux-android` | NDK toolchain (`cargo-ndk`); load the `.so` from `jniLibs` |
| OHOS | `aarch64-unknown-linux-ohos` | OHOS SDK/NDK toolchain; REST providers only (no native HUAWEI Drive Kit bridge yet) |

Mobile/OHOS packaging is environment provisioning, not app code — the UI and
FFI layer are identical on every target.

## Known limits surfaced by design

- iCloud is Apple-only: on other platforms the row is correctly disabled.
- iCloud transfers move in 16 MiB parts (resumable upload and download), so a
  very large file costs one bridge round trip per part; a write within 16 MiB
  crosses inline in a single call, while every read plans its geometry first.
- WebDAV credentials typed into the connect form are held in memory only and
  are never written to the on-screen log (the core's own credential handling
  applies on top).
- `kd_list` returns JSON; this app extracts the `uri` field of each entry.

## Verification status

Automated (`cargo test`): client lifecycle, provider registry (all five kinds),
probe details, status subscribe/unsubscribe, status-before-activity,
unknown-kind rejection — all against the real `libkylindriver`.
Human e2e (per TODO-001): connect a real WebDAV (NAS or `dav.jianguoyun.com/dav/`),
then put → list → get → delete `data.md`, and watch idle → syncing → idle/error
in the status bar.
