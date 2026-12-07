# sampleMacCppTest

Desktop C sample for macOS. It runs the shared KylinDriver end-to-end corpus
(`test/case_lists/core.json`: the 11 op cases plus `XE-01`..`XE-20`) through
the packaged C ABI and writes the frozen report document, so
`test/runners/report.py diff` can compare it with every other language.

## Build

```sh
python scripts/build.py build --platform darwin-arm64
cmake -S samples/sample-mac-cpp-test -B build/samples/sample-mac-cpp-test
cmake --build build/samples/sample-mac-cpp-test
```

The packaged `libkylindriver.dylib` is copied next to the executable. To point
at another slice pass an explicit `--library <path>` (the runtime loader treats
it as authoritative and fails hard when it is wrong - see `XE-20`).

## Run

```sh
python test/e2e/sample_stub.py --json   # prints {"dav_url", "control_url"}
KYLINDRIVER_E2E_STUB=<dav_url> \
KYLINDRIVER_E2E_CONTROL=<control_url> \
KYLINDRIVER_PLATFORM=darwin-arm64 \
KYLINDRIVER_CASE_LIST=test/case_lists/core.json \
build/samples/sample-mac-cpp-test/bin/sampleMacCppTest \
  --self-test --report build/reports/report-darwin-arm64-cpp.json
```

The runner always runs the full corpus and prints one summary line; `--self-test` is accepted to match the documented sample contract.
