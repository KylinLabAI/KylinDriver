# Test suite map

All tests live under `test/`; each peer suite owns one runner entry. CI and
engineers call `scripts/build.py` (or, for the two offline contract suites,
`unittest discover`) — never per-language commands inlined in a workflow.

| Suite | Covers | Runner entry | Needs |
|-------|--------|--------------|-------|
| `unit/` | Offline deterministic contract checks: case spec, goldens, canonical payload, app matrix, CLI options, asset-size guard, manifest round-trip, scoped non-interactive Git env, redaction, lock-verified readiness and force/skip decisions | `python -m unittest discover -s test/unit -v` | Python 3.11+ |
| `integration/` | Consumer contract: no local core/wrapper/header/build-tree references, committed declaration + published-asset evidence, fail-closed kyart lock gate, producer to consumer manifest round-trip | `python -m unittest discover -s test/integration -v` | Python 3.11+ |
| `core/` | Shared corpus through the raw C ABI against the packaged artifact | `python scripts/build.py test --lang rust --strict` | Rust, packaged `build/<p>/<c>/lib/` |
| `wrappers/` | Binding coverage registry and binding/ABI parity | `python scripts/build.py test --lang all --strict` | per-language toolchains |
| `e2e/` | QA end-to-end suite against the packaged artifact (legacy in-repo harness) | `python scripts/build.py test --lang rust --strict` | Rust, packaged artifact, in-memory credential store |
| `e2e/consumer/` | Strict external-consumer E2E: published bytes only, 11-app N+M matrix, C01–C09, byte-identical conformance | `python scripts/build.py test --e2e --strict` | published `kylindriver` asset, `kyart install --frozen`, one runner cell |
| `case_lists/`, `fixtures/`, `runners/`, `tools/` | Shared corpus, fixtures, language runners and canonical helpers — helpers, not suites | used by the suites above | — |

`test/unit/test_non_interactive_git_env.py` is wired into `scripts/build.py test`
as the hermetic gate for the non-interactive bootstrap contract; it never needs
network, GUI credentials or a repository outside this worktree.

## Deliberate omissions

- `performance/` — no SLO has been declared for v0.1; add it as a peer suite
  when a baseline exists.
- The legacy `test/e2e/` harness still loads the packaged artifact from
  `build/<platform>/<config>/lib/`. It is **not** a consumer-side E2E layer;
  `test/e2e/consumer/` owns that role. Moving the legacy harness into
  `integration/` is a follow-up so its existing coverage is not broken in one
  change.
- The 11 consumer apps and the headless-browser WASM cell are declared by
  `test/e2e/consumer/apps/matrix.json` but not implemented yet. The subtree's
  README records the full deferral list; an unimplemented cell is a hard exit
  `2`, never a silent green.
- `test/e2e/consumer/` commits a dependency declaration plus real published
  asset evidence (`published-assets.json`), not a `kyart` lock. Generating the
  real `kylinartifacts.lock` (schema 2.0.0) needs a published-byte install; the
  E2E helper fails closed until that lock exists.
