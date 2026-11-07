# Python E2E runner

Shared runner for `samples/sample-{win,mac,linux}-python-test`. It drives the
golden corpus (`test/case_lists/core.json`) through the Python binding
(`wrappers/python`) against the shared WebDAV fixture and writes the frozen
report (`schema: 1`) that `test/runners/report.py` diffs across languages
(`XL-01` … `XL-04`).

This is a consumer of the same packaged core every other sample uses: the runner
sets no policy, it only observes the C ABI through the binding.

## Contract

```
kylindriver_e2e.py --self-test [--report <path>] [--platform <os>-<arch>]
```

| Exit | Meaning |
|---|---|
| 0 | every corpus case passed |
| 1 | at least one case failed (the report records which) |
| 2 | setup failed: no `KYLINDRIVER_E2E_STUB`, missing library, unreadable corpus |

`--self-test` is accepted for parity with the native samples; running the corpus
is the self-test. `--report` defaults to
`build/reports/report-<platform>-python.json`; `KYLINDRIVER_REPORT_PATH` is the
environment fallback, `KYLINDRIVER_PLATFORM` overrides the slug.

## Environment

| Variable | Required | Meaning |
|---|---|---|
| `KYLINDRIVER_E2E_STUB` | yes | WebDAV base URL printed by `test/e2e/sample_stub.py` |
| `KYLINDRIVER_LIBRARY` | no | explicit path to the core library (defaults to the local build) |
| `KYLINDRIVER_CRED_STORE` | no | set to `memory` to keep fixture credentials out of the OS store |
| `KYLINDRIVER_CORE_VERSION` / `KYLINDRIVER_WRAPPER_VERSION` | no | report host fields |

## Run

```sh
python test/e2e/sample_stub.py --json          # keep it running, copy dav_url
export KYLINDRIVER_E2E_STUB=<dav_url>
export KYLINDRIVER_CRED_STORE=memory
python samples/e2e/python/kylindriver_e2e.py --self-test \
  --report build/reports/report-linux-x64-python.json
python test/runners/report.py validate build/reports/report-linux-x64-python.json
```

Cases reported: the 11 op cases from the corpus plus `XE-01` (ABI identity) and
`XE-19` (error text table). The behavioural `XE-*` cases that need the control
channel, and `XE-20`, stay out of this suite; the report records no claim for
them.
