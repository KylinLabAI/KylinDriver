# sample-ios-rust-test

iOS Rust CLI over the thin `-sys` crate (`wrappers/rust`). It reuses the shared
Rust corpus runner (`samples/e2e/rust`) and links the static slice; the simulator
build runs directly, the device build needs an app container.

## Requirements

- Rust `aarch64-apple-ios` target and, for the simulator, `aarch64-apple-ios-sim`
- Xcode 15+ (`xcrun --sdk iphonesimulator --show-sdk-path`)
- the static slice: `python3 scripts/build.py build --platform ios-arm64 --allow-cross`

## Build

```sh
export SDKROOT=$(xcrun --sdk iphonesimulator --show-sdk-path)
cargo build --release --target aarch64-apple-ios-sim \
  --manifest-path samples/sample-ios-rust-test/Cargo.toml
```

## Run

The simulator binary runs on the host simulator, so the shared WebDAV stub is
reachable at `127.0.0.1`:

```sh
python3 test/e2e/sample_stub.py --json          # copy dav_url
KYLINDRIVER_E2E_STUB=<dav_url> KYLINDRIVER_CRED_STORE=memory \
  target/aarch64-apple-ios-sim/release/sampleIOSRustTest \
  --self-test --report build/reports/report-ios-sim-arm64-rust.json
```

A device build (`--target aarch64-apple-ios`) links the same object but must be
embedded in a signed app bundle; the SwiftUI sample (`sample-ios-test`) is the
supported device lane.

## Status

**DEFERRED VERIFICATION.** `cargo check --target aarch64-apple-ios` passes on the
authoring host (not macOS), but no Xcode simulator is available here, so the
binary has not been linked or executed. The lane is `Exists (partial)` in plan
§2.2 until the scheduled macOS CI row is green.
