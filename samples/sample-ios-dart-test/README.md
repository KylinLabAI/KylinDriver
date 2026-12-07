# sample-ios-dart-test

A minimal iOS Flutter app plus a CLI that run the shared Dart E2E corpus. The
app opens one screen with a **Run E2E** button and lists every case with its
status and detail; `bin/e2e.dart` runs the same corpus headlessly and writes
the frozen report.

The runner itself is `samples/e2e/dart` (`package:kylindriver_e2e`) and is
shared with the other four Dart samples. See that README for the case list,
environment variables, report schema, and exit codes.

## What runs

All 11 op cases from `test/case_lists/core.json` and `XE-01` … `XE-20`.
`XE-20` asserts that a process started with a hidden native library exits `2`;
iOS forbids spawning a Dart VM child, so the same probe runs in a fresh isolate
and maps the failed load to exit code `2`.

## 1. Build the XCFramework

On macOS with Xcode:

```bash
python scripts/build.py build --platform ios-arm64 --lang rust
```

Output: `build/ios-arm64/release/pkg/KylinDriver.xcframework`.

## 2. Link the XCFramework

Generate the platform folder first, then open the workspace:

```bash
cd samples/sample-ios-dart-test
flutter create .          # once: generates ios/
open ios/Runner.xcworkspace
```

In **Runner → Build Phases → Link Binary With Libraries**, add
`build/ios-arm64/release/pkg/KylinDriver.xcframework` (or drag it onto the
Runner target). Set **Embed** to **Do Not Embed**: it is a static framework and
its slice is linked into the Runner binary.

Then set **Runner → Build Settings → Other Linker Flags** (`OTHER_LDFLAGS`) to
`$(inherited) -Wl,-all_load`. Every `kd_*` call goes through
`dlsym(RTLD_DEFAULT)`, so nothing references the archive members at link time and
without `-all_load` the linker drops all of them (the app then fails with
"missing kd_client_new"). Each build setting can live in `ios/Runner.xcconfig`
for a reproducible checkout.

No dylib is loaded at runtime. `package:kylindriver` opens
`DynamicLibrary.process()` on iOS, so no module-location environment variable is
read and there is no `.so`/`.dylib` to copy into the bundle. `XE-20` still hides a
library path, but the probe asks for a non-existent dylib explicitly and
observes the loader failure.

## 3. Start the stub and run

The simulator shares the host's loopback, so the stub's URLs work as printed:

```bash
python test/e2e/sample_stub.py --json
cd samples/sample-ios-dart-test
flutter pub get
flutter run -d "iPhone 16" \
  --dart-define=KYLINDRIVER_E2E_STUB=http://127.0.0.1:DAV_PORT/ \
  --dart-define=KYLINDRIVER_E2E_CONTROL=http://127.0.0.1:CONTROL_PORT \
  --dart-define=KYLINDRIVER_CASE_LIST=/absolute/path/to/test/case_lists/core.json \
  --dart-define=KYLINDRIVER_PLATFORM=ios-arm64
```

`--dart-define` only reaches the Dart runner. The native core reads the real
process environment, so keep fixture credentials out of the OS keychain by
launching the built app with
`xcrun simctl launch --setenv KYLINDRIVER_CRED_STORE=memory <device> io.kylinlab.sampleiosdart`
(a `--dart-define` of the same name cannot reach the Rust core).

A physical device cannot reach the host's loopback; point both defines at a
DAV/control pair reachable from the device (the shipped stub itself only binds
`127.0.0.1`).

`bin/e2e.dart` is the headless entry point for CI hosts where the iOS core can
be loaded via an explicit call-site library path (for example a macOS runner
built for `darwin-arm64`); the on-device screen is the CI signal on simulators.
