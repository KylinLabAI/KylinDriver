# sample-android-dart-test

A minimal Android Flutter app plus a CLI that run the shared Dart E2E corpus.
The app opens one screen with a **Run E2E** button and lists every case with
its status and detail; `bin/e2e.dart` runs the same corpus headlessly and
writes the frozen report.

The runner itself is `samples/e2e/dart` (`package:kylindriver_e2e`) and is
shared with the other four Dart samples. See that README for the case list,
environment variables, report schema, and exit codes.

## What runs

All 11 op cases from `test/case_lists/core.json` and `XE-01` … `XE-20`.
`XE-20` asserts that a process started with a hidden native library exits `2`;
on Android an app cannot spawn a Dart VM child, so the same probe runs in a
fresh isolate and maps the failed load to exit code `2`.

## 1. Build the native core

```bash
python scripts/build.py build --platform android-arm64 --lang rust
```

The staged core slice is
`build/android-arm64/release/stage/core/lib/android/arm64/libkylindriver.so`.
A packaged tree also carries the same slice in the `android-arm64` artifact
under `build/dist/` (`lib/android/arm64/libkylindriver.so` inside the archive).

## 2. Put the shared object in jniLibs

After generating the platform folder (step 4):

```bash
mkdir -p android/app/src/main/jniLibs/arm64-v8a
cp ../../build/android-arm64/release/stage/core/lib/android/arm64/libkylindriver.so \
   android/app/src/main/jniLibs/arm64-v8a/
```

The Android loader resolves `DynamicLibrary.open('libkylindriver.so')` against
`jniLibs/<abi>/`, so no module-location environment variable is needed on device
(the app-owned bundle is used directly). Add the `INTERNET` permission to
`android/app/src/main/AndroidManifest.xml` — the Flutter template only adds it
to the debug/profile manifests:

```xml
<uses-permission android:name="android.permission.INTERNET"/>
```

## 3. Start the stub and make it reachable

```bash
python test/e2e/sample_stub.py --json
# {"dav_url": "http://127.0.0.1:PORT/", "control_url": "http://127.0.0.1:PORT"}
```

The shipped stub binds host loopback only. On an emulator use `10.0.2.2` in
place of `127.0.0.1` (it maps to the host), or proxy both ports to the device:

```bash
adb reverse tcp:DAV_PORT tcp:DAV_PORT
adb reverse tcp:CONTROL_PORT tcp:CONTROL_PORT
```

With `adb reverse`, the loopback URLs returned by the stub work unchanged.

## 4. Run the app

Flutter apps have no process environment on Android, so pass the settings as
compile-time defines:

```bash
cd samples/sample-android-dart-test
flutter create .          # once: generates android/
flutter pub get
flutter run -d emulator-5554 \
  --dart-define=KYLINDRIVER_E2E_STUB=http://10.0.2.2:DAV_PORT/ \
  --dart-define=KYLINDRIVER_E2E_CONTROL=http://10.0.2.2:CONTROL_PORT \
  --dart-define=KYLINDRIVER_CASE_LIST=/absolute/path/to/test/case_lists/core.json \
  --dart-define=KYLINDRIVER_PLATFORM=android-arm64 \
  --dart-define=KYLINDRIVER_CRED_STORE=memory
```

`KYLINDRIVER_CASE_LIST` must be readable from the device; the runner first
tries the corpus path as given and then walks up the current directory. For CI,
`bin/e2e.dart` is the headless entry point on hosts where the Android core
slice can be loaded (for example an x86_64 Linux runner with the matching
`linux-x64` core).
