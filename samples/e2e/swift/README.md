# Shared Swift E2E runner

`kylindriver-e2e` is the Swift twin of `samples/e2e/java` and
`samples/e2e/rust`. It executes the shared corpus
(`test/case_lists/core.json`, 11 op cases) plus `XE-01` … `XE-20` through the
`wrappers/swift` facade and writes the frozen report so
`test/runners/report.py diff` can compare languages (XL-01) and operating
systems (XL-02).

The same code is a library (`KylinDriverE2E`) so the iOS sample app
(`samples/sample-ios-test`) runs the corpus in process; the executable target
only adds the command line.

## Layout

- `Sources/KylinDriverE2E/E2ERunner.swift` — corpus, `XE-01` … `XE-20`, report
  writer (deterministic JSON: two-space indent, sorted maps).
- `Sources/kylindriver-e2e/main.swift` — `--self-test` / `--report` /
  `--probe-missing-library`, exit codes 0 / 1 / 2.

Everything is plain Foundation plus CryptoKit (SHA-256) and `URLSession` for the
fixture's control channel. No third-party dependency.

## Modes

```text
--self-test [--report <path>]    run the corpus + XE-01..XE-20, write the report
--probe-missing-library          load the slice, then exit 0 (XE-20 relaunches itself)
```

Exit codes: `0` every case passed, `1` at least one case failed, `2` setup
failure (missing fixture or case list, unloadable library). A `skip` is written
to the report but does not fail the run — the mobile lane cannot spawn a child
process, and `report.py diff` excludes any case a report marks `skip`.

## Environment

| Variable | Meaning |
| --- | --- |
| `KYLINDRIVER_LIBRARY` | packaged slice path (authoritative; read by the wrapper) |
| `KYLINDRIVER_E2E_STUB` | WebDAV base URL from `test/e2e/sample_stub.py --json` |
| `KYLINDRIVER_E2E_CONTROL` | control-channel URL from the same stub |
| `KYLINDRIVER_CASE_LIST` | corpus path, default `test/case_lists/core.json` |
| `KYLINDRIVER_SAMPLE_LANGUAGE` | report language, default `swift` |
| `KYLINDRIVER_PLATFORM` | report platform slug, derived from the host when unset |
| `KYLINDRIVER_CORE_VERSION` | report `core_version`, default `unknown` |
| `KYLINDRIVER_CRED_STORE` | read by the core itself; `memory` keeps credentials off the OS store |

The WebDAV fixture is never embedded: start `test/e2e/sample_stub.py --json` and
pass the two URLs. Credentials are always `alice` / `app-password`.

## Use (desktop)

```bash
python3 test/e2e/sample_stub.py --json          # prints dav_url / control_url
export KYLINDRIVER_E2E_STUB=http://127.0.0.1:PORT/dav/
export KYLINDRIVER_E2E_CONTROL=http://127.0.0.1:PORT
export KYLINDRIVER_CRED_STORE=memory
swift run kylindriver-e2e --self-test --report build/reports/report-darwin-arm64-swift.json
python3 test/runners/report.py diff build/reports/report-darwin-arm64-swift.json \
    build/reports/report-darwin-arm64-java.json
```

If the wrapper cannot find the slice, point `KYLINDRIVER_LIBRARY` at
`target/release/libkylindriver.dylib` (or `build/<os-arch>/<config>/lib/`).

## Case notes

Every case runs a real assertion; nothing is stubbed. Four cases have a smaller
observable surface because the Swift facade intentionally hides raw handles:

- `XE-03` — `providers()` is the chooser rows this build can use, so the
  compiled-in registry count (5) is not readable; the case asserts the required
  `webdav` row and non-empty kind/label/display name.
- `XE-02`, `XE-12`, `XE-18` — a null config, null out-buffer and null handle are
  not expressible through the facade; the cases assert the reachable half
  (data dir created, double free safe, use-after-free typed, traversal/empty
  path typed, client still usable, chooser count stable). The C, Rust and Java
  suites cover the raw-pointer calls.
- `XE-09` — records `skip`: the facade performs the cap-0 probe and the
  exact-capacity read inside every `get()`, but it does not expose raw `kd_get`
  buffers, so the padded and short-buffer branches cannot be observed from
  Swift.
- `XE-20` — runs on macOS by relaunching itself with a hidden
  `KYLINDRIVER_LIBRARY` and requires exit 2 plus the path in the message. On iOS
  it records `skip`: the static XCFramework slice has no dylib path to hide and
  an app cannot spawn a child process.

## iOS

The corpus also runs in `samples/sample-ios-test` (SwiftUI *Run E2E* button or
the CLI entry point). See that README for packaging the static XCFramework,
`simctl --setenv` and the deferred-verification note.

## Notes

- Both this package and `wrappers/swift` declare `.macOS(.v13)`; the iOS floor
  is 16.0 on both sides.
- The status subscription delivers on the core's sync worker; the runner only
  appends to a locked array, and never calls `close()`/`remove()` from it.
