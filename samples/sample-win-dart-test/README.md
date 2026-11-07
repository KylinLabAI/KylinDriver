# sample-win-dart-test

A minimal Windows Flutter app plus a CLI that run the shared Dart E2E corpus.
The app opens one screen with a **Run E2E** button and lists every case with
its status and detail; `bin/e2e.dart` runs the same corpus headlessly and
writes the frozen report.

The runner itself is `samples/e2e/dart` (`package:kylindriver_e2e`) and is
shared with the macOS, Linux, Android, and iOS samples, so this folder only
adds the app shell and the Windows packaging notes.

## What runs

All 11 op cases from `test/case_lists/core.json` and `XE-01` … `XE-20`. See
`samples/e2e/dart/README.md` for the case list, environment variables, report
schema, and exit codes.

## 1. Build the native core

```bash
python scripts/build.py build --platform windows-x64 --lang rust
```

The staged core slice is
`build/windows-x64/release/stage/core/lib/windows/x64/kylindriver.dll`.
Point `KYLINDRIVER_LIBRARY` at it, or copy it next to the runner executable
(`DynamicLibrary.open('kylindriver.dll')` searches the executable's folder).

## 2. Start the stub and set the environment

```bash
python test/e2e/sample_stub.py --json
# {"dav_url": "http://127.0.0.1:PORT/", "control_url": "http://127.0.0.1:PORT"}

export KYLINDRIVER_E2E_STUB=http://127.0.0.1:PORT/
export KYLINDRIVER_E2E_CONTROL=http://127.0.0.1:PORT
export KYLINDRIVER_CRED_STORE=memory
export KYLINDRIVER_LIBRARY=build/windows-x64/release/stage/core/lib/windows/x64/kylindriver.dll
```

`KYLINDRIVER_CRED_STORE=memory` keeps the fixture's throwaway credentials out
of the Windows credential store.

## 3. CLI (CI)

Use the Dart SDK bundled with Flutter: the dependency graph includes the
Flutter-based `package:kylindriver`.

```bash
cd samples/sample-win-dart-test
flutter pub get
dart run bin/e2e.dart --self-test \
  --report build/reports/report-windows-x64-dart.json
```

The default case list is `test/case_lists/core.json`, resolved from the current
directory and then its parents, so it is found from this folder too. Override
it with `KYLINDRIVER_CASE_LIST` when needed.

## 4. Flutter UI

```bash
cd samples/sample-win-dart-test
flutter create .          # once: generates windows/
flutter run -d windows
```

`flutter create .` only adds the missing platform folder; it does not overwrite
`lib/main.dart`, `bin/e2e.dart`, or this README. Launch the app with the same
environment variables as the CLI so the button can reach the stub.

## Verify the report

```bash
python test/runners/report.py validate \
  samples/sample-win-dart-test/build/reports/report-windows-x64-dart.json
python test/runners/report.py diff --mode xl01 \
  <java-report>.json \
  samples/sample-win-dart-test/build/reports/report-windows-x64-dart.json
```
