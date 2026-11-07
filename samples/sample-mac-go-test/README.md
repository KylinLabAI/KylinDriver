# sample-mac-go-test

Runnable Go consumer of KylinDriver on macOS. It links the Go binding
(`wrappers/go`) over the packaged core, runs the shared cross-language corpus and
writes the report that `test/runners/report.py` diffs against the other
languages.

## Requirements

- Go 1.22+ with cgo (a C compiler is required)
- the core: `python3 scripts/build.py build --lang rust`
- `CGO_LDFLAGS=-L<build/darwin-<arch>/release/lib>` and `DYLD_LIBRARY_PATH`
  pointing at that directory

## Build and run

```sh
python3 test/e2e/sample_stub.py --json           # keep running; copy dav_url
export KYLINDRIVER_E2E_STUB=<dav_url>
export KYLINDRIVER_CRED_STORE=memory
export CGO_LDFLAGS="-L$PWD/build/darwin-arm64/release/lib"
export DYLD_LIBRARY_PATH="$PWD/build/darwin-arm64/release/lib"
go run . --self-test --report build/reports/report-darwin-arm64-go.json
python3 test/runners/report.py validate build/reports/report-darwin-arm64-go.json
```

Exit codes: `0` pass, `1` a corpus case failed, `2` setup failed.
