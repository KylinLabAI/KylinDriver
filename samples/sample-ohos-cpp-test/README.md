# sample-ohos-cpp-test

OHOS arm64 native CLI proving the raw C lane (`wrappers/cpp`) through the OHOS
NDK. It compiles the shared C corpus runner (`samples/e2e/c/kylindriver_e2e.c`)
against the generated header and links the core slice, then runs the corpus via
`hdc shell`.

## Requirements

- OHOS NDK / DevEco SDK (Windows-only on this fleet), CMake ≥ 3.16
- the cross-built slice: `python scripts/build.py build --platform ohos-arm64 --allow-cross`
- an OHOS emulator or device

## Build

```powershell
cmake -S samples/sample-ohos-cpp-test -B build/ohos-cpp-sample `
  -DCMAKE_TOOLCHAIN_FILE="$env:OHOS_NDK\build\cmake\ohos.toolchain.cmake" `
  -DOHOS_ARCH=arm64
cmake --build build/ohos-cpp-sample
```

## Run

```powershell
hdc file send build\ohos-cpp-sample\bin\sampleOhosCppTest /data/local/tmp/kd/
hdc file send build\ohos-arm64\release\lib\libkylindriver.so /data/local/tmp/kd/
hdc shell "cd /data/local/tmp/kd && KYLINDRIVER_E2E_STUB=http://10.0.2.2:8123/ KYLINDRIVER_CRED_STORE=memory ./sampleOhosCppTest --self-test --report report-ohos-arm64-cpp.json"
hdc file recv /data/local/tmp/kd/report-ohos-arm64-cpp.json
```

`KYLINDRIVER_CRED_STORE=memory` keeps the self-test hermetic. Without it the
core persists credentials through HUKS (`core/local/src/cred/huks.rs`); that
path needs a device keystore and an app identity, which this `hdc shell` run
does not provide.

## Status

**DEFERRED VERIFICATION.** No OHOS NDK/emulator exists on the authoring host;
the project is delivered and the CI row is scheduled, but the binary has not been
executed here. The lane is `Exists (partial)` in plan §2.2 until that run is
green.
