# Node E2E runner

Shared runner for `samples/sample-{win,mac,linux}-node-test` (the per-platform
samples are one-line launchers over this file). It drives the golden corpus
(`test/case_lists/core.json`) through the Node binding (`wrappers/node`) against
the shared WebDAV fixture and writes the frozen report (`schema: 1`) that
`test/runners/report.py` diffs across languages (`XL-01` … `XL-04`).

## Contract

```
node runner.js --self-test [--report <path>] [--platform <os>-<arch>]
```

| Exit | Meaning |
|---|---|
| 0 | every corpus case passed |
| 1 | at least one case failed (the report records which) |
| 2 | setup failed: no `KYLINDRIVER_E2E_STUB`, addon/library missing, unreadable corpus |

`--report` defaults to `build/reports/report-<platform>-node.json`;
`KYLINDRIVER_REPORT_PATH` and `KYLINDRIVER_PLATFORM` are the environment
fallbacks.

## Requirements

- Node 20+
- the N-API addon: `sh wrappers/node/build.sh` (needs a C compiler and the Node
  headers; the shim is plain C, no node-gyp and no network)
- the core library resolved by `wrappers/node/lib/native.js`; set
  `KYLINDRIVER_LIBRARY` to point at a packaged slice

## Environment

| Variable | Required | Meaning |
|---|---|---|
| `KYLINDRIVER_E2E_STUB` | yes | WebDAV base URL printed by `test/e2e/sample_stub.py` |
| `KYLINDRIVER_LIBRARY` | no | explicit path to the core library |
| `KYLINDRIVER_NAPI_ADDON` | no | explicit path to `kylindriver_napi.node` |
| `KYLINDRIVER_CRED_STORE` | no | `memory` keeps fixture credentials out of the OS store |

## Run

```sh
python3 test/e2e/sample_stub.py --json          # keep running; copy dav_url
export KYLINDRIVER_E2E_STUB=<dav_url>
export KYLINDRIVER_CRED_STORE=memory
sh wrappers/node/build.sh
node samples/e2e/node/runner.js --self-test \
  --report build/reports/report-linux-x64-node.json
python3 test/runners/report.py validate build/reports/report-linux-x64-node.json
```

Cases reported: the 11 op cases from the corpus plus `XE-01` (ABI identity) and
`XE-19` (error text table). The behavioural `XE-*` cases that need the control
channel, and `XE-20`, are outside this suite; the report makes no claim for them.
