# Shared Rust desktop E2E runner

`kylindriver-e2e` is the Rust twin of `samples/e2e/c/kylindriver_e2e.c` and
`test/e2e/e2e_report.py`. It executes the shared corpus
(`test/case_lists/core.json`, 11 op cases) plus `XE-01` … `XE-20` against the
packaged slice and writes the frozen report so `test/runners/report.py diff`
can compare languages (XL-01) and operating systems (XL-02).

Standard library only. The crate owns:

- runtime `LoadLibraryA` / `dlopen` binding (24 core symbols),
- the serialized corpus / `kd_list` JSON scanner,
- base64 + SHA-256 (bit-length padding),
- the loopback HTTP client for the fixture's control channel,
- the report writer and the two sample modes.

## Modes

```text
--self-test [--report <path>]    run the corpus + XE-01..XE-20, write the report
--probe-missing-library          load the slice, then exit 0 (XE-20 relaunches itself)
--help
```

## Environment

| Variable | Meaning |
| --- | --- |
| `KYLINDRIVER_E2E_STUB` | WebDAV base URL from `test/e2e/sample_stub.py` |
| `KYLINDRIVER_E2E_CONTROL` | control-channel URL from the same stub |
| `KYLINDRIVER_CASE_LIST` | corpus path, default `test/case_lists/core.json` |
| `KYLINDRIVER_REPORT_PATH` | report path when `--report` is omitted |
| `KYLINDRIVER_PLATFORM` | report platform slug, derived from the target when unset |
| `KYLINDRIVER_SAMPLE_LANGUAGE` | report language, default `rust` |

The packaged slice is passed as an explicit `--library <path>`; no module-location
environment variable is read.

The WebDAV fixture is never embedded: start `test/e2e/sample_stub.py --json` and
pass the two URLs. Credentials are always `alice` / `app-password`.

## Use

The three sample crates depend on this crate by path and only forward
`main_entry`; see `samples/sample-win-rust-test`.
