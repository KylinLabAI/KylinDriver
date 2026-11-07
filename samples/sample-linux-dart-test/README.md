# sample-linux-dart-test

A minimal Linux Flutter app plus a CLI that run the shared Dart E2E corpus.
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
python scripts/build.py build --platform linux-x64 --lang rust
```

The staged core slice is
`build/linux-x64/release/stage/core/lib/linux/x64/libkylindriver.so`. Point
`KYLINDRIVER_LIBRARY` at it.

## 2. Start the stub and set the environment

```bash
python test/e2e/sample_stub.py --json
export KYLINDRIVER_E2E_STUB=http://127.0.0.1:PORT/
export KYLINDRIVER_E2E_CONTROL=http://127.0.0.1:PORT
export KYLINDRIVER_CRED_STORE=memory
export KYLINDRIVER_LIBRARY=build/linux-x64/release/stage/core/lib/linux/x64/libkylindriver.so
```

## 3. CLI (CI)

```bash
cd samples/sample-linux-dart-test
flutter pub get
dart run bin/e2e.dart --self-test \
  --report build/reports/report-linux-x64-dart.json
```

The default case list is resolved from the current directory and its parents,
so `test/case_lists/core.json` is found from this folder. Override it with
`KYLINDRIVER_CASE_LIST`.

## 4. Flutter UI

Flutter Linux desktop needs `clang`, `cmake`, `ninja-build`, `pkg-config`, and
the GTK 3 development headers, plus `flutter config --enable-linux-desktop`.

```bash
cd samples/sample-linux-dart-test
flutter create .          # once: generates linux/
flutter run -d linux
```

Launch the app with the same environment variables as the CLI so the button can
reach the stub.

## Verify the report

```bash
python test/runners/report.py validate \
  samples/sample-linux-dart-test/build/reports/report-linux-x64-dart.json
python test/runners/report.py diff --mode xl01 <java-report>.json \
  samples/sample-linux-dart-test/build/reports/report-linux-x64-dart.json
```
