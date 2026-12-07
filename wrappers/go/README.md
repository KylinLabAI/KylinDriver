# KylinDriver — Go wrapper

A thin Go package over the KylinDriver C ABI (`libkylindriver`), plus the two
headless UI bindings the SDK documents:

- `PickProviderModel` — the storage chooser (`ui_design` §4.1): rows, selection,
  Continue/Cancel, and the honest iCloud wording (§3.12).
- `StatusController` + `StatusCardText` / `StatusDetailLines` — the inline
  persistent indicator (§4.6) and its expanded detail row.

The wrapper owns marshalling and presentation state only. Every byte of real
work — connectors, the offline queue, encryption, the level of agreement the
core enforces on downloads — stays in the core, and this package makes no
decisions the core did not already make (§3.8).

## Which layer

| You need | Use |
| --- | --- |
| Storage, provider choice, the status card, and the chooser | this package (`cgo`) |
| Only the raw ABI (your own FFI, another language) | `build/include/kylindriver.h` + the prebuilt library |

This package is `cgo`, not `cgo`-free: the core is delivered as prebuilt
os-arch binaries, and a pure-Go wrapper would have to reimplement the ABI.

## Requirements

- Go 1.22 or newer with `CGO_ENABLED=1` and a working C toolchain.
- The core artifacts, produced by the repo build entry:
  `build/include/kylindriver.h` and
  `build/<os-arch>/<config>/lib/libkylindriver.{dylib,so}` (the packaged
  `lib/` directory is the same place). Point `CGO_LDFLAGS` at that `lib/`.

`test.sh` runs `python3 scripts/build.py build` once when either artifact is
missing, and links the test binary with `-Wl,-rpath` against a temporary bundle
so it finds the library without touching a system path.

## Quick start

```go
package main

import (
	"log"

	kylindriver "github.com/KylinLab/KylinDriver/wrappers/go"
)

func main() {
	config := kylindriver.DefaultConfig("/var/lib/myapp/kylindriver")
	config.IntervalMs = 60_000 // also the default; the core ignores 0 and keeps 60_000

	client, err := kylindriver.NewClient(config)
	if err != nil {
		log.Fatal(err)
	}
	defer client.Close() // joins the sync worker

	provider, err := client.Connect(kylindriver.ConnectRequest{
		Kind:     "webdav",
		Label:    "Home NAS",
		Endpoint: "https://nas.example.com/dav/",
		Username: "alice",
		Password: "app-password",
	})
	if err != nil {
		log.Fatal(err)
	}

	if err := provider.Put("notes/hello.txt", []byte("hello\n")); err != nil {
		log.Fatal(err)
	}
	// The put is durable locally; the sync worker uploads it. Sync requests a
	// pass now instead of waiting for the interval.
	if err := provider.Sync(kylindriver.SyncOptions{}); err != nil {
		log.Fatal(err)
	}

	data, err := provider.Get("notes/hello.txt") // downloads on a cache miss
	if err != nil {
		log.Fatal(err)
	}
	log.Printf("%d bytes", len(data))
}
```

`DefaultConfig` carries the same defaults `ClientConfig::new` uses
(`interval 60_000 ms`, `on_reconnect true`, `metered_ok true`, `log_level 2`), so
a host that only wants a data directory does not accidentally opt out of them.
A literal `Config` is taken exactly as written except for `IntervalMs`: the core
applies `interval_ms` only when it is greater than zero, so a zero leaves its own
60_000 default in place rather than disabling the periodic pass.

Failures are typed:

```go
var kdErr *kylindriver.Error
if errors.As(err, &kdErr) {
	log.Printf("%s (%s)", kdErr.Message, kdErr.Code.Name())
}
if errors.Is(err, kylindriver.ErrAuthRequired) {
	// A pass cannot fix this one: the host has to run the sign-in flow.
}
```

## Status card

```go
controller := kylindriver.NewStatusController(kylindriver.StatusControllerOptions{
	TargetName: "Home NAS",
	OnRetry:    func() error { return provider.Sync(kylindriver.SyncOptions{}) },
	OnSignIn:   func() error { return startOAuth(client) },
})
// The card's two buttons: Retry (a sync pass) and SignIn (the OAuth flow).
bindRetryButton(controller.Retry)
bindSignInButton(controller.SignIn)
listenerID := controller.AddListener(func(snapshot kylindriver.Snapshot) {
	// Marshal to the UI thread here; the callback may run on the client's
	// dispatcher goroutine.
	text := kylindriver.StatusCardText(snapshot)
	render(text.Glyph, text.Headline, text.Subtitle)
	for _, line := range kylindriver.StatusDetailLines(snapshot) {
		renderDetailLine(line)
	}
})
if err := controller.Attach(client); err != nil {
	log.Fatal(err)
}
defer controller.RemoveListener(listenerID) // ids, not function values: two
// closures from the same literal are not distinguishable by pointer.
```

`Attach` subscribes and seeds the card from the event the core retained
(`kd_status_last`); with no event worth showing it publishes a clean idle
baseline, so a re-bind never keeps the previous client's error on screen.
`Detach` unsubscribes and publishes that same baseline.

The wording is the shared §4.6 table: the core's own message (URLs, "access
token expired") is technical, so it only ever appears as the last
`StatusDetailLines` entry — never as the headline or subtitle.

## Chooser

```go
rows, err := client.Providers() // `available` is the runtime probe result
if err != nil {
	log.Fatal(err)
}
model := kylindriver.NewPickProviderModel(rows, "webdav")
head := model.Head() // headline, intro, and one row per compiled-in provider

if ok := model.Select(head.Rows[0]); !ok {
	// An unavailable connector is not selectable: connecting could only fail.
}
if model.CanContinue() {
	chosen, _ := model.Selection()
	// chosen.Kind / chosen.DisplayName
}
```

`Head().Rows` carry `Kind` so a host that keeps only what it drew can hand that
same row back to `Select`. `Select` resolves the kind against the model's own
rows rather than trusting the row's `Enabled` flag, so a row from a stale render
cannot be picked once its connector has gone away.

## Threading and ownership

- `Client` owns its sync worker; `Close` calls `kd_client_free`, which joins it.
  After `Close` every method returns `ErrClosed` instead of touching a freed
  handle. `ErrClosed` carries its own code (`KD_E_CLOSED`), so it is not
  mistaken for the core's `KD_E_INVALID_ARG`.
- A native call runs inside a counted in-flight gate, and `Close` (on the client)
  and `Close`/`Remove` (on a provider) wait for that count to drain before freeing
  the handle, so a call racing a close on another goroutine cannot turn into a
  use-after-free inside `kd_put`. The lock is never held across a *counted* native
  call (`kd_status_subscribe`/`unsubscribe` do hold it, which is safe because those
  calls neither re-enter Go nor block on the join): `kd_client_free` joins the sync
  worker, so holding the lock there would deadlock the join. Lock order is always
  client then provider, so the two gates cannot deadlock each other.
- Status events cross into Go on the core's worker thread. The trampoline only
  copies the event into a 64-slot channel and returns; the user handler runs on
  a dispatcher goroutine, in enqueue order. A handler may therefore call
  `Retry`, `Detach` or `Close` without deadlocking against the pass it reports.
- If the handler falls more than 64 events behind, events are dropped rather
  than blocking the core's worker. `LastStatus()` always returns the newest
  event, and the card is a state display, not a log. `OffStatus()` drains what
  the queue still holds, so a later subscriber cannot inherit stale events.
- `StatusController` commits under its lock and delivers through one loop, so a
  concurrent publisher cannot lose a snapshot and a listener is handed the
  newest committed state. A listener that updates the controller is served by
  that same loop rather than by recursion.
- One client has at most one status subscription (`kd_status_subscribe` is a
  single slot). `Attach` releases the previous subscription first, so one
  controller cannot silently keep two clients feeding it.
- A `Provider` is owned by its client: closing the client releases the providers
  it still owns. `Remove` deletes the configuration and credentials, and the
  core frees the handle on success *and* failure — the wrapper drops its pointer
  before checking the result so a returning error cannot leave a dangling one.

## Testing

`test.sh` also exports `KYLINDRIVER_CRED_STORE=memory`: the tests connect a
throwaway WebDAV provider, and over the C ABI there is no other lever — without
it the test password would be written into the developer's real OS keychain,
which every other wrapper suite in this repo prevents.

```sh
sh wrappers/go/test.sh          # gofmt, go vet, then the tests
sh wrappers/go/test.sh -run Integration -v
```

The suite is 25 tests: 15 model-only ones (code names, the §4.6 wording table,
the event-to-state mapping, controller publishing/retry/sign-in/detach/listener
handling and delivery ordering, card text, detail lines, chooser rows and
selection) and 10 that need the real core — 6 against the shared WebDAV stub (the
put/get/list/delete round trip, the 200 KiB payload, status delivery, detach,
provider remove, and the provider Close-vs-in-flight drain), and 4 that build a
client but need no stub (the client Close-vs-in-flight drain, closed-handle
reuse, version plus the provider table, and the attach test). The two
close-vs-in-flight tests park a counted call through a test-only hook and fail if
the drain is removed, so the gate is a failable guarantee rather than a comment.

The integration tests start the same in-memory WebDAV stub the Python wrapper
uses (`wrappers/python/tests/webdav_server.py`) as a child process, so one
server definition covers both wrappers. They cover the put/get round trip, the
listing, unicode and nested paths, a 200 KiB payload (so the ask-for-length then
read path is exercised with a buffer far larger than a single page), a second
client in a fresh data directory
downloading what the first one uploaded (which is what proves the pass really
uploaded it), a status event reaching the controller, detach actually stopping
delivery, and `Remove`.

## Known limits

- `List` returns one page: the core always answers `next: null`, so `ListPage.Next`
  is empty by contract rather than by accident.
- `OAuthStart` is the ABI's two-step capacity protocol (ask for the length, then
  the URL); it is not retried more than once because the URL is stable between
  the two calls.
- `OnSignIn` / `SignIn` is separate from `OnRetry` / `Retry` because a sync pass
  can only fail again with `auth_required`; only the OAuth flow can fix it. A
  sign-in that fails to *start* publishes the problem state, while the flow
  itself reports back through a status event.
- `wrappers/go/test.sh` is not wired into `scripts/build.py test` / CI, exactly
  like the Node, Swift, Kotlin and Dart suites: the repo gate does not run a Go
  toolchain.
- Events dropped after 64 queued deliveries are not replayed. A host that needs
  every event must call `LastStatus` or pace its handler.
