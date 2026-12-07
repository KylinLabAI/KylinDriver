# KylinDriver — Python

Thin `ctypes` binding over the `libkylindriver` C ABI. The package marshals
arguments and maps `kd_result` codes to `KylinDriverError`; storage, sync,
conflict resolution, and encryption stay in the Rust core.

## Scope: headless binding

Python is a **headless** binding by design. It targets servers, CLI tools and
worker processes rather than a GUI toolkit, so it ships the data the UI layers
need — `client.providers()` for the chooser rows and `client.on_status()` for
the status stream — but no `pickProvider()` dialog and no `StorageStatusCard`
widget; render those in the host app (tkinter, Qt, a web UI, …). The Dart, Swift
and Kotlin bindings carry the ready-made widgets instead.

## Requirements

- Python 3.11+
- A `libkylindriver` binary: `kylindriver.dll` (Windows),
  `libkylindriver.so` (Linux), or `libkylindriver.dylib` (macOS)

## Library discovery

The loader checks app-owned paths only, in order:

1. `<repo>/build/<os-arch>/<config>/{bin,lib}/` and its staged slice
2. `<repo>/target/release/` and `<repo>/target/debug/`
3. The `kylindriver/` package directory and its parent

No module-location environment variable is read; a wrong explicit path passed
by a caller fails closed.

Build the core first:

```bash
python scripts/build.py build
```

## Usage

```python
from kylindriver import Client, KylinDriverError

with Client("./data", interval_ms=60_000) as client:
    print(client.providers())          # chooser rows

    provider = client.connect(
        "webdav",
        label="Home NAS",
        endpoint="https://nas.example/dav/",
        username="alice",
        password="app-password",
    )

    provider.put("notes/today.md", b"hello")
    print(provider.get("notes/today.md"))   # b"hello" (local-first)

    page = provider.list("notes")
    print(page["items"])

    provider.sync()                    # request a sync pass now
    print(client.queue_stats())        # (pending, oldest_ms)

    provider.delete("notes/today.md")
```

`put` returns after the local write; the sync worker uploads in the
background. `get` reads the local cache and only downloads on a miss.

### Errors

Every failure raises `KylinDriverError` with `.code` (the `kd_result` value),
`.name` (for example `KD_E_INVALID_ARG`), and `.message`:

```python
try:
    provider.put("../escape", b"x")
except KylinDriverError as err:
    assert err.name == "KD_E_INVALID_ARG"
```

### Status stream

```python
client.on_status(lambda event: print(event["state"], event["pending"]))
```

The callback may run on the core's worker thread; keep it short and
thread-safe. `client.off_status()` unsubscribes.

### Privacy lock

```python
provider.vault_enable("correct horse")
provider.put("secret.txt", b"top secret")
assert provider.get("secret.txt") == b"top secret"
provider.vault_disable("correct horse")
```

With the lock enabled, the provider only ever receives ciphertext.

### OAuth providers

```python
url = client.oauth_start("google_drive")
print("Open:", url)
client.oauth_complete(redirect_url)   # loopback or custom-scheme callback
provider = client.connect("google_drive")   # attaches the pending tokens
```

`oauth_complete` persists the tokens in the secure store under a one-shot
pending reference, so a crash before `connect` does not lose the authorization.
`connect` moves them onto the new provider and clears the pending key.

### Provider lifecycle

`provider.close()` (also run by `Client.close()` / the context manager)
releases the handle only; the provider configuration and its credentials stay
in place for the next run. Call `provider.remove()` to delete the provider and
its stored credentials explicitly.

## Tests

```bash
python scripts/build.py build
python -m unittest discover -s wrappers/python/tests -v
```

The suite starts a loopback WebDAV server and exercises put/get/list/delete,
unicode paths, typed errors, the status callback, and the privacy lock.
Set `KYLINDRIVER_CRED_STORE=memory` when no OS secure store is available
(headless CI does this automatically).
