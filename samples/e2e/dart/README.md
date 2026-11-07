# Dart/Flutter E2E corpus runner

The shared Dart runner for KylinDriver's end-to-end lane. It drives the same
fixture, executes the same cases, and writes the same frozen report document as
`samples/e2e/java`, `samples/e2e/rust`, and `samples/e2e/c`.

- 11 op-corpus cases from `test/case_lists/core.json`: `XLANG-PUT-1..3`,
  `XLANG-GET-1..2`, `XLANG-LIST-1..2`, `XLANG-ERR-1..3`, `XLANG-DELETE-1`.
- `XE-01` … `XE-20` from the corpus `e2e.cases` array.

The five Flutter samples (`samples/sample-{win,mac,linux,android,ios}-dart-test`)
depend on this package, so the app screen and the CI CLI exercise exactly the
same code.

## Requirements

- Flutter SDK (3.35 or newer) — `package:kylindriver` is a Flutter package
  because its widgets import `dart:ui`, so the dependency graph must be resolved
  with the Flutter SDK even though this runner itself only uses `dart:io` and
  `dart:ffi`.
- A built native core for the host platform (see the platform sample README).
- Python 3 for `test/e2e/sample_stub.py`.

## Run

From a checkout (either from the repository root or from this folder):

```bash
python test/e2e/sample_stub.py --json
# -> {"dav_url": "http://127.0.0.1:PORT/", "control_url": "http://127.0.0.1:PORT"}

export KYLINDRIVER_E2E_STUB=http://127.0.0.1:PORT/
export KYLINDRIVER_E2E_CONTROL=http://127.0.0.1:PORT
export KYLINDRIVER_CRED_STORE=memory
export KYLINDRIVER_LIBRARY=build/windows-x64/release/stage/core/lib/windows/x64/kylindriver.dll

flutter pub get
dart run bin/kylindriver_e2e.dart --self-test \
  --report build/reports/report-windows-x64-dart.json
```

`--self-test` is accepted for parity with the other runners; running the corpus
is the self-test. `--probe-missing-library` is the child mode used by `XE-20`:
it opens the library named by `KYLINDRIVER_LIBRARY` and exits `2` when that
fails.

Exit codes match the Java runner: `0` all cases passed, `1` at least one case
failed, `2` the suite could not be set up (missing environment, missing case
list, unloadable core).

## Environment

| Variable | Default | Meaning |
| --- | --- | --- |
| `KYLINDRIVER_E2E_STUB` | required | WebDAV base URL printed by the stub |
| `KYLINDRIVER_E2E_CONTROL` | required | Control server base URL printed by the stub |
| `KYLINDRIVER_CASE_LIST` | `test/case_lists/core.json` | Corpus to run (resolved from the CWD, then its parents) |
| `KYLINDRIVER_SAMPLE_LANGUAGE` | `dart` | `language` field in the report |
| `KYLINDRIVER_PLATFORM` | host | `platform` field, e.g. `windows-x64`, `android-arm64` |
| `KYLINDRIVER_CORE_VERSION` | `unknown` | `core_version` field |
| `KYLINDRIVER_CRED_STORE` | — | Set to `memory`; anything else prints a warning |
| `KYLINDRIVER_LIBRARY` | platform loader | Explicit path to the native library |

Flutter apps have no process environment on mobile, so `KYLINDRIVER_E2E_STUB`,
`KYLINDRIVER_E2E_CONTROL`, `KYLINDRIVER_CASE_LIST`, `KYLINDRIVER_PLATFORM`,
`KYLINDRIVER_SAMPLE_LANGUAGE`, and `KYLINDRIVER_CORE_VERSION` also fall back to
`--dart-define` values of the same name. The environment always wins when both
are present. `KYLINDRIVER_CRED_STORE` is **not** forwarded to the native core by
a define — the core reads the real process environment — so on a simulator use
`xcrun simctl launch --setenv KYLINDRIVER_CRED_STORE=memory …`.

## Report

The report schema is the one `test/runners/report.py` enforces: `schema` (1),
`platform`, `language`, `wrapper_version`, `core_version`, `abi_version`,
`generated_at` (UTC `yyyy-MM-ddTHH:mm:ssZ`), `cases` (`id`, `status`, `detail`,
optional `code`), `hashes`, `list_order`, and `error_codes`.

```bash
python test/runners/report.py validate build/reports/report-windows-x64-dart.json
python test/runners/report.py diff --mode xl01 \
  samples/e2e/java/build/reports/report-windows-x64-java.json \
  build/reports/report-windows-x64-dart.json
```

## Implementation notes

- HTTP is `dart:io`'s `HttpClient` only (`/reset`, `/offline`, `/online`,
  `/bytes`); there is no third-party HTTP dependency.
- The wrapper's public facade (`StorageClient`, `Provider`) is used everywhere
  except where the Java reference runner also drops to the raw ABI: null
  handles (`XE-02`, `XE-12`, `XE-18`), the full provider registry
  (`XE-03`), and `XE-09`'s explicit-capacity reads.
- SHA-256 is implemented locally so the report hashes do not need a crypto
  package.
- `XE-20` reruns this executable with `KYLINDRIVER_LIBRARY` pointing at a
  missing path and asserts exit code `2` plus a message naming that path. On
  iOS and Android, where the OS does not let an app spawn a Dart VM child, the
  same probe runs in a fresh isolate and maps a failed load to exit code `2`;
  the assertion is unchanged.
