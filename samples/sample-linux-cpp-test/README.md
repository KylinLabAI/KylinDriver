# sampleLinuxCppTest

Desktop C sample for Linux. It runs the shared KylinDriver end-to-end corpus
(`test/case_lists/core.json`: the 11 op cases plus `XE-01`..`XE-20`) through
the packaged C ABI and writes the frozen report document, so
`test/runners/report.py diff` can compare it with every other language.

## Build

```sh
python scripts/build.py build --platform linux-x64
cmake -S samples/sample-linux-cpp-test -B build/samples/sample-linux-cpp-test
cmake --build build/samples/sample-linux-cpp-test
```

The packaged `libkylindriver.so` is copied next to the executable. To point at
another slice pass an explicit `--library <path>` (the runtime loader treats it
as authoritative and fails hard when it is wrong - see `XE-20`).

## Run

```sh
python test/e2e/sample_stub.py --json   # prints {"dav_url", "control_url"}
KYLINDRIVER_E2E_STUB=<dav_url> \
KYLINDRIVER_E2E_CONTROL=<control_url> \
KYLINDRIVER_PLATFORM=linux-x64 \
KYLINDRIVER_CASE_LIST=test/case_lists/core.json \
build/samples/sample-linux-cpp-test/bin/sampleLinuxCppTest \
  --self-test --report build/reports/report-linux-x64-cpp.json
```

The runner always runs the full corpus and prints one summary line; `--self-test` is accepted to match the documented sample contract.
