# iOS sample — KylinDriver E2E

A single SwiftUI screen over the shared Swift corpus runner: **Run E2E**
executes the 11 op cases and `XE-01` … `XE-20` against the loopback WebDAV
fixture, off the main thread, and lists every case id / status / detail. The
same package also builds a command-line entry point for a host that can run
SwiftPM directly.

## Contents

- `Package.swift` — `SampleIOSTestKit` (library, the screen) and
  `sample-ios-test` (executable). Depends on `../../wrappers/swift` and
  `../../e2e/swift`; both dependencies are named explicitly because SwiftPM
  derives a path dependency's identity from the directory name and both are
  directories called `swift`.
- `Sources/SampleIOSTestKit/KylinDriverApp.swift` — the app scene.
- `Sources/SampleIOSTestKit/ContentView.swift` — the button, the summary and
  the case list; the runner never touches the main thread.
- `Sources/sample-ios-test/main.swift` — `--self-test` / `--report`, delegating
  to `KylinDriverE2E`.
- `project.yml` — XcodeGen spec: bundle id `io.kylinlab.sampleiostest`,
  deployment target 16.0, links the static `KylinDriver.xcframework` from this
  folder (`embed: false`).

## Package the XCFramework (macOS host)

```bash
python3 scripts/build.py package --platform ios-arm64 --allow-cross
# bundle: build/ios-arm64/release/pkg/KylinDriver.xcframework
# asset:  build/dist/kylindriver-<version>-ios-arm64-xcframework.tar.gz
cp -R build/ios-arm64/release/pkg/KylinDriver.xcframework samples/sample-ios-test/
```

`--allow-cross` is only needed when the matrix gate refuses a target that is not
host-native. From the packaged tarball instead of the build tree:

```bash
tar -xzf build/dist/kylindriver-*-ios-arm64-xcframework.tar.gz \
    -C samples/sample-ios-test
```

The slice is **static**. The app links it and never embeds it, and there is no
downloaded dylib: iOS has no loadable-image lane, so the wrapper resolves the
entry points from `dlsym(RTLD_DEFAULT)` (see `AbiTable.loadStatic()`).

## Open and run the app

```bash
cd samples/sample-ios-test
xcodegen generate
open sample-ios-test.xcodeproj
```

Pick an iOS 16+ simulator, Run, then press **Run E2E**.

The runner reads its fixture from the process environment, so launch the app
through `simctl` with the URLs printed by the stub:

```bash
python3 test/e2e/sample_stub.py --json        # prints dav_url / control_url
xcrun simctl launch \
  --setenv KYLINDRIVER_E2E_STUB=http://127.0.0.1:PORT/dav/ \
  --setenv KYLINDRIVER_E2E_CONTROL=http://127.0.0.1:PORT \
  --setenv KYLINDRIVER_CRED_STORE=memory \
  booted io.kylinlab.sampleiostest
```

The simulator shares the host loopback. On a physical device start the stub
with `--dav-host 0.0.0.0` and use the host's LAN address.

If the variables are missing the screen shows `setup failed: …` instead of
running; nothing is silently skipped.

The report is written to the app's Documents directory:

```bash
xcrun simctl get_app_container booted io.kylinlab.sampleiostest data
# <container>/Documents/report-ios-arm64-swift.json
python3 test/runners/report.py diff <report> build/reports/report-darwin-arm64-java.json
```

## Command-line runner

```bash
export KYLINDRIVER_E2E_STUB=http://127.0.0.1:PORT/dav/
export KYLINDRIVER_E2E_CONTROL=http://127.0.0.1:PORT
export KYLINDRIVER_CRED_STORE=memory
swift run sample-ios-test --self-test --report /tmp/report-sample-ios-swift.json
```

Environment variables are the shared runner's (`KYLINDRIVER_E2E_STUB`,
`KYLINDRIVER_E2E_CONTROL`, `KYLINDRIVER_CASE_LIST`,
`KYLINDRIVER_SAMPLE_LANGUAGE`, `KYLINDRIVER_PLATFORM`,
`KYLINDRIVER_CORE_VERSION`, `KYLINDRIVER_CRED_STORE`). No module-location
environment variable is used. Without
`KYLINDRIVER_CASE_LIST` the runner uses `test/case_lists/core.json` from the
current directory, then the checkout it was compiled from.

## Case notes

- `XE-20` (missing library) cannot run on iOS: the slice is linked into the app
  binary (there is no dylib path to hide) and an app cannot spawn a child
  process. It is reported as `skip`; the desktop Swift, C, Rust and Java suites
  cover it.
- `XE-09` is `skip` everywhere: the facade performs the cap-0 probe and the
  exact-capacity read inside every `get()`, but it does not expose raw `kd_get`
  buffers, so the padded/short-buffer branches are not observable from Swift.
- A `skip` is excluded by `report.py diff`, so neither gap weakens XL-01.

## Deferred verification

This sample was written on a Windows host with no Swift or Xcode toolchain, so
it has **not been compiled or run**. To verify on macOS:

1. `python3 scripts/build.py package --platform ios-arm64 --allow-cross`, then
   copy `build/ios-arm64/release/pkg/KylinDriver.xcframework` next to
   `project.yml`.
2. `swift build` inside `samples/e2e/swift` (the desktop runner).
3. `xcodegen generate` here, then build the app for a simulator:
   `xcodebuild -scheme sample-ios-test -sdk iphonesimulator -destination
   'platform=iOS Simulator,name=iPhone 15'`.
4. Run it on an iOS 16 simulator with the `simctl --setenv` above, press
   **Run E2E**, and diff the Documents report against the Java report.

All three Apple packages declare `.macOS(.v13)` and iOS 16, so no platform-floor
mismatch is expected. `project.yml` keeps the whole static archive with
`-Wl,-all_load`; without it the linker drops every `kd_*` member, because the
wrapper only reaches them through `dlsym(RTLD_DEFAULT)`.
