# Java end-to-end runner (shared by the desktop Java samples)

`E2ERunner.java` is the Java implementation of the frozen corpus: the 11 op
cases from `test/case_lists/core.json` plus `XE-01` … `XE-20`, written as the
same report document the Python, C and Rust runners write.

It is deliberately dependency-free beyond the JDK and the JNA wrapper
(`wrappers/java`): SHA-256, base64, a minimal JSON reader/writer, the loopback
HTTP control client and the report writer are local so the sample runs on a
bare desktop JDK.

## Modes

```text
--self-test                 accepted for the sample contract (the corpus always runs)
--report <path>             write the report here (default build/reports/report-<platform>-<language>.json)
--probe-missing-library     XE-20's child: exit 2 when the explicit --library <path> is unusable
```

The runner resolves the core through JNA `Native.load` from a code-source
relative bundle path, and reads `KYLINDRIVER_E2E_STUB`,
`KYLINDRIVER_E2E_CONTROL`, `KYLINDRIVER_CASE_LIST`, `KYLINDRIVER_PLATFORM`,
`KYLINDRIVER_SAMPLE_LANGUAGE` and `KYLINDRIVER_REPORT_PATH`-style paths through
`--report`. Set `KYLINDRIVER_CRED_STORE=memory` before running: the core owns
that variable, so the sample cannot default it.

Exit codes follow the sample contract: `0` all pass, `1` a case failed, `2` setup
failed. The summary line is `sample java: <N> cases, <F> failed -> <path>`.
