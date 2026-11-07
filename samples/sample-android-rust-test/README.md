# sample-android-rust-test

Android arm64 Rust CLI over the thin `-sys` crate (`wrappers/rust`). It reuses
the shared Rust corpus runner (`samples/e2e/rust`) and runs inside `adb shell`.

## Requirements

- Rust `aarch64-linux-android` target (`rustup target add aarch64-linux-android`)
- Android NDK linker: `CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=<ndk>/toolchains/llvm/prebuilt/<host>/bin/aarch64-linux-android24-clang`
- the cross-built static slice: `python scripts/build.py build --platform android-arm64 --allow-cross`

## Build

```sh
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ANDROID_NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang"
cargo build --release --target aarch64-linux-android \
  --manifest-path samples/sample-android-rust-test/Cargo.toml
```

## Run

```sh
adb push target/aarch64-linux-android/release/sampleAndroidRustTest /data/local/tmp/kd/
adb push build/android-arm64/release/lib/libkylindriver.so /data/local/tmp/kd/
adb shell "cd /data/local/tmp/kd && KYLINDRIVER_E2E_STUB=http://10.0.2.2:8123/ \
  KYLINDRIVER_CRED_STORE=memory ./sampleAndroidRustTest --self-test --report report-android-arm64-rust.json"
adb pull /data/local/tmp/kd/report-android-arm64-rust.json
```

## Status

**DEFERRED VERIFICATION.** `cargo check --target aarch64-linux-android` passes on
the authoring host, but no NDK linker or emulator is installed, so the binary has
not been linked or executed here. The lane is `Exists (partial)` in plan §2.2
until the scheduled CI row is green.
