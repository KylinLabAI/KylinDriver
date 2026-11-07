# sampleMacRustTest

Desktop Rust sample for macOS. It runs the shared KylinDriver end-to-end
corpus (`test/case_lists/core.json`: the 11 op cases plus `XE-01`..`XE-20`)
through the packaged C ABI and writes the frozen report document, so
`test/runners/report.py diff` can compare it with every other language and
operating system.

The sample crate itself is only a `main` that forwards to `main_entry` from
`samples/e2e/rust`; the C ABI declarations come from `wrappers/rust`
(`kylindriver-sys`). The slice is resolved at runtime with `dlopen`, never
linked, which is what makes `XE-20` possible.

## Build

```bash
cargo build --release
```

Run from this directory: the crate's `.cargo/config.toml` places the target
directory under `build/samples-rust/sample-mac-rust-test`, keeping `build/`
the single artifact root.

## Run

Start the controllable fixture, then run the sample:

```bash
python3 test/e2e/sample_stub.py --json   # prints {"dav_url", "control_url"}
export KYLINDRIVER_E2E_STUB="<dav_url>"
export KYLINDRIVER_E2E_CONTROL="<control_url>"
export KYLINDRIVER_LIBRARY="build/darwin-arm64/release/lib/libkylindriver.dylib"
export KYLINDRIVER_CASE_LIST="test/case_lists/core.json"
build/samples-rust/sample-mac-rust-test/release/sampleMacRustTest \
  --self-test --report build/reports/report-darwin-arm64-rust.json
```

The runner always runs the full corpus and prints one summary line; `--self-test` is accepted to match the documented sample contract.

## Coverage

The runner is `samples/e2e/rust` (standard library only), shared by the three
Rust samples. It exercises storage, listings, typed errors, offline queueing,
status callbacks, the vault, two-client convergence and the missing-library
contract. Everything else (UI, packaging) is out of scope for the sample.
