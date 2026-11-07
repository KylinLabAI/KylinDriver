# test/wrappers — wrapper conformance

Centralized conformance gate for every language binding under `wrappers/`. The
suite does two jobs:

1. **Coverage registry** — `wrappers.json` accounts for every shipped binding and
   states how it covers the shared corpus. A binding directory without an entry
   fails the suite (no silent gap); a declared entry path must exist.
2. **Parity** — the Python binding runs `test/case_lists/core.json` in-process and
   its observations (payload hashes, list ordering, typed errors) must equal the
   raw C ABI run from `test/core`.

Bindings that need another runtime (Node, Dart, Swift, Go, Kotlin, WASM) are
covered by their own suite through `python scripts/build.py test --lang <lang>`;
`wrappers.json` records whether that suite already loads the shared corpus
(`wrapper-suite`) or still runs its own fixtures (`pending`).

## Run it

```bash
python scripts/build.py test --lang rust   # builds, packages, then runs this suite
```

## Registry schema

| Field | Meaning |
|-------|---------|
| `lang` | directory name under `wrappers/` |
| `toolchain` | executable that runs the binding's suite |
| `case_list` | `in-process` (run here), `wrapper-suite` (the binding's own suite loads the corpus), `sample-runner` (the lane runs the corpus from its sample app), `pending` |
| `entry` | repo-relative path to the suite (exists) |
| `note` | what the binding covers today |
