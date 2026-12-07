# KylinDriver — Node.js wrapper

Thin Node binding over the `libkylindriver` C ABI through a small hand-written
N-API shim, plus the two UI components from `docs/engineering/ui_design.md`:
the `pickProvider()` storage chooser (§4.1) and the `StorageStatusCard` sync
indicator (§4.6). All storage, sync, conflict and crypto behaviour lives in the
Rust core; this package only marshals across the ABI and owns the presentation
state.

The binding is **dependency-free**: `build.sh` calls the `cc` and the Node
headers already on the machine, `package.json` declares no dependencies, and the
runtime needs nothing but Node 20 LTS or newer. There is no `node-gyp`, no
`napi-rs`, and no download step (see "Why a hand-written shim" below).

## Layout

| File | Role |
| --- | --- |
| `native/kylindriver_napi.c` | The N-API shim: `dlopen`s `libkylindriver`, resolves every entry point once, owns the handle tables, the buffer-capacity loop and the status trampoline. |
| `lib/native.js` | Locates the addon and the core, loads both once per process, and reports the paths it searched. |
| `lib/errors.js` | `kd_result` table (§3.8), `KylinDriverError`, and the one place a code becomes a thrown error. |
| `lib/client.js` | `StorageClient` / `Provider` — the Node twin of `wrappers/python`, `wrappers/dart`, `wrappers/swift` and `wrappers/kotlin`. |
| `lib/status.js` | §3.10 → §4.6 mapping and `StorageStatusController`. |
| `lib/pick-provider.js` | `providerDescriptor` / `providerTitle` / `PickProviderModel` (every core row; an unavailable one is rendered disabled, with honest iCloud wording). |
| `lib/status-card.js` | `statusCardText` + the expanded detail lines and the lock glyph. |
| `index.js` | The public surface. |

## Build

```sh
python3 scripts/build.py build     # the core + build/include/kylindriver.h, once
sh wrappers/node/build.sh          # build/napi/kylindriver_napi.node
```

`build.sh` needs the **Node development headers** (`<prefix>/include/node`),
which an official installer, nvm and most distro packages all ship. It derives
that directory from `process.execPath`; `NODE_INCLUDE_DIR` overrides it for a
source build that puts the headers elsewhere, and `NODE` picks a different
binary. `build/include/kylindriver.h` is a compile-time prerequisite and
`/build/` is git-ignored, so a clean clone fails until the repo build entry has
run once; nothing from `build/` is checked in — the header is always regenerated
from the Rust sources.

Two libraries are resolved at run time:

* the **addon** (`kylindriver_napi.node`) — `wrappers/node/build/napi/`, then
  the repo's `build/node/`;
* the **core** (`libkylindriver`) — `target/{release,debug}`, then
  `build/<slug>/{bin,lib}/`, then this package directory, exactly like the
  Python, Dart, Swift and Kotlin wrappers.

No module-location environment variable is read; callers may pass an exclusive
explicit core path for diagnostics.

The addon `dlopen`s the core, so swapping the core never relinks the addon, and
neither file carries an absolute build path.

## Use

```js
const { StorageClient, KylinDriverError } = require('@kylinlab/kylindriver');

const client = new StorageClient({ dataDir: '/var/app/kylindriver' });
const rows = client.providers();                   // all five chooser rows (§4.1)
const provider = client.connect({
    kind: 'webdav', label: 'Home NAS',
    endpoint: 'https://nas.example/dav/',
    username: 'alice', password: 'app-password',
});

provider.put('notes/today.md', '# hello');         // string, Buffer or Uint8Array
const text = provider.get('notes/today.md').toString('utf8');
const page = provider.list('notes/');              // the core's page, as-is
provider.delete('notes/today.md');
provider.sync();

try {
    provider.get('missing.md');
} catch (err) {
    if (err instanceof KylinDriverError) console.log(err.codeName); // KD_E_NOT_FOUND
}

provider.close();        // release the handle only: configuration and credentials stay
// provider.disconnect(); // — or delete both (destructive); the two are alternatives

client.close();          // releases every provider it still owns, then the client
```

`new StorageClient(config)` takes the ABI client config — `{ dataDir, intervalMs,
onReconnect, meteredOk, logLevel }` — and an omitted field keeps the core's own
default: a pass every 60 s, reconnect on, metered connections allowed, log level
Info (2), which is what the Python, Swift and Kotlin wrappers pass as well.
`intervalMs` is the one field a host would guess wrong: the core applies the
interval only when it is greater than zero, so `0` means "use the core default",
not "never run a pass".

`close()` and `disconnect()` are alternatives for one provider. `disconnect()`
frees the native handle on success *and* on failure, so the wrapper drops the id
before it checks the result, and any later call on that provider — including
`close()` — is refused with `provider is closed` rather than reaching a handle
the core already owns no more.

Calls are **synchronous and run on the calling thread**; the ABI is blocking by
design. A GUI host that cannot afford to block runs this module inside a
`worker_threads` worker and messages the results — see "Blocking calls" below.

iCloud goes through the CloudKit bridge and needs an entitled Apple build. A
bridge-less build lists the row and reports `available: false`; an entitled Apple
build reports whatever the runtime probe answers. Either way `providers()`
returns all five rows, and `PickProviderModel` renders an unavailable iCloud
disabled rather than hiding it.

## UI components

This wrapper ships the **state and the copy**, not widgets. Node proper has no
DOM, and a package that depended on React, Ink or an Electron preload could not
serve the others. The rules that §4.1 and §4.6 fix — which rows may be offered,
the honest iCloud wording (§3.12), the four card states, the plain-language error
line versus the core's technical message — are pure functions over the wire
values, so they are testable without any UI host and identical across toolkits.

### Chooser (§4.1)

```js
const { PickProviderModel } = require('@kylinlab/kylindriver');

const model = new PickProviderModel(client.providers(), currentKind, null);
const head = model.headText();   // { headline, intro, rows: [{ kind, title, descriptor, selected, current, enabled }] }
// Render head.rows, disable Continue while !model.canContinue, and on
// Continue connect model.selection.kind.
model.select(row);                   // either shape: a head.rows entry or a core row
```

### Status card (§4.6)

```js
const { StorageStatusController, statusCardText, statusDetailLines } = require('@kylinlab/kylindriver');

const controller = new StorageStatusController({
    onRetry: () => provider.sync(),
    onSignIn: () => startOAuth(),
});
controller.attach(client, { targetName: 'Home NAS' });

const { glyph, headline, subtitle } = statusCardText(controller.snapshot);
const expanded = statusDetailLines(controller.snapshot);   // target, pending, last sync, core line
```

`attach` seeds the card from `client.lastStatus()` and *publishes* what it seeds,
so a card that appears *after* a failure renders "Problem syncing" instead of a
false "All caught up", and a card re-bound to another client stops showing the
previous one's error line immediately rather than at its next event. A failing
`retry()` reverts the card to the problem state rather than wedging it on
"Syncing…". Attaching again releases the client that was attached before, so
re-binding a card needs no explicit `detach()` first.

Because every snapshot is replaced rather than patched, a renderer can compare
by identity:

```jsx
// React / Electron renderer — the whole host side is one listener.
function StorageStatusCard({ controller }) {
    const [snap, setSnap] = useState(controller.snapshot);
    useEffect(() => {
        const listener = (next) => setSnap(next);
        controller.addListener(listener);
        return () => controller.removeListener(listener);
    }, [controller]);
    const { glyph, headline, subtitle } = statusCardText(snap);
    return (
        <div className={`storage-card storage-card--${snap.status}`}>
            <span>{glyph}</span>
            <p><strong>{headline}</strong><br />{subtitle}</p>
            {snap.status === 'problem' && <button onClick={() => controller.retry()}>Try again</button>}
            {snap.status === 'sign_in_needed' && <button onClick={() => controller.onSignIn?.()}>Sign in</button>}
        </div>
    );
}
```

The same three strings drive a terminal row (`console.log(glyph, headline, '—', subtitle)`)
or a `document.createElement` skin; only the toolkit differs.

## Status events and thread safety

The core emits from its own sync worker thread, and a JS function may only be
called from the thread that owns the isolate. So the shim copies each
`kd_status_event` into a bounded per-client ring and hands it to the event loop
through a **threadsafe function**; `lib/status.js` therefore sees events on the
main thread, in enqueue order, never inside a native call.

* **The ring is bounded on purpose.** A UI only needs the newest state, so when
  64 events are already queued the newest is dropped rather than growing an
  unbounded queue on a thread that must never block; `kd_status_last` still holds
  the state and the next pass re-publishes it. The ring lives in the client slot
  rather than on the heap, because `napi_tsfn_abort` discards a pending queue
  without telling the producer and would leak every queued item.
* **`unsubscribe` is go-forward, not a barrier.** The core clones the sink before
  calling it, so an event whose pass had already started can still arrive. The
  shim lowers its `subscribed` flag *before* it calls the core, so such an event
  is dropped instead of queued for a host that asked to stop. The listener goes
  with it, so an item already in the queue is dropped rather than delivered. The
  queue itself is created once per client and released only by `clientFree`,
  after `kd_client_free` has joined the worker: a re-subscribe swaps the listener
  the queue resolves instead of touching the queue, because the core's worker may
  be inside `napi_call_threadsafe_function` at that moment and releasing a queue
  no caller holds a reference to is what the documented rule forbids.
* **No wrapper-side locking is needed.** One isolate runs one script at a time,
  so the JVM hazards the Kotlin wrapper guards with counted in-flight gates and
  structural source assertions do not exist here. What a single thread *can*
  still get wrong — a handle used after release, a provider id shared across
  clients, a close that re-enters itself from a status callback — is guarded in
  the shim and tested behaviourally in `test/test-handle-protocol.js`. The
  asymmetry with the Kotlin suite is deliberate, not an omission.
* **Handle ids are never recycled.** JS holds an integer handle, not a pointer:
  the shim draws one from a monotonic counter and never reissues it, so a stale
  or forged value gets `KD_E_INVALID_ARG` instead of naming whichever client took
  the freed slot. The ring mutex is likewise initialised once per process and
  never destroyed — `pthread_once` guards it, because `Init` runs once per env
  while the slots are process-wide — since an aborted queue may still deliver one
  item.

### Blocking calls

`kd_put`/`kd_get`/`kd_list` block the calling thread. On a Node host that means:

* **CLI or server worker** — call them directly; blocking the thread is the point.
* **Electron renderer / main, or any UI loop** — run this module in a
  `worker_threads` worker and post the results back:

  ```js
  // storage.worker.js
  const { parentPort, workerData } = require('node:worker_threads');
  const { StorageClient } = require('@kylinlab/kylindriver');
  const client = new StorageClient(workerData.config);
  // The one provider this worker serves. `connect` blocks as well, so it runs
  // here rather than in the request handler.
  const provider = client.connect(workerData.connect);
  const handle = (msg) => provider.get(msg.path);
  parentPort.on('message', (msg) => {
      try {
          parentPort.postMessage({ id: msg.id, ok: true, value: handle(msg) });
      } catch (err) {
          parentPort.postMessage({ id: msg.id, ok: false, codeName: err.codeName, message: err.message });
      }
  });
  ```

  Each worker has its own isolate and its own `napi_env`, so the status callback
  fires on that worker's event loop and a listener is resolved against that
  worker. The handle tables and the `dlopen`ed core are **process-wide** though:
  `Init` runs once per env, but the statics behind it are shared by every env in
  the process. Handles are therefore unique across workers and each table
  mutation takes a mutex, so two workers cannot claim one slot or lose a counter
  increment. A client still belongs to the worker that created it — keep calling
  it there. A status-driven UI subscribes inside the worker and posts snapshots to
  the renderer.

The wrapper does not do this for you: adding `napi_create_async_work` would put
scheduling policy — a wrapper concern per tech_design §3.8's zero-compute rule —
inside the shim.

## Test

```sh
sh wrappers/node/test.sh

# make a missing/incompatible library a failure instead of a skip:
KYLINDRIVER_REQUIRE_LIBRARY=1 sh wrappers/node/test.sh
```

55 cases in three groups:

* **state and copy** (24) — the §4.6 mapping, card wording, expanded rows, lock
  glyph, `formatSyncTime`, retry, listeners, snapshots, `attach` seeding, and the
  §4.1 selection rules. No native library needed, so they run on a bare checkout.
* **handle protocol** (21) — handle lifetime through the shim: id isolation
  across two clients, `close()` after `disconnect()`, a foreign provider id, a
  handle reissued to nobody after its slot is refilled, empty payloads, a typed
  array wider than one byte, non-payload arguments, the status subscription
  lifecycle (subscribe, re-subscribe, a re-subscribe from inside a callback,
  unsubscribe, no delivery after `close()`)
  and close-from-callback re-entrancy, plus three `worker_threads` workers opening
  the module at once.
* **integration** (10) — the real dylib through the shim against a loopback
  WebDAV stub (`test/webdav-stub.js`, the same server contract as the Python,
  Swift and Kotlin stubs): the five operations, unicode and nested paths, a
  200 KiB document that exercises the read-growth loop, the
  shared golden corpus from `test/case_lists/core.json`, typed errors, the vault
  envelope as the server sees it, the five chooser rows including iCloud with
  its runtime `available` flag, the status stream delivered on the event loop, and
  two clients in one process. They skip when the library is absent.

The stub runs in a **child process** (`test/webdav-server-process.js`): a core
call blocks the calling thread, so an in-process server would have no thread
left to answer with. Every read of it is therefore awaited.

`KYLINDRIVER_CRED_STORE=memory` is exported by `test.sh`, so the throwaway
WebDAV password never reaches the OS keychain.

## Notes and limits

* **Why a hand-written shim instead of `napi-rs`.** `README.md` used to describe
  the Node consumer surface as a "napi-rs package". `napi-rs` needs `node-gyp` or
  `napi build` plus a crates.io fetch, and this task's rules forbid
  network-dependent build prerequisites; the N-API headers that ship with Node
  and the plain C ABI are enough on their own, and a single-file C shim mirrors
  the four wrappers that already exist. That surface table now says "N-API binding
  over the dylib"; the packaging question (an npm tarball with prebuilt `.node`
  per platform) belongs to the release tasks, not here.
* **npm packaging is deferred.** `package.json` is ready (`main`, `exports`,
  `engines.node >= 20`, zero dependencies), but publishing, per-platform
  prebuilds and optional dependencies are TASK-501/TASK-502 work.
* **`napi_create_buffer_copy` is not used.** The shim creates the Buffer with
  `napi_create_buffer` and copies into it: one checked call, and the zero-length
  case can be treated explicitly instead of relying on a copy helper's contract.
* **Reads grow, listings retry.** `kd_get`/`kd_list` report the length they need
  when the first buffer is too small, so the shim reads again into a bigger one.
  A document is capped at 1 GiB (`KD_MAX_GET`) because the core re-runs the whole
  read on every attempt and a value that grows between the read and the copy
  would otherwise loop for ever; a listing is not capped, since the core always
  returns `next: None` and there is no page to fall back on. It is retried up to
  three times instead.
* **The repo gate does not run this suite.** `python3 scripts/build.py test`
  covers the core, the header and the Python wrapper; a job that cares about the
  Node suite has to run `test.sh` itself. TASK-407 (the conformance harness) is
  what puts every language runner behind `build.py test`.
