# sample-ohos-rust-test

OHOS arm64 Rust CLI over the thin `-sys` crate (`wrappers/rust`). It reuses the
shared Rust corpus runner (`samples/e2e/rust`) and runs through `hdc shell`.

## Requirements

- Rust `aarch64-unknown-linux-ohos` target
- OHOS NDK linker from the DevEco SDK, set through
  `CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER`
- the cross-built slice: `python scripts/build.py build --platform ohos-arm64 --allow-cross`
- an OHOS emulator or device

## Build

```powershell
$env:CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER = "$env:OHOS_NDK\llvm\bin\clang.exe"
cargo build --release --target aarch64-unknown-linux-ohos `
  --manifest-path samples/sample-ohos-rust-test/Cargo.toml
```

## Run

```powershell
hdc file send target\aarch64-unknown-linux-ohos\release\sampleOhosRustTest /data/local/tmp/kd/
hdc file send build\ohos-arm64\release\lib\libkylindriver.so /data/local/tmp/kd/
hdc shell "cd /data/local/tmp/kd && KYLINDRIVER_E2E_STUB=http://10.0.2.2:8123/ KYLINDRIVER_CRED_STORE=memory ./sampleOhosRustTest --self-test --report report-ohos-arm64-rust.json"
hdc file recv /data/local/tmp/kd/report-ohos-arm64-rust.json
```

## Status

**DEFERRED VERIFICATION.** `cargo check --target aarch64-unknown-linux-ohos`
passes on the authoring host, but no OHOS linker or emulator is installed, so the
binary has not been linked or executed. The lane is `Exists (partial)` in plan
§2.2 until the scheduled CI row is green.
