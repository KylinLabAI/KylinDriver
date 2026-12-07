# KylinDriver — Swift wrapper

Thin Swift binding over the `libkylindriver` C ABI, plus the two UI components
from `docs/engineering/ui_design.md` as SwiftUI views: the `pickProvider()`
storage chooser (§4.1) and the `StorageStatusCard` sync indicator (§4.6). All
storage, sync, conflict and crypto behaviour lives in the Rust core; this
package only marshals across the ABI and renders the views.

## Layout

| File | Role |
| --- | --- |
| `Sources/CDriver/module.modulemap` | Imports the cbindgen header for its **types** only (no `link`). |
| `Sources/KylinDriver/Abi.swift` | `dlsym` table for every entry point + library discovery (dylib on macOS, process scope on iOS). |
| `Sources/KylinDriver/Errors.swift` | `KdCode` (§3.8), `KylinDriverError`, `StatusEvent` (§3.10). |
| `Sources/KylinDriver/StorageClient.swift` | `StorageClient` / `Provider` facade — the Swift twin of `wrappers/python` and `wrappers/dart`. |
| `Sources/KylinDriver/Status.swift` | Maps core status events to the card states (§4.6). |
| `Sources/KylinDriver/PickProvider.swift` | `PickProviderModel` + `PickProviderView` (compiled-in rows only, honest iCloud wording). |
| `Sources/KylinDriver/StorageStatusCard.swift` | `StatusCardText` + `StorageStatusCard` (idle / syncing / problem / sign-in). |

## Build the native library

```sh
python3 scripts/build.py build            # release, or --debug
```

This is a **compile-time** prerequisite as well as a runtime one: the module map
imports the generated `build/include/kylindriver.h`, and `/build/` is
`.gitignore`d, so `swift build` in a clean clone fails until the build entry has
run once. (Nothing is checked in from `build/` on purpose — the header is always
regenerated from the Rust sources.)

The package then loads the dylib at run time rather than linking it, so a host
can ship the prebuilt binary from `build/<os-arch>/<config>/lib/` without relinking — and the
package needs no `unsafeFlags`, which SPM refuses for dependencies. Lookup order
is the same as the Dart and Python wrappers: `target/{release,debug}`, then
`build/<slug>/<config>/{bin,lib}/`, then the host bundle's `Frameworks`
directory. No module-location environment variable is read. A shipped app should
set `Configuration.libraryPath` to a bundle-relative path because a sandboxed
app cannot export an environment variable.

### iOS: static XCFramework lane

iOS has no loadable-image lane — Apple forbids downloading and `dlopen`ing code
as a library — so the iOS app links the **static** slice instead:

```sh
python3 scripts/build.py package --platform ios-arm64   # macOS host
# produces build/ios-arm64/release/pkg/KylinDriver.xcframework
```

The XCFramework contains the `ios-arm64` device slice plus the
`ios-arm64-simulator` / `ios-x86_64-simulator` simulator slices, each a
`libkylindriver.a` with the generated header. On iOS `AbiTable.loadStatic()`
resolves every entry point from the process-wide symbol scope
(`dlsym(RTLD_DEFAULT, …)`) because the archive is linked into the app binary;
the required-symbol check and error reporting are the same as the macOS
`dlopen` lane. Set `-Wl,-all_load` on the host target (the iOS sample does):
because the symbols are only reached through `dlsym`, an archive without it is
stripped and the wrapper fails with "missing kd_client_new".

## Use

```swift
import KylinDriver

let client = try StorageClient(dataDir: dataDir.path)
let rows = try client.providers()                     // usable chooser rows (§4.1)
let provider = try client.connect(
    kind: "webdav", label: "Home NAS",
    endpoint: "https://nas.example/dav/",
    username: "alice", password: "app-password"
)
try provider.put("notes/today.md", "# hello")
let text = try provider.getString("notes/today.md")
try provider.sync()
```

iCloud goes through the CloudKit bridge and needs an entitled Apple build
(`KYLINDRIVER_CARGO_FEATURES=icloud-bridge scripts/build.py build`). Without the bridge the row is hidden
from `providers()` and `connect(kind: "icloud")` throws
`KdCode.providerUnavailable` — the core never half-connects.

### SwiftUI

```swift
// Chooser: present PickProviderView in a sheet.
.sheet(isPresented: $choosing) {
    PickProviderView(rows: rows, currentKind: current?.kind) { picked in
        choosing = false
        connect(picked)
    } onCancel: {
        choosing = false
    }
}

// Inline indicator.
@StateObject private var status = StorageStatusController()
// … somewhere in the view tree:
StorageStatusCard(controller: status)
```

`StorageStatusController` is `@MainActor`: the core delivers events on its sync
worker thread and the controller hops before publishing, so SwiftUI reads a
consistent snapshot. Attach it where the view gets its client — for example in
`.task`, which is `async` and already on the main actor:

```swift
StorageStatusCard(controller: status)
    .task {
        try? status.attach(client, targetName: "Home NAS", onRetry: { try provider.sync() })
    }
```

`attach` seeds from `client.lastStatus()`, so a card that appears *after* a
failure renders "Problem syncing" instead of a false "All caught up".

### Status events

The core fires `kd_status_cb` on its sync worker thread; the pointer is only
valid during that call, so `StatusEvent` copies the values immediately. A failed
sync pass always ends with a terminal event (`Error` or `AuthRequired`), so the
card's "Try again" affordance is never left dangling on "Syncing…".

`onStatus` / `offStatus` only subscribe and unsubscribe. The trampoline stays
valid until `close()`, which frees the client first — `kd_client_free` joins the
sync worker, so no native call can still be inside it.

One consequence: `close()` and `Provider.remove()` **refuse** on the sync worker
thread (they throw `KdCode.invalidArgument`). The core deliberately skips the
worker join when it is called on that worker, so the sync pass would carry on
over a freed client. Hop to the main actor first, which is what
`StorageStatusController` does.

The guard covers the whole worker thread, not just the handler body: the last
reference to a client is often released just *after* the handler returns, still
on that thread. If nothing is left to release it from elsewhere, `deinit` cannot
free synchronously and cannot leak either — a leaked native client would stay
subscribed with its trampoline pointing at freed memory. So `deinit` unsubscribes
at once and hands the actual `kd_client_free` to another thread, where the join
blocks until the pass is over.

A handler must also never hop to another thread and *block* there while that
thread tears the client down: `close()` joins the worker, and the worker is
waiting for the caller. Deliver events with `Task { @MainActor … }` and return,
never with a synchronous wait.

### Thread safety

Handles are gated, not just locked. Every native call runs inside an in-flight
count, and `close()` / `remove()` wait for that count to drain before freeing the
handle, so a background `put` racing a main-actor `close()` cannot turn into a
use-after-free inside `kd_put`. The lock is not held across the native call
itself: `kd_client_free` joins the sync worker, whose status trampoline takes
the same lock, so holding it there would deadlock the join.

A second `close()` waits for the first one to finish and rethrows its error,
rather than returning "closed" while the sync worker is still writing. Both
gates have a test seam (`gateHook`), so the drain is asserted deterministically:
removing either `while inFlight > 0 { state.wait() }` fails the suite.

## Test

```sh
swift test

# make a missing/incompatible dylib a failure instead of a skip:
KYLINDRIVER_REQUIRE_LIBRARY=1 swift test
```

38 tests in three groups:

- `StatusMappingTests` / `ChooserTests` — pure logic and §4.6 copy; no native
  library needed.
- `IntegrationTests` — real dylib through a loopback WebDAV stub
  (`Tests/KylinDriverTests/DavStub.swift`, the same contract as the Python
  wrapper's stub): put/get/list/delete, unicode paths, typed errors, the status
  stream, `providers()` filtering, handle lifetime (both in-flight gates held
  open while a `close()` runs, a teardown attempted from a status handler, the
  deferred teardown, and the `providers` row asserted before and after
  `remove()` through the `sqlite3` CLI — a separate process, because the core
  bundles its own SQLite and two in-process library instances over one WAL file
  do not coordinate) and an iCloud connect attempt. They skip with a reason when
  `libkylindriver` has not been built.

`KYLINDRIVER_CRED_STORE=memory` is set by the test fixture, so the throwaway
WebDAV password never reaches the OS keychain.
