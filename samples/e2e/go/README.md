# Go E2E runner

Shared runner for `samples/sample-{win,mac,linux}-go-test` (the per-platform
samples are thin `main` packages over `e2e.Main`). It drives the golden corpus
(`test/case_lists/core.json`) through the Go binding (`wrappers/go`) against the
shared WebDAV fixture and writes the frozen report (`schema: 1`) that
`test/runners/report.py` diffs across languages (`XL-01` … `XL-04`).

## Contract

```
go run . --self-test [--report <path>] [--platform <os>-<arch>]
```

| Exit | Meaning |
|---|---|
| 0 | every corpus case passed |
| 1 | at least one case failed (the report records which) |
| 2 | setup failed: no `KYLINDRIVER_E2E_STUB`, cgo/library missing, unreadable corpus |

`--report` defaults to `build/reports/report-<platform>-go.json`;
`KYLINDRIVER_REPORT_PATH` and `KYLINDRIVER_PLATFORM` are the environment
fallbacks.

## Requirements

- Go 1.22+ with cgo (the binding links the core at build time, so a C compiler
  is required)
- `build/include/kylindriver.h` and `build/<slug>/<config>/lib/libkylindriver.*`
  from `python3 scripts/build.py build --lang rust`
- `CGO_LDFLAGS=-L<libdir>`; `wrappers/go/test.sh` links the binary with
  `-Wl,-rpath` against a temporary bundle of that lib directory

## Environment

| Variable | Required | Meaning |
|---|---|---|
| `KYLINDRIVER_E2E_STUB` | yes | WebDAV base URL printed by `test/e2e/sample_stub.py` |
| `KYLINDRIVER_CRED_STORE` | no | `memory` keeps fixture credentials out of the OS store |
| `KYLINDRIVER_CORE_VERSION` / `KYLINDRIVER_WRAPPER_VERSION` | no | report host fields |

## Run

```sh
python3 test/e2e/sample_stub.py --json          # keep running; copy dav_url
export KYLINDRIVER_E2E_STUB=<dav_url>
export KYLINDRIVER_CRED_STORE=memory
go run . --self-test --report build/reports/report-linux-x64-go.json
python3 test/runners/report.py validate build/reports/report-linux-x64-go.json
```

Cases reported: the 11 op cases from the corpus plus `XE-01` (ABI identity) and
`XE-19` (error text table). The behavioural `XE-*` cases that need the control
channel, and `XE-20`, are outside this suite; the report makes no claim for them.
