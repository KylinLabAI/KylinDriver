# sample-win-go-test

Runnable Go consumer of KylinDriver on Windows x64. It links the Go binding
(`wrappers/go`) over the packaged core, runs the shared cross-language corpus and
writes the report that `test/runners/report.py` diffs against the other
languages.

## Requirements

- Go 1.22+ with cgo (a C compiler is required)
- the core: `python scripts/build.py build --lang rust`
- `CGO_LDFLAGS=-L<build\windows-x64\release\lib>` and that directory on `PATH`

## Build and run

```powershell
python test/e2e/sample_stub.py --json             # keep running; copy dav_url
$env:KYLINDRIVER_E2E_STUB = "<dav_url>"
$env:KYLINDRIVER_CRED_STORE = "memory"
$env:CGO_LDFLAGS = "-LC:\Users\kylin\dev\Workspace\KylinDriver\KylinDriver\build\windows-x64\release\lib"
$env:PATH = "C:\Users\kylin\dev\Workspace\KylinDriver\KylinDriver\build\windows-x64\release\lib;$env:PATH"
go run . --self-test --report build/reports/report-windows-x64-go.json
python test/runners/report.py validate build/reports/report-windows-x64-go.json
```

Exit codes: `0` pass, `1` a corpus case failed, `2` setup failed.
