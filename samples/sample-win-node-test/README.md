# sample-win-node-test

Runnable Node consumer of KylinDriver on Windows x64. It loads the Node binding
(`wrappers/node`), runs the shared cross-language corpus and writes the report
that `test/runners/report.py` diffs against the other languages.

## Requirements

- Node 20+
- a C compiler plus the Node headers (the addon is plain C; see
  `wrappers/node/build.sh`)
- the core: `python scripts/build.py build --lang rust`

## Build

```powershell
sh wrappers/node/build.sh
```

The addon lands in `build/node/kylindriver_napi.node`; it resolves
`kylindriver.dll` at run time from the app-owned bundle, or from an explicit
call-site library path passed to the loader.

## Run

```powershell
python test/e2e/sample_stub.py --json             # keep running; copy dav_url
$env:KYLINDRIVER_E2E_STUB = "<dav_url>"
$env:KYLINDRIVER_CRED_STORE = "memory"
node index.js --self-test --report build/reports/report-windows-x64-node.json
python test/runners/report.py validate build/reports/report-windows-x64-node.json
```

Exit codes: `0` pass, `1` a corpus case failed, `2` setup failed.
