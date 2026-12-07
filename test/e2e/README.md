# test/e2e — QA end-to-end suite (Stage J)

The QA-owned E2E suite. Cases come **only** from
`draft/KylinDriver/docs/engineering/ta_plan.md` (the Stage E deliverable); this
folder never invents cases and never re-runs unit/integration tests (those
belong to Stage I).

## Run it

Always through the unified entry point, always against the **packaged**
artifact (ta_plan.md: never a locally rebuilt build-tree binary):

```bash
python scripts/build.py test --lang rust   # builds, packages, then runs this suite
```

CI does exactly this on the pre-release tag matrix (`ci.yml`). The suite needs
the staged package (under `build/<platform>/<config>/`); when it is missing the
run fails with an actionable message — there is no skip switch.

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

The latest offline run on this host: **24 tests, 1 skipped, 1 pre-existing
failure** in `test_e2e_report.py` (XE-12 and XE-17 need the fake provider
server). The same result reproduces on an untouched checkout, so it is an
environment-dependent baseline issue, not a regression. The older
"42 tests, 0 failures" figure refers to the Stage J report in the doc repo and
is no longer the current host result.

## Rules encoded in the suite

- The library is loaded from `build/<platform>/<config>/lib/` (packaged), pinned
  through an explicit call-site library path by `build.py test`.
- Credentials stay in the in-memory store (`KYLINDRIVER_CRED_STORE=memory`) —
  CI runners have no OS secure store.
- All runtime output lands in `%TEMP%/KylinDriver/e2e/`, never in the repo.
- A fake provider that actually checks the app password backs the
  wrong-credentials case; the Stage I wrapper fixture is reused unchanged.

## Consumer-side E2E (separate layer)

This folder's harness is an **offline, in-repo** suite that loads the packaged
artifact from `build/<platform>/<config>/lib/`. It cannot prove that a
*published* SDK resolves and loads in an external app. That role belongs to the
strict external-consumer subtree in [`consumer/`](consumer/README.md): it has
its own committed declaration + published-asset evidence, the 11-app N+M matrix,
the shared C01–C09 case set and goldens, and `canonical.py` / `run.py` /
`compare.py` helpers, all driven by `python scripts/build.py test --e2e`. The
real `kyart` v2 lock is still pending published bytes; the helper fails closed
until it exists.

The two layers are deliberately kept apart: moving this harness into the
`test/integration/` peer suite is a follow-up so its existing 24-test offline
harness is not broken in one change. See [`test/README.md`](../README.md) for the suite map.
