# sample-mac-dart-test

A minimal macOS Flutter app plus a CLI that run the shared Dart E2E corpus.
The app opens one screen with a **Run E2E** button and lists every case with
its status and detail; `bin/e2e.dart` runs the same corpus headlessly and
writes the frozen report.

The runner itself is `samples/e2e/dart` (`package:kylindriver_e2e`) and is
shared with the other four Dart samples. See that README for the case list,
environment variables, report schema, and exit codes.

## What runs

All 11 op cases from `test/case_lists/core.json` and `XE-01` … `XE-20`.

## 1. Build the native core

```bash
python scripts/build.py build --platform darwin-arm64 --lang rust
# or: --platform darwin-x64
```

The staged core slice is
`build/darwin-arm64/release/stage/core/lib/darwin/arm64/libkylindriver.dylib`.
Point `KYLINDRIVER_LIBRARY` at it.

## 2. Start the stub and set the environment

```bash
python test/e2e/sample_stub.py --json
export KYLINDRIVER_E2E_STUB=http://127.0.0.1:PORT/
export KYLINDRIVER_E2E_CONTROL=http://127.0.0.1:PORT
export KYLINDRIVER_CRED_STORE=memory
export KYLINDRIVER_LIBRARY=build/darwin-arm64/release/stage/core/lib/darwin/arm64/libkylindriver.dylib
```

## 3. CLI (CI)

```bash
cd samples/sample-mac-dart-test
flutter pub get
dart run bin/e2e.dart --self-test \
  --report build/reports/report-darwin-arm64-dart.json
```

The default case list is resolved from the current directory and its parents,
so `test/case_lists/core.json` is found from this folder. Override it with
`KYLINDRIVER_CASE_LIST`.

## 4. Flutter UI

```bash
cd samples/sample-mac-dart-test
flutter create .          # once: generates macos/
flutter run -d macos
```

macOS app sandbox: the generated `macos/Runner/DebugProfile.entitlements` and
`macos/Runner/Release.entitlements` need the outgoing-network entitlement, or
every control/stub request is denied:

```xml
<key>com.apple.security.network.client</key>
<true/>
```

For a hardened release build the dylib must be signed and embedded; the E2E
lane uses a debug build with `KYLINDRIVER_LIBRARY` set in the scheme's
environment.

## Verify the report

```bash
python test/runners/report.py validate \
  samples/sample-mac-dart-test/build/reports/report-darwin-arm64-dart.json
python test/runners/report.py diff --mode xl01 <java-report>.json \
  samples/sample-mac-dart-test/build/reports/report-darwin-arm64-dart.json
```
