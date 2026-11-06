# dart_with_wrapper

Reference Flutter app for the [`kylindriver`](../../wrappers/dart) wrapper. It
shows the two copy-paste components a host app actually needs — the
`pickProvider()` storage chooser and the `StorageStatusCard` sync indicator —
wired to a live `StorageClient`.

The app never re-implements storage or sync: it marshals five calls across FFI
and lets the Rust core do the work. That is the whole integration contract.

## Prerequisites

- Flutter 3.47.x (Dart 3.13.x).
- A built core library. From the repository root:

  ```bash
  python scripts/build.py build
  ```

  The wrapper resolves the library from `KYLINDRIVER_LIBRARY`, then
  `target/release`, then `build/<os-arch>/release/lib` (see the wrapper README).

## Run

```bash
cd examples/dart_with_wrapper
flutter pub get

# Windows: point the wrapper at the core if it is not in a default location.
flutter run -d windows
```

Set `KYLINDRIVER_DATA` to choose where the local-first database lives
(defaults to `./kd-data`).

## Test

```bash
flutter test
```

The widget test runs without the native library: it injects rows and an
unattached `StorageStatusController`, then exercises the chooser → row → status
card path.

## What it demonstrates

```dart
final client = StorageClient.open(dataDir: './kd-data');
final status = StorageStatusController()..attach(client);
runApp(KylinDriverExampleApp(rows: client.providers(), status: status, client: client));
```

- `client.providers()` — only the connectors compiled into this build.
- `pickProvider(context, rows: rows)` — honest copy for iCloud, unavailable
  rows stay disabled, "Continue" enables after a selection.
- `client.connect(kind:, label:, endpoint:, username:, password:)` — the app
  shows the WebDAV form because WebDAV is the connector that takes plain
  credentials; OAuth connectors run their own browser flow in the core.
- `provider.sync()` — wakes the sync worker; progress and problems land on the
  status card.

For the wrapper-free lane (`dart:ffi` straight against the C ABI), see
[`dart_with_core`](../dart_with_core).
