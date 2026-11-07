# KylinDriver — Kotlin / JVM wrapper

Thin JVM binding over the `libkylindriver` C ABI through a small JNI shim, plus
the two UI components from `docs/engineering/ui_design.md`: the `pickProvider()`
storage chooser (§4.1) and the `StorageStatusCard` sync indicator (§4.6). All
storage, sync, conflict and crypto behaviour lives in the Rust core; this
package only marshals across the ABI and owns the presentation state.

The binding is deliberately **Gradle-free and third-party-free**: `build.sh`
calls `cc` and the `kotlinc` already on the machine, and the produced
`kylindriver.jar` contains only this package. The host still has to put
**`kotlin-stdlib` (1.9+)** on the classpath — an Android app already ships it, and
on a plain JVM it is `$KOTLIN_HOME/lib/kotlin-stdlib.jar` beside
`kylindriver.jar`. The library jar deliberately does not embed the stdlib, so it
cannot shadow the host's own version; `test.sh` builds its own jar with
`-include-runtime` because the suite has to run from a single file.
Without the stdlib the very first touch of the package fails with
`NoClassDefFoundError: kotlin/…`, so check the classpath before the shim.

## Layout

| File | Role |
| --- | --- |
| `native/kylindriver_jni.c` | The JNI shim: `dlopen`s `libkylindriver`, resolves every entry point once, and carries the status trampoline into `StatusBridge`. |
| `src/main/kotlin/…/KylinDriverNative.kt` | The `external` surface, the two library lookups, and `StatusBridge` (the callback target). |
| `src/main/kotlin/…/KdCode.kt` | `kd_result` table (§3.8), `KylinDriverException`, `StatusEvent` (§3.10). |
| `src/main/kotlin/…/Json.kt` | Minimal JSON reader for `kd_list`'s page payload — no parser dependency. |
| `src/main/kotlin/…/StorageClient.kt` | `StorageClient` / `Provider` facade — the JVM twin of `wrappers/python`, `wrappers/dart` and `wrappers/swift`. |
| `src/main/kotlin/…/Status.kt` | §3.10 → §4.6 mapping and `StorageStatusController`. |
| `src/main/kotlin/…/PickProvider.kt` | `providerDescriptor` / `providerTitle` / `PickProviderModel` (usable rows only, honest iCloud wording). |
| `src/main/kotlin/…/StorageStatusCard.kt` | `StatusCardText` + the expanded detail lines (idle / syncing / problem / sign-in). |

## Build

```sh
python3 scripts/build.py build            # the core, once — release or --debug
sh wrappers/kotlin/build.sh               # the shim + kylindriver.jar
```

The Kotlin side then needs exactly `java -cp
"wrappers/kotlin/build/kotlin/kylindriver.jar:$KOTLIN_HOME/lib/kotlin-stdlib.jar"`;
the two native libraries it loads are resolved as described below.

`build.sh` needs a **JDK** (for `jni.h`), not a JRE: set `JAVA_HOME` if
`java` on the `PATH` is a JRE. When `JAVA_HOME` is unset it asks
`/usr/libexec/java_home` first (macOS resolves `java` to a stub whose directory
walk lands on `/`) and only then walks up from `command -v java`. The generated
`build/include/kylindriver.h` is a compile-time prerequisite, and `/build/` is
git-ignored, so a clean clone fails until the
repo build entry has run once. Nothing from `build/` is checked in —
the header is always regenerated from the Rust sources.

Two libraries are resolved at run time:

* the **shim** (`libkylindriver_jni`) — `KYLINDRIVER_JNI_LIBRARY` or
  `-Dkylindriver.jni.library=`, then `build/jni/` and `build/native/` walking up
  from the working directory, then `java.library.path`; when no file is found it
  falls back to `System.loadLibrary("kylindriver_jni")`, and only then reports
  the paths it searched;
* the **core** (`libkylindriver`) — `KYLINDRIVER_LIBRARY`, then
  `target/{release,debug}`, then `build/<slug>/`, then the platform loader path,
  exactly like the Python, Dart and Swift wrappers.

An Android host therefore packages both `.so` files in its `jniLibs` source set
(`jni/` inside an `.aar`) and the `System.loadLibrary` fallback resolves them;
nothing else about this wrapper changes.

### Android AAR

`build.sh` packages the AAR too when `KYLINDRIVER_ANDROID_NDK` points at an NDK
r23+ install:

```sh
python3 scripts/build.py build --platform android-arm64 --lang rust --allow-cross
KYLINDRIVER_ANDROID_NDK="$ANDROID_NDK_HOME" sh wrappers/kotlin/build.sh
```

The result `build/kotlin/android/kylindriver.aar` carries `classes.jar`, a
minimal `AndroidManifest.xml`, and
`jni/arm64-v8a/{libkylindriver_jni.so,libkylindriver.so}`. The shim is
compiled with the NDK's `aarch64-linux-android21-clang` (API 21+);
`KYLINDRIVER_ANDROID_CONFIG` selects which staged core config is packaged
(default `release`). `wrappers/kotlin/build.sh` still needs `kotlinc` for the
`classes.jar`, so the row runs on a macOS/Linux host with the Kotlin CLI.

## Use

```kotlin
import io.kylinlab.kylindriver.StorageClient

val client = StorageClient(dataDir = dataDir.path)
val rows = client.providers()                          // usable chooser rows (§4.1)
val provider = client.connect(
    kind = "webdav", label = "Home NAS",
    endpoint = "https://nas.example/dav/",
    username = "alice", password = "app-password",
)
provider.put("notes/today.md", "# hello")
val text = String(provider.get("notes/today.md"), Charsets.UTF_8)
provider.sync()

provider.close()   // release the handle only: the configuration and credentials stay
// — or, on a provider that is still open, delete both:
provider.remove()

client.close()     // closes every still-open provider, then frees the client
```

`close()` and `remove()` are alternatives for one provider: `remove()` after
`close()` is refused with `KdCode.INVALID_ARG`, because the handle it would have
deleted is already gone.

`StorageClient.errorText(code)` returns the core's own wording for a `KdCode`
value (an empty string for a code this core does not know), and
`StorageClient.coreVersion()` returns the packed ABI version, so a host UI and
the core log never disagree.

iCloud goes through the CloudKit bridge and needs an entitled Apple build.
There is no such bridge on a JVM host, so the row never appears in
`providers()` and `connect("icloud")` throws `KdCode.PROVIDER_UNAVAILABLE` — the
core never half-connects.

## UI components

This wrapper ships the **state and the copy**, not widgets: the JVM has no
single UI toolkit (Compose, Android Views, Swing), and a jar that depends on one
of them cannot serve the others. The rules that §4.1 and §4.6 fix — which rows
may be offered, the honest iCloud wording (§3.12), the four card states, the
plain-language error line versus the core's technical message — are functions
over the wire values, tested without any UI host.

### Chooser (§4.1)

```kotlin
val model = PickProviderModel(rows = client.providers(), currentKind = current?.kind)
// Render: providerTitle(row) + providerDescriptor(row.kind), a "currently saving
// here" badge where model.isCurrent(row), Cancel, and Continue enabled iff
// model.canContinue. On Continue: model.selection!! -> client.connect(...).
```

### Status card (§4.6)

```kotlin
val status = StorageStatusController()
status.attach(client, targetName = "Home NAS", onRetry = { provider.sync() })

val text = StatusCardText.make(status.snapshot)     // glyph, headline, subtitle
val expanded = statusDetailLines(status.snapshot)   // target, pending, last sync, core line
```

`attach` seeds the card from `client.lastStatus()` and *publishes* what it seeds,
so a card that appears *after* a failure renders "Problem syncing" instead of a
false "All caught up", and a card re-bound to another client stops showing the
previous one's error line immediately rather than at its next event. A failing
`retry()` reverts the card to the problem state rather than wedging it on
"Syncing…". Attaching again releases the client that was attached before, so
re-binding a card to another client needs no explicit `detach()` first.

Rendered with Compose, the whole host side is one listener plus a thread hop:

```kotlin
@Composable
fun StorageStatusCard(controller: StorageStatusController, modifier: Modifier = Modifier) {
    val view = LocalView.current
    var snapshot by remember(controller) { mutableStateOf(controller.snapshot) }
    DisposableEffect(controller) {
        val listener = StorageStatusController.Listener { next -> view.post { snapshot = next } }
        controller.addListener(listener)
        onDispose { controller.removeListener(listener) }
    }
    val text = StatusCardText.make(snapshot)
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        Text(text.glyph)
        Column { Text(text.headline); Text(text.subtitle, style = MaterialTheme.typography.bodySmall) }
        when (snapshot.status) {
            StorageUiStatus.PROBLEM -> Button(
                onClick = { Thread { controller.retry() }.start() },
                enabled = controller.onRetry != null,
            ) { Text("Try again") }
            StorageUiStatus.SIGN_IN_NEEDED -> Button(
                onClick = { controller.onSignIn?.invoke() },
                enabled = controller.onSignIn != null,
            ) { Text("Sign in") }
            else -> {}
        }
    }
}
```

`retry()` calls the action synchronously, but the action is usually just a
request: `provider.sync()` hands the pass to the core's worker and returns, so a
plain `onClick = { controller.retry() }` is safe on the UI thread. Move `retry()`
to a background thread only when `onRetry` does blocking work of its own (an OAuth
round trip, a dialog) — the snippet above starts a thread so it stays correct for
both kinds of action. On Compose Desktop replace `view.post` with
`SwingUtilities.invokeLater`.

### Status events

The core fires the status callback on its sync worker thread; `StatusBridge`
copies the struct into a `StatusEvent` before returning, so the object stays
valid after the native call. A failed pass always ends with a terminal event
(`ERROR` or `AUTH_REQUIRED`), which is what keeps the card's "Try again"
affordance honest.

`onStatus` / `offStatus` only subscribe and unsubscribe. The callback context is
created with the client and never replaced, so a resubscribe only swaps the
listener slot (under the shim's own mutex) and two concurrent `onStatus()` calls
cannot each allocate a context and free only one. The trampoline lives until
`close()`, which frees the client first (`kd_client_free` joins the sync worker,
so no native call can still be inside it) and then releases the context.

Because of that join: **never call `close()` or `Provider.remove()` from inside
a status handler.** The wrapper enforces it — `close()` and `remove()` throw
`KdCode.INVALID_ARG` when the calling thread is executing a callback — instead
of letting the core skip the join and free a client under a live frame. Hand the
work to another thread first (which is what `StorageStatusController` does: it
never touches native handles from the callback).

### Thread safety

Handles are gated, not just locked. Every native call runs inside a counted
in-flight gate on both the client and the provider, and `close()` / `remove()`
wait for that count to drain before freeing the handle — so a background `put`
racing a `close()` cannot turn into a use-after-free inside `kd_put`. The locks
are never held across a native call: `kd_client_free` joins the sync worker,
whose status callback re-enters this class.

The registry that `close()` walks to release providers is a plain list, so
`connect()`, `Provider.close()` / `remove()` and the teardown swap all mutate it
under the same lock: a counter is not mutual exclusion, and two concurrent
connects would otherwise lose registrations (a leaked native handle) or throw
inside `ArrayList`. The in-flight count is what keeps `close()` from missing a
provider that registered while it was draining.

`StorageStatusController` is toolkit-neutral: `snapshot` is readable from any
thread, and listeners run on the thread that produced the event (the core's
worker), so a UI host hops — as in the Compose snippet above. `client` /
`subscribed` are volatile for that read-only path, but `attach()` and `detach()`
are serialized on a separate `lifecycle` lock: reading the two flags one after
the other is a check-then-act, and a `detach()` that interleaved with an
`attach()` would otherwise unsubscribe the *new* client, leave the old one
delivering forever, and then see a stale `client == null` and skip the
unsubscribe it was written to perform. `lifecycle` is held across
`kd_status_subscribe` / `kd_status_unsubscribe` — safe because neither waits for
an in-flight callback (the trampoline drops its own mutex before dispatching, and
unsubscribe only swaps the sink) — and the order is always `lifecycle` then the
listener lock, never the reverse, which is why `publish()` delivers outside the
lock.

## Test

```sh
sh wrappers/kotlin/test.sh

# make a missing/incompatible library a failure instead of a skip:
KYLINDRIVER_REQUIRE_LIBRARY=1 sh wrappers/kotlin/test.sh
```

46 cases in three groups:

* **state and copy** (23) — the §4.6 mapping, card wording, expanded rows,
  retry, listeners, and the §4.1 selection rules. No native library needed, so
  they run on a bare checkout.
* **structural guards** (2) — two invariants that cannot be shown behaviourally.
  (a) every mutation of the provider registry in `StorageClient.kt` sits inside
  one `gate.lock()…gate.unlock()` section — a mutation between two sections is
  rejected, not just one with no lock at all, and the check covers the whole
  class body including the property/`init` block, with comments removed first —
  `//`, one-line `/* */` and multi-line blocks alike — so a lock cannot be faked
  from inside a comment: the race itself is invisible to a test
  because the hazard window inside `ArrayList.add` is nanoseconds while the
  native call in front of it is milliseconds, and an unguarded `register()` was
  verified to slip past the stress case below three out of three times. (b) the
  status callback context is a `val` assigned only inside the constructor's
  `init` — the lazy allocate-and-write-back that made two concurrent
  `onStatus()` calls leak a context is exactly what this rejects. Both read the
  source, so a rename or a move into a helper has to update them on purpose.
* **integration** (21) — the real dylib through the JNI shim against a loopback
  WebDAV stub (`src/test/…/WebDavStub.kt`, the same server contract as the
  Python and Swift stubs, built on `com.sun.net.httpserver`): the five ops,
  unicode and empty payloads, typed errors, the status stream (20 sequential and
  20 concurrent resubscribes still delivering to the current listener),
  `providers()`
  filtering, handle lifetime (both in-flight gates, and `close()`/`remove()`
  refused from a handler), 128 concurrent connects and provider closes keeping
  the registry tally exact, the controller against a real pass, a controller
  re-bound to a second client proving the first one stops delivering, and an
  iCloud connect attempt. They report `SKIP` when the library is absent.

`KYLINDRIVER_CRED_STORE=memory` is exported by `test.sh`, so the throwaway
WebDAV password never reaches the OS keychain.

The repo gate (`python3 scripts/build.py test`) does not shell out to `kotlinc`,
so a job that cares about this suite has to run `test.sh` itself; `scripts/build.py`
remains the gate for the core and the header these files are built against.
