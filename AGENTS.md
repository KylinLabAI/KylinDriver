# AGENTS.md — KylinDriver

Behavioral guidelines and repo instructions for AI agents working in this SDK repo.

> Behavioral guidelines adapted from Karpathy's CLAUDE.md template.

<!-- ════════════════════════════════════════════════════════════════════════
     PART 1 — STANDARD (generated & maintained by repo-instruction-files skill)
     Do not hand-edit. Regenerate via the skill instead.
     ════════════════════════════════════════════════════════════════════════ -->

## BLOCKING REQUIREMENT — READ THIS FIRST

Before doing any work in any session, your FIRST action MUST be to use the
Read tool to read [README.md](README.md). README.md contains the project
purpose, repository layout, common commands, and development workflow —
all of which OVERRIDE your default assumptions about this repo. Do not
skip this step.

## BLOCKING REQUIREMENT — Read Engineering Docs First

Before implementing ANY feature, you MUST understand the design:

1. **Read [`docs/references.md`](docs/references.md)** — it lists every engineering document and where to find it.
2. **Read the relevant design doc(s)** — local first (`docs/engineering/...`), Gitee fallback as listed in `references.md`.
3. **Do NOT guess** — if a doc doesn't cover something, flag it; if you can't access a doc, say so.

| Task Type | Docs to Read |
|-----------|--------------|
| New feature | `engineering/requirement.md` → `engineering/tech_design.md` → `engineering/ui_design.md` (if UI-facing) |
| C ABI / core change | `engineering/tech_design.md` (C ABI) → `engineering/module/ffi-adapter.md` → `engineering/module/storage-api.md` |
| Connector change | `engineering/module/<connector>.md` → `engineering/tech_design.md` (provider trait, retry/idempotency) |
| Sync / conflict change | `engineering/module/sync-engine.md` → `engineering/tech_design.md` (state machines, LWW) |
| Wrapper / build change | `engineering/module/language-bindings.md` or `engineering/module/build-packaging.md` |
| Architecture change | `engineering/solution.md` → `engineering/core_module_design.md` — do NOT change architecture without reading both |

## Behavioral Guidelines

### 1. Think Before Coding — *Don't assume. Don't hide confusion. Surface tradeoffs.*

- State your assumptions explicitly. If uncertain, ask.
- If multiple interpretations exist, present them — don't pick silently.
- If a simpler approach exists, say so. Push back when warranted.
- If something is unclear, stop. Name what's confusing. Ask.

### 2. Simplicity First — *Minimum code that solves the problem. Nothing speculative.*

- No features beyond what was asked.
- No abstractions for single-use code.
- No "flexibility" or "configurability" that wasn't requested.
- No error handling for impossible scenarios.
- If you write 200 lines and it could be 50, rewrite it.

### 3. Surgical Changes — *Touch only what you must. Clean up only your own mess.*

- Don't "improve" adjacent code, comments, or formatting.
- Don't refactor things that aren't broken. Match existing style.
- If you notice unrelated dead code, mention it — don't delete it.
- Remove imports/variables/functions that YOUR changes made unused.
- Every changed line should trace directly to the user's request.

### 4. Goal-Driven Execution — *Define success criteria. Loop until verified.*

- Transform tasks into verifiable goals with success criteria.
- For multi-step tasks, state a brief plan with verification checks.
- Strong success criteria let you loop independently.

### 5. Document First, Then Implement — *Keep docs and code in sync. Docs lead, code follows.*

- Update the relevant design doc **before** writing the implementation.
- After implementation, verify the doc still matches the result.
- If docs and code contradict, treat it as a bug.

### 6. E2E Tests for New Features — *No feature ships without a regression net.*

- Create an end-to-end test through the public interface (C ABI or wrapper).
- Verify user-visible behavior, not internal implementation details.
- If no E2E framework exists yet, flag it — don't silently skip.

### 7. E2E Verification for Bug Fixes — *Prove the bug is dead. Keep it dead.*

- Write or update an E2E test that reproduces the bug **before** the fix.
- Confirm the test fails without the fix and passes with it.

### 8. CLAUDE.md is a Pointer, AGENTS.md is the Source of Truth — *Cross-agent guidelines live in one file.*

- All guidelines, rules, and the quality bar live in THIS file; `CLAUDE.md` only points here.

## Editing Rules

- **core/ MUST stay standalone** — no wrapper dependency, no wrapper framework imports.
- **wrappers/ are thin bindings only** — forward to the C ABI; never reimplement storage, sync, conflict, or crypto logic.
- Do not modify generated files directly (skeleton scaffolding, the cbindgen-generated `kylindriver.h`).
- Public C ABI signatures are a contract: changing one requires updating `engineering/tech_design.md` + `engineering/module/ffi-adapter.md` and bumping the version.
- Do not add an async runtime (tokio) — the C ABI is blocking by design; periodic sync uses a dedicated worker thread.
- Do not introduce a required backend: OAuth 2.0 PKCE runs in the client, and tokens live in the platform secure store.
- Never commit build output or pulled binaries (`build/`, `vendor/` are gitignored).

## Quality Bar

- All core + wrapper tests pass once the unified build entry exists.
- No lint or type errors; Rust code is formatted.
- Cross-language results are byte-identical for the same input.
- No unresolved placeholder text, stale paths, or undocumented ABI changes.

## Test Automation Layout (MANDATORY)

All committed test cases, fixtures, and test helpers MUST live under the
top-level `test/` tree. Keep the peer suites `unit/`, `integration/`, `e2e/`,
`performance/`, `fixtures/`, and `tools/` under `test/`, with `test/README.md`
as the suite map and one runner entry per suite. A missing suite is valid only
with a written reason in `test/README.md`. Do NOT create or keep a second
top-level `tests/` tree beside `test/`, even when a language's native tooling
discovers cases there — route discovery through the repo's single build/test
entrypoint documented in PART 2. If PART 2 declares no entry yet, flag the gap
and do not invent a second `tests/` tree.
Passing `check_test_layout.py` is not sufficient proof when a top-level `tests/`
exists; the canonical tree and its suite map are the contract.

This rule supersedes any `native-convention exception` in the referenced
guideline for source repos; aligning the checker and guideline is a separate
follow-up.

Reference: `repo-skeleton-creator` Test Automation Layout;
`KylinLab.OPC.Engineering/guidelines/test-folder-compliance.md`.


## Runtime & Temp Files (MANDATORY)

All runtime-generated artifacts (debug logs, downloaded fixtures, test temp
output, sync/mirror scratch dirs, caches) MUST be written to the system temp
folder (`$TMPDIR` on macOS/Linux, `$TEMP` on Windows), never into the repository
tree. Use a repo-scoped subdir such as `$TMPDIR/KylinDriver/<purpose>/` and never
`git add` them.

## Secrets In Config / Env Files (MANDATORY)

When the user supplies a config or env file containing secrets, never expose those
values in the chat session or as command-line arguments. Load them into the process
environment at runtime and use them silently; keep `.env` / credential files
gitignored and never commit them.

<!-- ────────────────────────────────────────────────────────────────────────
     END OF PART 1 — STANDARD
     ──────────────────────────────────────────────────────────────────────── -->

<!-- ════════════════════════════════════════════════════════════════════════
     PART 2 — REPO-SPECIFIC GUIDELINES
     Owned by the repo maintainer. Add repo-specific rules below this line.
     You may freely edit here; try to keep PART 1 untouched.
     ════════════════════════════════════════════════════════════════════════ -->

## Architecture & Skeleton Rules

- **One compute layer** — connectors, chunking, LWW, crypto, and the offline queue live in the Rust kernel; wrappers are zero-compute and `core/` builds without any wrapper installed.
- **`build/` is the single artifact root** (gitignored). Do not scatter output in source dirs or add a second `dist/`, `out/`, or `target/` root.
- **`test/` is centralized** — core under `test/core/`, wrapper conformance under `test/wrappers/`, shared cases under `test/case_lists/`, QA end-to-end under `test/e2e/` (run through `python scripts/build.py test`, always against the packaged artifact).
- **`docs/` is a pointer only** (no standalone `.md` except `docs/references.md`), and the generated tree MUST NOT be reorganized, renamed, or flattened. No duplicate `common/`, `shared/`, or `lib/`; new shared behavior goes in `core/`, not in a wrapper.

## Core Modules

All cross-cutting logic lives in `core/`. Do NOT reinvent it in a wrapper.

- `core/local/` — Rust kernel crate `kylindriver`: `StorageClient` API, provider registry, sync engine, offline queue, LWW resolver, crypto vault, FFI adapter. The single source of compute.
- `core/cloud/` — provider design notes: WebDAV (NAS + Jianguoyun), Google Drive, OneDrive, HUAWEI Drive. The connector implementations live in `core/local/src/connector/` and all implement the same provider trait.
- `core/native/` — platform-native bridges compiled into the platform binary: iCloud (CloudKit) on iOS/macOS only. HUAWEI Drive has no native bridge in v0.1 and uses the REST connector in `core/local/src/connector/`.
- `wrappers/` — per-language bindings (`dart`, `swift`, `kotlin`, `node`, `js-lite`, `python`, `go`) that forward to the C ABI.

## Provider & ABI Rules

- **LWW judgement order**: remote etag/version primary → local mtime fallback → local wins ties. Never use wall-clock time as the primary signal.
- **Versioned metadata**: every per-record row carries `policy_version`, remote version marker, local mtime, and last-synced snapshot. Do not rename or drop these without a migration plan.
- **Tokens** live in the host platform's secure store; never persist plaintext tokens in SQLite, logs, or crash reports.
- **iCloud honesty**: present iCloud as the app's own iCloud container (CloudKit), never as the user's iCloud Drive.
- **Stable URIs**: `file://` and `store://` addressing is public surface; keep it stable.

## Unified Build

`python scripts/build.py {build|test|clean|package|publish}` is the single entry
point (`scripts/README.md`). It is stdlib-only Python 3.11+; artifacts land under
`build/` (gitignored) and scratch/cache stays in `$TMPDIR/KylinDriver/`.

- `build` — `cargo build` plus the cbindgen header; fails on a tracked
  handwritten `*.h`/`*.hpp` (the header is generated).
- `test` — `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`,
  shared case-list validation, the Python wrapper suite, and the packaged-artifact
  E2E suite.
- `package` — stages the per-platform core slice and the thin wrapper packages
  under `build/<platform>/<config>/` (`lib/`, `include/`, `LICENSE`,
  `kylindriver.json`) and collects the deliverables into `build/dist/`.
- `publish` — sends the assets in `build/dist/` to KylinArtifacts; the release
  workflow owns the GitHub release and Gitee mirror.

CI runs `python scripts/build.py test` and then `package` per platform on
ubuntu-22.04, macos-14, and windows-2022 (`.github/workflows/ci.yml`). Never
hand-run `cargo` in CI.

## SDK / Tool Detection & Install

- Required: Rust `stable` (from `rust-toolchain.toml`) and Python 3.11+.
  Wrapper toolchains only for the wrapper you touch: Flutter 3.47.x/Dart 3,
  Swift 5.9+, JDK 17+, Node.js 20 LTS, Go 1.22+. The core needs no external CLI
  at runtime.
- `scripts/build.py build` preflights `cargo --version` and `rustc --version`
  before compiling; there is no separate install script.
- Install: Rust via `rustup`; hand installs go to `~/dev-tools/<tool>-<version>`
  (one canonical version per tool, `dev-tools-policy` skill). This repo
  publishes Kylin artifacts; it does not consume a Kylin SDK binary.
- Installed artifacts stay under `build/` and `vendor/` (both gitignored) —
  never commit them.
