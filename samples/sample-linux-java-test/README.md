# sampleLinuxJavaTest

Desktop Java sample for Linux. It runs the shared KylinDriver end-to-end
corpus (`test/case_lists/core.json`: the 11 op cases plus `XE-01`..`XE-20`)
through the JNA wrapper (`wrappers/java`) and writes the frozen report
document, so `test/runners/report.py diff` can compare it with every other
language.

The sample class is only a `main` that forwards to `E2ERunner` from
`samples/e2e/java`; the native library is resolved at runtime, never linked,
which is what makes `XE-20` possible.

## Build

```sh
gradle -p samples/sample-linux-java-test installDist --offline
```

The distribution lands under `build/samples-java/sample-linux-java-test/install/`.

## Run

Start the controllable fixture, then run the sample:

```sh
python3 test/e2e/sample_stub.py --json   # prints {"dav_url", "control_url"}
export KYLINDRIVER_E2E_STUB="<dav_url>"
export KYLINDRIVER_E2E_CONTROL="<control_url>"
export KYLINDRIVER_LIBRARY="build/linux-x64/release/stage/core/lib/linux/x64/libkylindriver.so"
export KYLINDRIVER_CRED_STORE="memory"
build/samples-java/sample-linux-java-test/install/sampleLinuxJavaTest/bin/sampleLinuxJavaTest \
  --self-test --report build/reports/report-linux-x64-java.json
```

The runner always runs the full corpus and prints one summary line; `--self-test` is accepted to match the documented sample contract.
