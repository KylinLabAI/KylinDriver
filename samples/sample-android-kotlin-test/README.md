# sample-android-kotlin-test

An Android app that runs the local subset of the shared E2E corpus through the
Kotlin wrapper and writes the same report document as every other language.

It is a consumer of the wrapper: `app/build.gradle` compiles
`wrappers/kotlin/src/main/kotlin` directly and expects the `.so` pair under
`build/kotlin/android/aar/jni`. No binary lives in this folder.

## Build

```sh
# 1. core slice: needs the NDK toolchain exported as cargo's android linker
python3 scripts/build.py build --platform android-arm64 --lang rust --allow-cross

# 2. shim + AAR staging (also writes build/kotlin/android/aar/jni)
KYLINDRIVER_ANDROID_NDK="$ANDROID_NDK_HOME" sh wrappers/kotlin/build.sh

# 3. APK
cd samples/sample-android-kotlin-test
gradle :app:assembleDebug
```

The Android row of `wrappers/kotlin/build.sh` needs a macOS/Linux host with the
Kotlin CLI; see [wrappers/kotlin/README.md](../../wrappers/kotlin/README.md).

## Run and collect the report

```sh
adb install -r app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n io.kylinlab.sampleandroid/.MainActivity
adb exec-out run-as io.kylinlab.sampleandroid \
  cat files/e2e/report-android-arm64-kotlin.json > report-android-arm64-kotlin.json
python3 test/runners/report.py validate report-android-arm64-kotlin.json
python3 test/runners/report.py diff --mode xl04 <abi-reference>.json report-android-arm64-kotlin.json
```

## What runs here

`XE-01` (ABI identity, all 13 error texts), `XE-03` (provider chooser) and
`XE-19` (error-text stability) are pure-process checks and pass on the device.
Everything that needs a loopback WebDAV stub, a vault toggle, a child JVM, or
the raw null-handle calls the Kotlin wrapper does not expose (the second half
of `XE-02`) is recorded as `skip` with the reason; the desktop Java and Kotlin
suites execute those cases. A `skip` is never a claimed pass, so `xl04`
accepts the report as an honest mobile baseline.
