# sampleWinJavaTest

Desktop Java sample for Windows. It runs the shared KylinDriver end-to-end
corpus (`test/case_lists/core.json`: the 11 op cases plus `XE-01`..`XE-20`)
through the JNA wrapper (`wrappers/java`) and writes the frozen report
document, so `test/runners/report.py diff` can compare it with every other
language.

The sample class is only a `main` that forwards to `E2ERunner` from
`samples/e2e/java`; the native library is resolved at runtime, never linked,
which is what makes `XE-20` possible.

## Build

```powershell
gradle -p samples/sample-win-java-test installDist --offline
```

The distribution lands under `build/samples-java/sample-win-java-test/install/`.

## Run

Start the controllable fixture, then run the sample:

```powershell
python test/e2e/sample_stub.py --json   # prints {"dav_url", "control_url"}
$env:KYLINDRIVER_E2E_STUB = "<dav_url>"
$env:KYLINDRIVER_E2E_CONTROL = "<control_url>"
$env:KYLINDRIVER_LIBRARY = "build/windows-x64/release/stage/core/lib/windows/x64/kylindriver.dll"
$env:KYLINDRIVER_CRED_STORE = "memory"
build/samples-java/sample-win-java-test/install/sampleWinJavaTest/bin/sampleWinJavaTest.bat `
  --self-test --report build/reports/report-windows-x64-java.json
```

The runner always runs the full corpus and prints one summary line; `--self-test` is accepted to match the documented sample contract.
