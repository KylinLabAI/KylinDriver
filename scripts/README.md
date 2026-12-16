# KylinDriver build script

`scripts/build.py` is the **single build entry point** shared by local development and
CI. The command an engineer runs locally is exactly what a CI runner runs
(ScriptContract §0 / §2; Engine §4.1). It is stdlib-only Python 3.11+ and
writes artifacts only under `build/`; the dependency cache and E2E scratch stay
in `$TMPDIR/KylinDriver/` (repo rule), never in the tree.

```
python scripts/build.py {build|test|clean|package|publish} [options]
```

Every subcommand accepts the five contract params: `--lang`, `--platform`,
`--version`, `--strict`, `--allow-cross` (plus `--dry-run`, and the no-op
switches `--no-install` / `--no-package` / `--no-sdk`).

## Subcommands

| Call | Purpose | Network |
|------|---------|:---:|
| `build` | compile the Rust core, regenerate the cbindgen header, stage `build/<platform>/<config>/` | No |
| `dev [--dry-run] [--no-build]` | **required** build-and-launch entry (ScriptContract §2.6), `sdk` form: builds the core and ends at the staged-artifact banner; pure client SDK with no app/service, so `DEV_PLAN.launch` is `None`. `--dry-run` prints the plan and spawns nothing | No |
| `test` | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, case-list validation, Python wrapper tests, packaged-artifact E2E | No |
| `clean [level]` | graded cleanup: `none` \| `default` (current `build/<p>/<c>`) \| `artifact` \| `obj` \| `cache` \| `all`; `--level 0..3` maps to `none`/`artifact`/`obj`/`all` | No |
| `package` | produce the per-platform core slice and the thin wrapper packages, stage into `build/dist/` | No |
| `publish` | build + package (when `build/dist/` is empty) and deliver every staged asset to KylinArtifacts **and** the declared `github-release` channel (`KylinLabAI/KylinDriver-SDK`, official versions only) | Yes |

`clean` never deletes the dependency cache unless you ask for it: `artifact` drops
`bin/lib/pkg/stage` of the current target plus `build/dist/`, `obj` drops `obj/gen`,
`all` removes `build/`, and `cache` removes only the temp-folder cache.

## Parameters

| Parameter | Rule |
|-----------|------|
| `--lang` | `all` (default) or a comma-separated subset of `rust, dart, swift, kotlin, java, cpp, arkts, node, js-lite, python, go` |
| `--platform` | `auto` (host-native) or a slug from the Engine §3 matrix; a non-host-native target needs `--allow-cross` |
| `--version` | exact `v`-prefixed version; when omitted it is read from the repo's own manifest (`Cargo.toml` `[workspace.package]`) |
| `--strict` | CI mode: a missing toolchain is fatal, and a `--version`/manifest drift is fatal (without it you get `skip [lang]` and a warning) |
| `--allow-cross` | accepts a non-host-native slug for packaging only; the Rust step still refuses to cross-compile (each OS runner builds its own slice). Never required for `--platform any` |
| `--config` | `debug` \| `release` \| `relwithdebinfo` \| `minsizerel`, default `release`. A top-level option, so it goes **before** the subcommand: `scripts/build.py --config debug build` |
| `publish --kylinartifacts-dir` | explicit path to the KylinArtifacts checkout (CI pins it instead of auto-provisioning) |
| `publish --notes-file` | override the store release body (default: the annotated tag message) |
| `publish --no-github-release` | store-only publish: skip the declared `github-release` channel. LOCAL use only (when `gh` is not authenticated to the SDK repo) — CI never passes it |
| `build --e2e` / `test --e2e` | drive the strict external-consumer E2E subtree (published bytes only); an option of the existing subcommands, never a second entry point |
| `--app` / `--negative-missing-lib` | with `--e2e`: select one canonical app, or run the C08 no-fallback case |

`--version` is also gated against every probed manifest: the release core
(`v0.1.0-rc1` → `0.1.0`) must equal the version each manifest declares.

## Consumer E2E and offline contract suites

`test` now runs the offline `test/unit` and `test/integration` contract suites
first — the suite map lives in `test/README.md`. `package` also refuses any
single asset over 2 GB instead of letting a channel split it silently.

The strict external-consumer layer is a **separate stage** driven through the
same entry point, not a second build tool:

```bash
python scripts/build.py build --e2e --app sampleMacNodeTest --strict
python scripts/build.py test --e2e --version v0.1.0-rc1 --strict
python scripts/build.py test --e2e --platform darwin-arm64 --strict
```

`test --e2e` validates the committed declaration + published-asset evidence,
requires a real `kyart` v2 lock, then restores the published bytes with
`kyart install --frozen`, runs the selected apps and compares their canonical
result payload byte-for-byte against the golden with a `native_loaded`
assertion. It refuses development-linked bytes and returns exit `2` for a
missing lock, app, toolchain or device — never a silent green cell. `--dry-run`
is a plan-only wiring check and is refused under `--strict`. See
`test/e2e/consumer/README.md` for the 11-app matrix and the deferrals.

## Non-interactive dependency bootstrap (TODO-027)

The single entry point never leaves a GUI credential helper enabled for a
dependency restore. `scripts/with_git_env.py` is the one process-scoped helper:
it preserves existing `GIT_CONFIG_*` pairs, sets `GIT_TERMINAL_PROMPT=0`, and
appends `credential.helper=""` at the next free index. `KYLIN_ALLOW_GUI_CRED=1`
is the private-mirror opt-out; it only removes static empty helpers and keeps
real config (including token-bearing `url.*.insteadOf` entries) unchanged. No
global Git helper is installed by this repo.

The E2E restore decision is lock-verified and local: declaration/lock structure,
host proof, `.kyart-store.json` slot index, sha256, real slot bytes and vendor
link provenance are all checked before any restore. A ready tree prints
`==> deps already satisfy kylindriver kylinartifacts.lock; skip kyart install`
and makes no KyArt or Git call. `--force-install` restores even when ready,
`--skip-install` is a hard no-restore override, and passing both fails closed
before app selection. Unproven restores use the scoped env above; KyArt output
is captured, replayed only after redaction, and a failed restore writes a
sanitized artifact under `$TMPDIR/KylinDriver/bootstrap-logs/`. Tokens are never
placed in argv, repository files, logs or exception messages by these paths.
CI routes KyArt/tooling Git steps through the same wrapper while retaining the
existing token injection as an env-config rewrite.

See the [non-interactive dependency bootstrap best practice](../../../../KylinLab.OPC/KylinLab.OPC.Engineering/best_practice/non-interactive-dependency-bootstrap-keychain-popups.md)
for the shared contract.

## Language → asset token

Thin wrapper assets carry the store token, never the raw `--lang` value
(`references/lang-token-map.md`):

| `--lang` | token | asset |
|----------|-------|-------|
| `node` | `ts` | `kylindriver-<v>-ts-any.tar.gz` |
| `js-lite` | `wasm` | `kylindriver-<v>-wasm-any.tar.gz` |
| `dart` | `dart` | `kylindriver-<v>-dart-any.tar.gz` |
| `swift` | `swift` | `kylindriver-<v>-swift-any.tar.gz` |
| `kotlin` | `kotlin` | `kylindriver-<v>-kotlin-any.tar.gz` |
| `java` | `java` | `kylindriver-<v>-java-any.tar.gz` |
| `cpp` | `cplusplus` | `kylindriver-<v>-cplusplus-any.tar.gz` |
| `arkts` | `arkts` | `kylindriver-<v>-arkts-ohos-arm64.har` |
| `python` | `python` | `kylindriver-<v>-python-any.tar.gz` |
| `go` | `go` | `kylindriver-<v>-go-any.tar.gz` |
| `rust` | `rust` | `kylindriver-<v>-<platform>.tar.gz` (core slice) |

## Platform matrix

| Host | Native target | Matrix |
|------|---------------|--------|
| macOS | `darwin-arm64` / `darwin-x64` | `darwin-*`, `ios-*`, `android-arm64`, `ohos-arm64`, `linux-*`, `wasm32` |
| Windows | `windows-x64` | `windows-*`, `android-arm64`, `ohos-arm64`, `linux-*`, `wasm32` |
| Linux | `linux-x64` | `linux-*`, `android-arm64`, `ohos-arm64`, `wasm32` |

Each OS runner builds its own core slice; the Rust step refuses a non-host-native
target instead of pretending to cross-compile. `wasm32` and the simulator slugs are
build-time-only and never appear in an asset name.

### iOS XCFramework

`package --platform ios-arm64` additionally produces the static Apple container
next to the plain core-slice tarball:

- the device slice (`ios-arm64`) is packaged as built, and the simulator slices
  `ios-sim-arm64` / `ios-sim-x64` are built by the same run;
- `libkylindriver.a` (the crate's `staticlib`) plus `Headers/kylindriver.h` are
  written into `KylinDriver.xcframework/<LibraryIdentifier>/` with a per-slice
  `Info.plist`, and the top-level `Info.plist` lists all three slices;
- the bundle is staged in `build/ios-arm64/<config>/pkg/` and published as
  `kylindriver-<v>-ios-arm64-xcframework.tar.gz` into `build/dist/` (a slot of
  its own — the raw device slice keeps `ios-arm64`).

The assembly is plain directory + plist work, so `test/core/test_xcframework.py`
can verify the bundle from synthetic `.a` files on any host; producing the real
slices needs a macOS host with the iOS Rust targets. The iOS app links the static
slice — no downloaded dylib is ever loaded (see `wrappers/swift/README.md`).

## Output layout (single root)

```
build/
  include/kylindriver.h                 # cbindgen output, repo-wide contract (all wrappers read it)
  <platform>/<config>/
    gen/                                # generated headers (copy of the repo-wide header)
    obj/                                # CARGO_TARGET_DIR — no second `target/` root
    lib/                                # the shared library produced by `build`
    bin/                                # executables (unused today)
    stage/                              # package trees before tarring
    test/                               # test scratch
    pkg/                                # delivery-ready archives
  dist/                                 # the ONE delivery-staging root (`package` → `publish`)
  .cache/                             # nothing: the cache lives in the system temp folder
```

Nothing is written to `target/`, to a `dist/` beside the sources, or to any
wrapper directory. Non-artifact scratch/cache lives under
`$TMPDIR/KylinDriver/cache`.

## Core slice vs thin wrapper

- A **core slice** is per platform: `include/kylindriver.h`,
  `lib/<os>/<arch>/<library>`, `LICENSE`, `README.md`, and `kylindriver.json`.
- A **thin wrapper** is source plus, for `js-lite`, its compiled wasm-bindgen
  output: `kylindriver-<v>-<token>-any.tar.gz`. `_assert_thin()` fails any
  wrapper that embeds `lib/<os>-<arch>/` or a compiled native core library.
- Wrapper packaging does not require that wrapper's toolchain, so a packaging-only
  runner can ship a binding it never compiles; `build` does compile the Rust core
  (and js-lite) and `test` needs each language's own tool.

## Publish

`publish` reads `build/dist/` (or builds and packages first), derives
`--release-type` from the version suffix (`-rcN` → non-official, otherwise
official), maps every asset to its KylinArtifacts slot, and calls
`kyart publish` once per asset with the annotated tag message as the release
note. The store product is always `kylindriver`; edition/language/platform ride in
the `--platform` slot. Tooling is resolved from `--kylinartifacts-dir`,
`KYLINARTIFACTS_DIR`, `KYLIN_OPC_DIR/KylinArtifacts`, then auto-provisioned into
the temp-folder cache.

`publish` owns **both** declared destinations, in this order:

1. **KylinArtifacts** — the always-on central store, for every version (see above).
2. **`github-release`** — the only external channel in
   `distribution.channels` (`kylin_app/apps/KylinDriver/config.yaml`, declared in
   `draft/KylinDriver/docs/production/deployment/release_channels.yaml`).
   `project_form: sdk` + a binary release channel is SDK routing **route C**, so the
   assets are attached to the EXTERNAL release repo `KylinLabAI/KylinDriver-SDK`
   (GitHub primary) — never to the source repo (SDK rule B.4b). Override the repo with
   `GITHUB_RELEASE_REPO`; credentials come from `GH_TOKEN` / `GITHUB_TOKEN` (the `gh`
   CLI must be on `PATH` — a missing `gh` fails loudly, it is never skipped).
   `-rcN` pre-releases **never** reach the release repo (KylinArtifacts only); an
   official `vX.Y.Z` creates the release the first time and thereafter refreshes it
   in place (`--clobber` upload + body from the same annotated-tag note). No run
   ever deletes or moves a delivered tag/release.

Run the same command CI runs, with the same result, on a laptop:

```bash
gh auth status                                   # required for the official path
python3 scripts/build.py publish --version v0.1.0 --strict
# a laptop without gh auth to the SDK repo — store copy only, explicitly:
python3 scripts/build.py publish --version v0.1.0 --strict --no-github-release
```


## Header contract

`build/include/kylindriver.h` stays at a single path because several consumers
read it directly (`wrappers/go` cgo CFLAGS, the `wrappers/node` and
`wrappers/kotlin` shim builds, the `wrappers/swift`/`dart` bindings, the
`wrappers/python` ctypes layer, and the E2E helpers). It is still inside the
single `build/` root; a tracked handwritten `*.h` / `*.hpp` remains a hard failure.
