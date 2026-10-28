# Documentation References

> This file is a **mandatory pointer**. It is the only authored `.md` that lives
> directly in this SDK repo's `docs/`; all design and product documents live in
> the centralized documentation repo and are surfaced here through the
> `docs/engineering` and `docs/production` links.

## ⚠️ Prerequisite — clone the centralized doc repo first

`docs/engineering` and `docs/production` are **junctions** (Windows directory
redirects; symlinks on macOS/Linux) into the centralized document repo
`kylin_app` (Gitee: `KylinLab/kylin_app`) and are NOT committed to this repo
(see `.gitignore`). If you have not cloned that repo, both links are broken.

```bash
git clone https://gitee.com/KylinLab/kylin_app $KYLIN_APP_DIR
```

Verify (macOS/Linux):

```bash
readlink -f docs/engineering   # -> .../kylin_app/draft/KylinDriver/docs/engineering
readlink -f docs/production    # -> .../kylin_app/draft/KylinDriver/docs/production
```

On Windows the junctions point at
`kylin_app/draft/KylinDriver/docs/{engineering,production}`.

## Local documents (via `docs/engineering`)

| Document | What it covers |
|----------|----------------|
| [`engineering/requirement.md`](engineering/requirement.md) | Product requirements and acceptance criteria |
| [`engineering/solution.md`](engineering/solution.md) | Architecture, module division, technology stack |
| [`engineering/core_module_design.md`](engineering/core_module_design.md) | Module boundaries, contracts, ownership |
| [`engineering/module/storage-api.md`](engineering/module/storage-api.md) | Public `StorageClient` API and provider registry |
| [`engineering/module/connector-webdav.md`](engineering/module/connector-webdav.md) | WebDAV connector (NAS + Jianguoyun) |
| [`engineering/module/connector-clouds.md`](engineering/module/connector-clouds.md) | Google Drive / OneDrive / HUAWEI Drive connectors |
| [`engineering/module/connector-icloud.md`](engineering/module/connector-icloud.md) | iCloud (CloudKit) native bridge |
| [`engineering/module/sync-engine.md`](engineering/module/sync-engine.md) | Local-first cache, queue, scheduler, LWW conflict rule |
| [`engineering/module/crypto-vault.md`](engineering/module/crypto-vault.md) | Optional zero-knowledge encryption |
| [`engineering/module/ffi-adapter.md`](engineering/module/ffi-adapter.md) | C ABI, error codes, buffer conventions |
| [`engineering/module/language-bindings.md`](engineering/module/language-bindings.md) | Thin wrapper contract |
| [`engineering/module/build-packaging.md`](engineering/module/build-packaging.md) | Build, packaging, binary delivery |
| [`engineering/ui_design.md`](engineering/ui_design.md) | Chooser panel and `StorageStatusCard` UX |
| [`engineering/tech_design.md`](engineering/tech_design.md) | Detailed design: DDL, C ABI, sequences, state machines |
| [`engineering/plan.md`](engineering/plan.md) | Dependency-ordered implementation plan (47 tasks, phases 0–6, slug map) |
| [`engineering/quickstart.md`](engineering/quickstart.md) | Developer quick start: build, Python binding, C example, troubleshooting |
| [`engineering/providers/webdav.md`](engineering/providers/webdav.md) | WebDAV setup: endpoints, app passwords, limits, error codes |
| [`engineering/providers/google-drive.md`](engineering/providers/google-drive.md) | Google Drive OAuth client setup and PKCE flow |
| [`engineering/ta_solution.md`](engineering/ta_solution.md) | Test-automation strategy |
| [`engineering/ta_plan.md`](engineering/ta_plan.md) | Per-feature E2E test plan |
| [`production/Introduce.md`](production/Introduce.md) | Product introduction |

## Remote fallback

If the local junctions are unavailable, read the same documents from Gitee:

- Engineering: <https://gitee.com/KylinLab/kylin_app/tree/master/draft/KylinDriver/docs/engineering>
- Production: <https://gitee.com/KylinLab/kylin_app/tree/master/draft/KylinDriver/docs/production>

## Task → Docs

| Task type | Docs to read |
|-----------|--------------|
| Implementation task | `plan.md` (task ID + dependencies) → the module doc it names |
| New feature | `requirement.md` → `tech_design.md` (relevant module) → `ui_design.md` (if UI-facing) |
| C ABI / core change | `tech_design.md` §C ABI → `module/ffi-adapter.md` → `module/storage-api.md` |
| Connector change | `module/<connector>.md` → `tech_design.md` (provider trait, retry/idempotency) |
| Sync / conflict change | `module/sync-engine.md` → `tech_design.md` (state machines, LWW) |
| Wrapper change | `module/language-bindings.md` → `module/ffi-adapter.md` |
| Build / packaging change | `module/build-packaging.md` → `tech_design.md` |
| Bug fix | `requirement.md` (expected behavior) → `tech_design.md` (relevant module) |
| Architecture change | `solution.md` → `core_module_design.md` — do NOT change architecture without reading both |
