# KylinDriver for HarmonyOS (ArkTS)

A thin ArkTS wrapper over the KylinDriver C ABI. It is the HarmonyOS twin of
`wrappers/node`: the same five operations (`put` / `get` / `list` / `delete` /
`sync`), the same provider chooser rules, the same status wording, and the same
`KD_E_*` errors. Nothing here decides policy - sync, conflict resolution,
encryption and the offline queue all live in the Rust core.

The package is a source `.har` in the canonical hvigor layout: `Index.ets`, the
ArkTS sources under `src/main/ets/`, and the prebuilt native slices in
`libs/arm64-v8a/`. A host adds it with `ohpm` and imports
`@kylinlab/kylindriver`.

## Layout

| Path | Purpose |
|------|---------|
| `Index.ets` | The HAR entry point; re-exports `src/main/ets/index`. |
| `src/main/module.json5` | The `har` module (`kylindriver`). |
| `native/kylindriver_napi.cpp` | The OHOS NAPI shim. Same JS surface as `wrappers/node/native/kylindriver_napi.c`, hosted on OHOS N-API. |
| `native/CMakeLists.txt` | Builds `libkylindriver_napi.so` against `libace_napi.z.so` and the core slice. This is the directory `scripts/build.py` configures. |
| `CMakeLists.txt` | Convenience root that adds `native/` for a hand build. |
| `src/main/ets/libkylindriver_napi.d.ts` | Raw shape of the shim, including the `libkylindriver_napi.so` module declaration. |
| `src/main/ets/native.ets` | Opens the core once and exposes the bound module. |
| `src/main/ets/errors.ets` | `KdCode`, the `KD_E_*` name map, `KylinDriverError`. |
| `src/main/ets/models.ets` | `StorageClientConfig`, `ProviderInfo`, `ListPage`, `StatusKind`, `StatusEvent`, ... |
| `src/main/ets/client.ets` | `StorageClient` and `Provider`. |
| `src/main/ets/index.ets` | The module barrel; `Index.ets` re-exports it. |
| `src/ohosTest/module.json5` | The `feature` test module (`kylindriver_test`). |
| `src/ohosTest/ets/test/` | On-device hypium suite (`List.test.ets` is the entry point). |
| `libs/arm64-v8a/` | `libkylindriver_napi.so` and `libkylindriver.so`. Not committed: the packaging step writes them to `build/<platform>/<config>/pkg/arkts/libs/arm64-v8a/`, and a source-checkout consumer copies them here. |
| `test/surface.test.mjs` | Desktop-checkable conformance suite (no OHOS SDK needed). |
| `test/run.sh` | Runs the surface suite; prints a pointer to `samples/sample-ohos-test` for the on-device suite. |
| `test.sh` | Manual convenience entry point that delegates to `test/run.sh`. |
| `oh-package.json5`, `build-profile.json5`, `hvigorfile.ts` | The library manifest, module profile and hvigor entry. |

## Public API

```ts
import { StorageClient, KdCode, KylinDriverError, StatusKind } from '@kylinlab/kylindriver';

const client = new StorageClient({ dataDir: filesDir + '/kylindriver' });
const rows = client.providers();                       // ProviderInfo[]
const provider = client.connect({ kind: 'webdav', endpoint, username, password });

provider.put('notes/a.txt', 'hello');                  // string is sent as UTF-8
const bytes: Uint8Array = provider.get('notes/a.txt');
const page = provider.list('notes/');                  // { items, next }
provider.sync({ restoreProbe: false });
provider.delete('notes/a.txt');

const stats = client.queueStats();                     // { pending, oldestMs: number | null }
const event = client.lastStatus();                     // StatusEvent | null
client.onStatus((e: StatusEvent) => console.info(e.kind, e.pending));
client.close();
```

- `StorageClient`: `providers()`, `probe(kind)`, `connect(request)`,
  `oauthStart(kind)`, `oauthComplete(url)`, `queueStats()`, `lastStatus()`,
  `onStatus(cb)`, `offStatus()`, `errorMessage(code)`, `version`, `corePath`,
  `close()`.
- `Provider`: `kind`, `label`, `info`, `put`, `get`, `list`, `delete`, `sync`,
  `vaultEnable`, `vaultDisable`, `vaultStatus`, `disconnect`, `close()`.
- Errors: `KylinDriverError` with `rawCode`, `codeName`, `coreMessage`,
  `operation`.
- Introspection: `coreVersion()`, `corePath()`, `CORE_LIBRARY_NAME`.

Calls are synchronous, like every wrapper over this ABI. ArkTS has no
`worker_threads`, so move blocking calls to a TaskPool task if the UI thread
cannot wait. There is no async twin in this package on purpose: a second
threading model would be policy the core does not own.

## Required OHOS API level

`napi_create_threadsafe_function` is the gate. The shim uses it to move a status
event off the core's sync worker and onto the ArkTS event loop. That puts the
floor at **OHOS API 12 (OpenHarmony 5.0 / HarmonyOS NEXT 5.0)**. The host app
declares the level in its own `compatibleSdkVersion`; a HAR cannot enforce it,
so `oh-package.json5` documents it instead of pretending to set it.

## Building and packaging

On an OHOS host with the NDK and CMake:

```sh
python scripts/build.py package --lang arkts --platform ohos-arm64 --allow-cross
```

What that does:

1. Builds the core for `ohos-arm64` if `libkylindriver.so` is not already staged.
2. Configures `native/` with `ohos.toolchain.cmake` (`OHOS_ARCH=arm64-v8a`,
   C++17) and builds `libkylindriver_napi.so`. Because build.py copies the core
   into the package directory *after* the shim is linked, CMake also searches
   `<KYLINDRIVER_BUNDLE_DIR>/../../../../lib` - the `lib/` directory build.py stages
   the core in - so the link succeeds on a clean build.
3. Copies the shim and the core into
   `build/<platform>/<config>/pkg/arkts/libs/arm64-v8a/`.
4. Assembles the deterministic `.har` at
   `build/dist/kylindriver-<version>-arkts-ohos-arm64.har` containing
   `Index.ets`, `oh-package.json5`, `src/main/**`, `libs/arm64-v8a/**`,
   `README.md` and `LICENSE`.

The NDK is discovered through `OHOS_NDK`, or `DEVECO_SDK_HOME` / `HOS_SDK_HOME`
with a `native/` child. Without any of them the native step is recorded as
DEFERRED VERIFICATION and the `.har` is source-only - the same shape the other
thin wrappers ship when their toolchain is absent. `build-profile.json5` and
`hvigorfile.ts` also let DevEco add this directory as a module of a host project
and build it with `harTasks`.

A hand build of just the shim:

```sh
cmake -S native -B build \
  -DCMAKE_TOOLCHAIN_FILE=<ndk>/build/cmake/ohos.toolchain.cmake \
  -DOHOS_ARCH=arm64-v8a \
  -DCMAKE_BUILD_TYPE=Release \
  -DKYLINDRIVER_BUNDLE_DIR="$PWD/libs/arm64-v8a"
cmake --build build
```

`KYLINDRIVER_INCLUDE_DIR` defaults to `../../../build/include`, where
`python scripts/build.py build` writes the cbindgen header.

## Consuming the `.har`

```sh
ohpm install KylinDriver/build/dist/kylindriver-0.1.0-arkts-ohos-arm64.har
```

```json5
// entry/oh-package.json5
{
  "dependencies": {
    "@kylinlab/kylindriver": "file:../libs/kylindriver-0.1.0-arkts-ohos-arm64.har"
  }
}
```

```ts
import { StorageClient } from '@kylinlab/kylindriver';
```

HAR native libraries are merged into the host app's `libs/` by hvigor, so both
`.so` files land in the app's native library directory and the loader resolves
them together. No `module.json5` entry and no `System.loadLibrary` call is
needed: the ArkTS `import` of `libkylindriver_napi.so` triggers the OHOS NAPI
loader, which runs the shim's constructor and registers the module.

### Credential store on OHOS

OHOS ships no `keyring` backend, so `core/local/src/cred/huks.rs` implements the
`CredStore` trait on the HUKS universal keystore. Each `cred_ref` gets its own
device-bound AES-256-GCM key, and only an envelope (`KDHK` header, nonce, AE tag,
ciphertext) is written under `<data_dir>/kylindriver/creds/`. When HUKS no longer
finds that key, the credential reads as absent so the caller re-authenticates
instead of wedging the sync loop.

The C ABI offers no credential-store field, so `KYLINDRIVER_CRED_STORE` remains
the only selector; `memory` is meant for tests. The HUKS calls themselves need a
real OHOS runtime, so this lane is not executed on the desktop CI host.

## Native symbol and loading story

`libkylindriver_napi.so` is a normal OHOS NAPI module:

- `native_api.h` is `<napi/native_api.h>`; there is no `node_api.h`, no
  `NAPI_MODULE` macro, no `process`, and no `require`.
- Registration is a `napi_module` value with `nm_modname = "kylindriver_napi"`
  handed to `napi_module_register()` from a library constructor
  (`__attribute__((constructor))`). The name matches the imported library name,
  so `import kylindriverNative from 'libkylindriver_napi.so'` binds to it.
- It links `libkylindriver.so` from the same `libs/arm64-v8a/` directory. The
  shim's API table is populated with the addresses of the linked entry points,
  so `libkylindriver.so` is recorded as `DT_NEEDED` and the loader maps it first.
- `open()` with no argument (or `''`) uses that linked core. `open(path)` keeps
  the Node behaviour and `dlopen`s a core from an explicit path, resolving every
  entry point with `dlsym`; a missing symbol is reported by name instead of
  failing on first use.
- Only real `ffi.rs` entry points are referenced: `kd_client_new`,
  `kd_client_free`, `kd_provider_count`, `kd_provider_info_get`,
  `kd_provider_probe`, `kd_provider_connect`, `kd_provider_disconnect`,
  `kd_provider_free`, `kd_provider_oauth_start`, `kd_provider_oauth_complete`,
  `kd_put`, `kd_get`, `kd_list`, `kd_delete`, `kd_sync`, `kd_queue_stats`,
  `kd_vault_enable`, `kd_vault_disable`, `kd_vault_status`,
  `kd_status_subscribe`, `kd_status_unsubscribe`, `kd_status_last`,
  `kd_error_message`, `kd_version`. `kd_provider_free` and `kd_status_last` are
  exported by the core but absent from the cbindgen export list; the shim
  repeats their exact `ffi.rs` signatures because a directly linked build cannot
  use `dlsym` for them.

### `-Wl,--whole-archive`

Not needed. The core is a shared library and the shim references its symbols
directly, so a normal link records `DT_NEEDED libkylindriver.so`. Even if a
static `libkylindriver.a` slice were linked instead, the address-of table
references every entry point, so the linker keeps them without
`--whole-archive`. `-Wl,--no-undefined` is enabled so an incomplete core slice
fails at link time rather than on the first call from ArkTS.

## Node-only facilities and their OHOS replacements

| Node facility | OHOS replacement |
|---------------|------------------|
| `<node_api.h>` and `NAPI_MODULE` | `<napi/native_api.h>` plus a `napi_module` registered from a library constructor. |
| Node `Buffer` | A `Uint8Array` over an `ArrayBuffer` (`napi_create_arraybuffer` + `napi_create_typedarray`). A payload may be a string, `ArrayBuffer` or `Uint8Array`; other typed arrays are rejected instead of being truncated. |
| `require()` of a `.so` path from `package.json` | The shim links the core and uses it through `DT_NEEDED`. `open(path)` remains available for an explicit `dlopen`. |
| `process` / addon lifecycle hooks | Not used. Handles are integers held in the shim's own tables; `close()`/`clientFree` is the only finalizer, exactly as in Node. |
| `worker_threads` for blocking calls | A TaskPool task in the host. |
| Numeric-keyed `KdName` object | `kdCodeName(code)`, a `switch`: ArkTS has no numeric index signatures. |
| Headless UI helpers (`StorageStatusController`, `PickProviderModel`, status-card strings) | Not ported. ArkUI builds those declaratively; the facade stops at `StatusEvent` / `ProviderInfo`. |

The status path is the one place that needs a native bridge rather than a plain
call. The core invokes its sink from the sync worker, and a JS function may only
be called from the thread that owns the env, so the shim copies the event into a
per-client ring and dispatches it through `napi_create_threadsafe_function`.
`napi_release_threadsafe_function(..., napi_tsfn_abort)` is called only after
`kd_client_free` has joined the worker.

## Tests

```sh
node --test wrappers/arkts/test/*.test.mjs    # surface suite, any host
sh wrappers/arkts/test/run.sh                 # same suite; on-device pointer
```

The surface suite checks the shim export list, that every export is reachable
from the facade, the `KD_E_*` map, relative imports, the manifests and the CMake
wiring. It needs neither the OHOS SDK nor a device. This directory is a HAR
module, not an hvigor project, so the hypium suite under `src/ohosTest` is run
from `samples/sample-ohos-test` (which depends on this module) on an API 12
device/emulator; `test/run.sh` prints a pointer where `hvigorw` is absent.

## DEFERRED VERIFICATION

This package was authored on a Windows host with **no OHOS SDK, no OHOS NDK and
no DevEco Studio**. The following are unverified and must be confirmed on an
OHOS host before release:

- `native/kylindriver_napi.cpp` has not been compiled. The N-API usage is the
  same surface Node provides, but OHOS-specific signatures (`napi_module`,
  `napi_create_threadsafe_function`, `napi_create_typedarray`) have not been
  checked against a real `native_api.h`.
- `native/CMakeLists.txt` has not been configured by `ohos.toolchain.cmake`;
  `ace_napi` discovery and the `libkylindriver.so` link are untested.
- The ArkTS sources have not been type-checked by the ArkTS compiler (strict
  mode, no `any`). `JSON.parse(...) as ListPage`, `import type`, and the
  contextually typed object literals passed to the shim are the constructs most
  likely to need a touch-up. The `declare module 'libkylindriver_napi.so'`
  lookup in `src/main/ets/libkylindriver_napi.d.ts` also depends on the module's
  `tsconfig` including `src/**/*.d.ts`.
- The `.har` has not been assembled by hvigor or installed into a host app, and
  the on-device hypium suite has not run.
- The `.so` files in `libs/arm64-v8a/` are absent from source control; produce
  them with the packaging command above.
