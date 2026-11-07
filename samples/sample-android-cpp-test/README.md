# sample-android-cpp-test

Android arm64 NDK CLI proving the raw C lane (`wrappers/cpp`) without a
language wrapper. It compiles the shared C corpus runner
(`samples/e2e/c/kylindriver_e2e.c`) against the generated header and links the
core slice, then runs the corpus inside `adb shell`.

## Requirements

- Android NDK (28.2.13676358 on the CI agents), CMake ≥ 3.16
- the cross-built slice: `python scripts/build.py build --platform android-arm64 --allow-cross`
- an arm64 emulator or device

## Build

```sh
cmake -S samples/sample-android-cpp-test -B build/android-cpp-sample \
  -DCMAKE_TOOLCHAIN_FILE="$ANDROID_NDK/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-24
cmake --build build/android-cpp-sample
```

## Run

Push the executable and `libkylindriver.so` into the same directory (the loader
searches the executable directory), start `test/e2e/sample_stub.py` on the host
and use the emulator host alias `10.0.2.2`:

```sh
adb push build/android-cpp-sample/bin/sampleAndroidCppTest /data/local/tmp/kd/
adb push build/android-arm64/release/lib/libkylindriver.so /data/local/tmp/kd/
adb shell "cd /data/local/tmp/kd && KYLINDRIVER_E2E_STUB=http://10.0.2.2:8123/ \
  KYLINDRIVER_CRED_STORE=memory ./sampleAndroidCppTest --self-test --report report-android-arm64-cpp.json"
adb pull /data/local/tmp/kd/report-android-arm64-cpp.json
```

## Status

**DEFERRED VERIFICATION.** No Android NDK/emulator exists on the authoring host;
the project is delivered and the CI row is scheduled, but the binary has not been
executed here. The lane is `Exists (partial)` in plan §2.2 until that run is
green.
