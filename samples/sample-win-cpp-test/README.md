# sampleWinCppTest

Desktop C sample for Windows. It runs the shared KylinDriver end-to-end
corpus (`test/case_lists/core.json`: the 11 op cases plus `XE-01`..`XE-20`)
through the packaged C ABI and writes the frozen report document, so
`test/runners/report.py diff` can compare it with every other language.

## Build

```powershell
python scripts/build.py build --platform windows-x64
cmake -S samples/sample-win-cpp-test -B build/samples/sample-win-cpp-test `
  -G "Visual Studio 17 2022" -A x64
cmake --build build/samples/sample-win-cpp-test --config Release
```

The packaged `kylindriver.dll` is copied next to the executable. To point at
another slice pass an explicit `--library <path>` (the runtime loader treats it
as authoritative and fails hard when it is wrong - see `XE-20`).

## Run

Start the controllable fixture, then run the sample:

```powershell
python test/e2e/sample_stub.py --json   # prints {"dav_url", "control_url"}
$env:KYLINDRIVER_E2E_STUB = "<dav_url>"
$env:KYLINDRIVER_E2E_CONTROL = "<control_url>"
$env:KYLINDRIVER_PLATFORM = "windows-x64"
$env:KYLINDRIVER_CASE_LIST = "test/case_lists/core.json"
build/samples/sample-win-cpp-test/bin/Release/sampleWinCppTest.exe `
  --self-test --report build/reports/report-windows-x64-cpp.json
```

The runner always runs the full corpus and prints one summary line; `--self-test` is accepted to match the documented sample contract.

## Coverage

The runner is `samples/e2e/c/kylindriver_e2e.c`, shared by the three C
samples. It exercises storage, listings, typed errors, offline queueing,
status callbacks, the vault, two-client convergence and the missing-library
contract. Everything else (UI, packaging) is out of scope for the sample.
