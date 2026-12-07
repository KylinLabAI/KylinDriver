# sample-win-python-test

Runnable Python consumer of KylinDriver on Windows x64. It links the Python
binding (`wrappers/python`) over the packaged core and runs the shared
cross-language corpus, writing the report that `test/runners/report.py` diffs
against the other languages.

## Requirements

- Python 3.10+
- the core built for this host: `python scripts/build.py build --lang rust`

## Build

Nothing to compile: the binding loads `build/windows-x64/<config>/lib/kylindriver.dll`
from the app-owned bundle. Pass an explicit call-site library path to use another
slice.

## Run

```powershell
python test/e2e/sample_stub.py --json            # keep running; copy dav_url
$env:KYLINDRIVER_E2E_STUB = "<dav_url>"
$env:KYLINDRIVER_CRED_STORE = "memory"
python main.py --self-test --report build/reports/report-windows-x64-python.json
python test/runners/report.py validate build/reports/report-windows-x64-python.json
```

Exit codes: `0` pass, `1` a corpus case failed, `2` setup failed.
