# test/e2e — QA end-to-end suite (Stage J)

The QA-owned E2E suite. Cases come **only** from
`draft/KylinDriver/docs/engineering/ta_plan.md` (the Stage E deliverable); this
folder never invents cases and never re-runs unit/integration tests (those
belong to Stage I).

## Run it

Always through the unified entry point, always against the **packaged**
artifact (ta_plan.md: never a locally rebuilt build-tree binary):

```bash
python scripts/build.py package   # emits build/<os-arch>/ + the header
python scripts/build.py e2e       # runs this suite against that package
```

CI does exactly this on the pre-release tag matrix (`ci.yml`). A run without
`build/<os-arch>/` fails with an actionable message; `--skip-packaged-check`
exists only for local debugging.

## Layout

| File | Role |
|------|------|
| `common.py` | packaged-artifact guard, headless env (memory credential store), temp-dir and wait helpers |
| `fixtures.py` | fake provider (loopback WebDAV) with a credential-verifying variant and a rebindable port for outage cases |
| `test_e2e_core.py` | the `core` + locally runnable `full` cases from `ta_plan.md` |
| `test_e2e_abi_smoke.py` | the native C-ABI entry (packaged artifact load, version, put/get capacity protocol) |
| `cases.json` | the honest status ledger for **every** ta_plan case |

## Case status ledger

`cases.json` records each `ta_plan.md` case with one status — never a silent
skip. En executable case must point at a test in this folder.

| Status | Meaning |
|--------|---------|
| `e2e-pass` | implemented here and green |
| `e2e-pass-partial` | implemented for the slice this platform can drive; the rest needs an unshipped surface |
| `covered-at-integration` | proven by the Stage I unit/integration layer; the E2E surface (wrapper / UI / credential) is not shipped in v0.1 |
| `pending-platform` | needs the CI platform groups (`linux-x64`, `darwin-arm64`) or an Apple-capable host |
| `pending-wrapper` | needs a language wrapper not implemented in Stage I |
| `pending-ui` | needs the example host app UI |
| `pending-credentialed-smoke` | needs a fake provider for the full OAuth dance or real credentials |
| `pending-baseline` | needs the criterion performance baseline (TASK-506) |

The latest run on this host: **42 tests, 0 failures** (12 wrapper-level cases
plus 30 case executions counted from `cases.json`) — see the Stage J report in
the doc repo for the per-case table.

## Rules encoded in the suite

- The library is loaded from `build/<os-arch>/` (packaged), pinned through
  `KYLINDRIVER_LIBRARY` by `build.py e2e`.
- Credentials stay in the in-memory store (`KYLINDRIVER_CRED_STORE=memory`) —
  CI runners have no OS secure store.
- All runtime output lands in `%TEMP%/KylinDriver/e2e/`, never in the repo.
- A fake provider that actually checks the app password backs the
  wrong-credentials case; the Stage I wrapper fixture is reused unchanged.
