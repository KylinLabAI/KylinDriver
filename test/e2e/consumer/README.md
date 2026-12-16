# Consumer-side E2E layer

This subtree is a **strict external consumer** of KylinDriver. It resolves the
SDK only through the published KylinArtifacts asset declared in
`kylinartifacts.json`. It contains no `core/` source, no internal headers, no
`wrappers/` paths, no `build/` tree reference and no committed binary. The legacy
QA harness in the parent `test/e2e/` folder is a separate, offline
packaged-artifact suite (see `test/README.md`).

The contract this folder implements is `sdk-e2e-sample-app-matrix.md` sections
2, 5, 7 and 10.

## Committed declaration, evidence and lock — three different things

| File | Role |
|------|------|
| `kylinartifacts.json` | Consumer dependency **declaration**, pinned to `v0.1.0-rc1`. |
| `published-assets.json` | Committed **evidence** of the 14 published assets for that pin: real `filename` / `platform` / `layer` / `sha256` copied from the central store `manifest.json`. It is not a lock file. |
| `kylinartifacts.lock` | The **real `kyart` v2 lock** (`schema_version: 2.0.0`, `dependencies[]` with per-platform proofs). It is NOT committed yet: generating it requires `kyart install` against the published bytes, which is outside this change's standing constraints. `run.py` validates it and **fails closed** when it is missing or has the wrong shape, so a plan-only run can never be mistaken for release evidence. |

`test/unit` always compares the evidence against the committed producer fixture
`test/fixtures/kylindriver-v0.1.0-rc1-published-manifest.json` (a snapshot of
the real published entry), so a fake or stale checksum fails even in an offline
CI runner with no central-store checkout. When the central store checkout is
reachable, an additional host-only test compares both files to the live
`manifest.json`; that extra check is explicitly reported as skipped when the
checkout is absent.

## App matrix (N+M, 6 platform-primary + 5 language-primary)

| Cell | App | Platform | Language | Runner |
|------|-----|----------|----------|--------|
| P1 | `sampleWinGoTest` | `windows-x64` | Go | Windows x64 |
| P2 | `sampleMacNodeTest` | `darwin-arm64` + `darwin-x64` | Node | macOS (both arches) |
| P3 | `sampleLinuxCppTest` | `linux-x64` | C++ | Linux x64 |
| P4 | `sampleIOSSwiftTest` | `ios-arm64` device + simulator | Swift | iOS device / simulator |
| P5 | `sampleAndroidKotlinTest` | `android-arm64` | Kotlin | Android device / emulator |
| P6 | `sampleOhosArkTSTest` | `ohos-arm64` | ArkTS | OHOS device / DevEco |
| L1 | `sampleMacPythonTest` | `darwin-arm64` | Python | macOS |
| L2 | `sampleMacRustTest` | `darwin-arm64` | Rust | macOS |
| L3 | `sampleMacJavaTest` | `darwin-arm64` | Java | macOS |
| L4 | `sampleAndroidDartTest` | `android-arm64` | Dart | Android device / emulator |
| L5 | `sampleMacWasmTest` | `any` (runner = macOS) | JS-Lite / WASM | headless browser |

`apps/matrix.json` is the machine-readable form of this table: 11 apps, 6
platforms and 11 language entry points. Architecture variants are extra runs of
one app, never new apps. A `platform=any` cell is included only for an
unfiltered run or a `darwin-*` cell — it never leaks into another OS cell.

## Run it

The **single build entry** owns the E2E stage; CI YAML only calls it:

```bash
python scripts/build.py build --e2e --app sampleMacNodeTest --strict
python scripts/build.py test --e2e --version v0.1.0-rc1 --strict
python scripts/build.py test --e2e --platform darwin-arm64 --strict
```

`test --e2e` validates the committed evidence, requires a real `kyart` v2 lock,
restores the published bytes with `kyart install --frozen`, runs the selected
apps, then calls `scripts/compare.py` for the byte-identical conformance gate.
`build --e2e` validates and restores too, then builds without running.

The restore is gated by local lock proof, not by directory existence. Before
selecting an app, `run.py` checks declaration/lock structure, host proof,
`.kyart-store.json` slot index, sha256, real slot bytes and vendor link
provenance. A proven tree prints
`==> deps already satisfy kylindriver kylinartifacts.lock; skip kyart install`
and performs no KyArt or Git invocation. An unproven tree restores with a
process-scoped empty `credential.helper` plus `GIT_TERMINAL_PROMPT=0`;
`KYLIN_ALLOW_GUI_CRED=1` removes only that static empty helper for private
mirrors. `--force-install` overrides readiness, `--skip-install` is a hard
no-restore override, and both together fail closed (exit `2`). A failed restore
writes a redacted diagnostic under `$TMPDIR/KylinDriver/bootstrap-logs/`;
tokens are never logged or placed in argv.

`--dry-run` is a **plan-only** wiring check: it prints the selected cells and
the readiness decision, returns `0`, but never restores bytes, runs an app or
emits a conformance result. With `--strict` even that is refused (exit `2`), so
CI cannot accept a plan as evidence; the single build entry executes this check
for real rather than short-circuiting it under its own dry-run. The helpers can
also be called directly for offline unit checks — a direct `compare.py` call is
**not** release evidence, only `test --e2e` is:

```bash
python test/e2e/consumer/scripts/run.py --dry-run
python test/e2e/consumer/scripts/compare.py --results <file> --environment <file>
```

Exit codes are the app/CLI contract: `0` all cases pass, `1` functional failure
or conformance mismatch, `2` environment/setup failure (SDK not resolved, invalid
lock, native library not loaded, device or toolchain unavailable). A missing or
unimplemented app is exit `2`, never a silent green cell.

## Contract

- `cases/v1.json` — one shared C01–C09 baseline with fixed golden literals,
  versioned against C ABI major `1` (derived from `kd_version()`'s ABI 1.0
  encoding). Adding a case is additive and requires all 11 apps to pass in the
  same change; a breaking C ABI change needs a new case-set version and reviewed
  goldens.
- `golden/v1.json` — the canonical expected results payload. Goldens are fixed
  literals, never computed by reimplementing core logic, and must be reviewed
  against the first real consumer-app run before they can be release evidence.
- `scripts/canonical.py` — canonical result payload + separate environment
  report helpers. Lives inside this subtree so the consumer helpers never import
  from the SDK's other test trees.
- `scripts/run.py` — validates the pin and evidence, refuses a
  development-linked library, checks the real `kyart` v2 lock, restores published
  bytes, launches apps, collects canonical results and separate environment
  reports, and supports `--negative-missing-lib` for the C08 no-fallback case.
  Structured JSON trace lines record entry/exit, key branches and the external
  `kyart` call; no secret values are logged.
- `scripts/compare.py` — byte-identical comparison against the golden, the
  `sdk_version` pin assertion and the `native_loaded` assertion. In negative
  mode the expectation inverts: a hard load error (`native_loaded: false`) is
  the expected outcome.
- A results payload contains only `results`; `sdk_version`, `platform`,
  `language`, `binding`, `native_loaded` and runner details go into the separate
  environment report. No timestamps, absolute paths or host names are compared.
- Release evidence never comes from `-dev` linked or locally staged bytes.

## Deliberate omissions / deferrals

- The 11 independent app projects are **declared but not implemented**. They need
  published bytes, per-language toolchains and runner cells; `run.py` fails hard
  with exit `2` for an unimplemented cell instead of reporting a green matrix.
- Generating and committing the real `kylinartifacts.lock` requires a
  `kyart install` against published bytes; until then `test --e2e` fails closed.
- The headless-browser WASM cell (L5) needs a browser runner; the macOS Node and
  WASM branches must both be covered before release even if they ship as one
  `ts-any` asset.
- Nightly real-device runs, full failure-artifact collection (result JSON,
  crash dumps, screenshots) and the four cadence stages belong to the CI wiring
  follow-up; only the sanitized KyArt bootstrap diagnostic is written to the
  system temp folder today.
- The legacy in-repo harness in `test/e2e/` is intentionally left in place so
  its existing tests keep running; migrating it into `integration/` is a
  separate change.
