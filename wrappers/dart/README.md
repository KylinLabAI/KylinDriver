# kylindriver (Dart / Flutter)

Thin Dart binding over the `libkylindriver` C ABI, plus the two UI components
from `docs/engineering/ui_design.md`: the `pickProvider()` storage chooser
(§4.1) and the `StorageStatusCard` sync indicator (§4.6). All storage, sync,
conflict and crypto behaviour lives in the Rust core; this package only
marshals across FFI and renders the two widgets.

## Layout

| File | Role |
| --- | --- |
| `lib/src/bindings.dart` | `dart:ffi` mirror of `build/include/kylindriver.h` (structs + function signatures). |
| `lib/src/error.dart` | `kd_result` table (§3.8) and `KylinDriverError`. |
| `lib/src/client.dart` | `StorageClient` / `Provider` facade — the Dart twin of `wrappers/python/kylindriver`. |
| `lib/src/status.dart` | Maps core status events (§3.10) to the card states (§4.6). |
| `lib/src/pick_provider.dart` | The chooser (compiled-in rows only, honest iCloud wording). |
| `lib/src/storage_status_card.dart` | The inline sync indicator (idle / syncing / problem / sign-in). |

## Build the native library

The wrapper talks to the shared library produced by the repo build entry:

```sh
python3 scripts/build.py build            # release, or --debug
```

It is located exactly like the Python reference wrapper: an explicit
call-site library path wins, otherwise `target/{release,debug}` and the
app-owned `build/<slug>/` trees are searched for `libkylindriver.{dylib,so,dll}`.

### Mobile loading

Desktop keeps the file-search order above. The two mobile platforms resolve the
core through the platform loader instead:

| Platform | Loader | Why |
| --- | --- | --- |
| iOS | `DynamicLibrary.process()` | The app links the **static** `KylinDriver.xcframework` slice; iOS forbids loading downloaded code as a library, so the entry points are already in the process image. Package it with `python scripts/build.py package --platform ios-arm64`. |
| Android | `DynamicLibrary.open('libkylindriver.so')` | `scripts/build.py` ships the `.so` for the app to place in `src/main/jniLibs/<abi>/`; the loader resolves it by bare name. |

An explicit `libraryPath` passed by the caller wins on every platform, which is
what the E2E samples use to point the process at a known binary; no
module-location environment variable is read.

## Use

```dart
import 'package:kylindriver/kylindriver.dart';

final client = StorageClient.open(dataDir: './kd-data');
final rows = client.providers();                       // usable chooser rows (§4.1)
final picked = await pickProvider(context, rows: rows); // §4.1 sheet
final provider = client.connect(
  kind: 'webdav',
  label: 'Home NAS',
  endpoint: 'https://nas.example/dav/',
  username: 'alice',
  password: 'app-password',
);
provider.put('notes/today.md', 'hello'.codeUnits);
provider.sync();

final status = StorageStatusController()..attach(client);
// ... in your widget tree:
//   StorageStatusCard(controller: status)
```

The credential callbacks on `kd_client_config` are always passed as null — the
core keeps credentials in the OS secure store.

### Status events

The core fires `kd_status_cb` on its sync worker thread and the pointer it
passes is only valid during that call. Because `NativeCallable.listener` defers
the callback to the isolate event loop, the wrapper treats the callback as a
wake-up and reads the hub's retained event via `kd_status_last` on its own
thread. `StorageStatusController.applyEvent` then maps it to the §4.6 card
states.

`onStatus` / `offStatus` only subscribe and unsubscribe. The trampoline itself
lives until `StorageClient.close()`, which frees the client first —
`kd_client_free` joins the sync worker, so no native call can still be inside
the trampoline. Closing it in `offStatus` would be undefined behaviour, because
unsubscribing can return while an emit is still in flight.

`client.lastStatus()` returns the retained event (or `null`). `attach()` uses it
to seed a card that appears *after* an error fired, so a stale failure is never
rendered as "All caught up".

A failed sync pass always ends with a terminal event (`Error` or
`AuthRequired`); it never leaves `Syncing` behind, which is what keeps the
card's "Try again" affordance honest.

## Test

```sh
# unit + widget tests; native tests also exercise the real dylib when built
# (an explicit call-site library path overrides the search path). The status round-trip test
# keeps credentials out of the OS keychain, so export the in-memory store:
KYLINDRIVER_CRED_STORE=memory flutter test

# on-device save/read flow (needs a WebDAV fixture via KYLINDRIVER_TEST_*):
flutter test integration_test
```

## Verification status

- `flutter analyze` and `flutter test` run **manually** — `wrappers/dart` is not
  yet wired into `.github/workflows/ci.yml` or `scripts/build.py`, so nothing
  here gates a merge automatically.
- The FFI smoke tests exercise the real `libkylindriver` when a build is present
  and self-skip (with a reason) when it is absent.
- The status round-trip test connects to a throwaway local WebDAV endpoint,
  closes it, and asserts the card observes a decoded `Error` event — covering
  the `kd_status_last` trampoline end to end.
- The `integration_test/` device flow saves an item and reads it back from a
  **fresh local cache** (forcing a real download, not a cache hit), gated on
  `KYLINDRIVER_TEST_ENDPOINT` / `_USER` / `_PASS` and skipped with a reason
  otherwise. Running it needs a signed host + live fixture, so it is verified
  manually per release.
- Rust-side coverage: `kd_status_last` has a unit test in
  `core/local/src/ffi.rs`, and “a failed sync pass always emits a terminal
  status event” has an integration test in `core/local/tests/integration.rs`.
