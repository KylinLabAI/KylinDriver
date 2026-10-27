# scripts/

Build, test, package, and publish tooling for the SDK.

`scripts/build.py` will be the **single entrypoint** for every build operation
(`build` / `test` / `package` / `publish`) and the only command CI invokes.
It is added by the release-build stage; there is no build entry yet.

Rules once it exists:

- Run it from the repo root; do not hand-run `cargo`, `flutter`, `npm`, or any
  other language toolchain per directory.
- Its `build` / `test` / `package` / `publish` steps MUST stay byte-identical to
  the CI workflow's steps (same flags, same matrix).
- All output lands under `build/` (gitignored). Never commit build artifacts.
