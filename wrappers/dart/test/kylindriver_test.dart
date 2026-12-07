// Headless `flutter test` suite for the Dart wrapper.
//
// Two halves:
//   1. Pure UI/logic tests that need no native library (status mapping, the
//      chooser wording rules, both widget trees).
//   2. FFI smoke tests against the built `libkylindriver` — skipped (with a
//      reason) when the library is absent, so `flutter analyze`/`flutter test`
//      stay green on a checkout without a build and exercise the real core
//      when one is present.

import 'dart:async';
import 'dart:io';
import 'dart:isolate';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:kylindriver/kylindriver.dart';

String _libName() => Platform.isMacOS
    ? 'libkylindriver.dylib'
    : Platform.isWindows
        ? 'kylindriver.dll'
        : 'libkylindriver.so';

bool get _nativePresent {
  for (final p in [
    '../../target/debug/${_libName()}',
    '../../target/release/${_libName()}',
    'target/debug/${_libName()}',
    'target/release/${_libName()}',
  ]) {
    if (File(p).existsSync()) return true;
  }
  for (final build in [Directory('../../build'), Directory('build')]) {
    if (!build.existsSync()) continue;
    for (final slice in build.listSync().whereType<Directory>()) {
      if (File('${slice.path}/release/lib/${_libName()}').existsSync()) return true;
      if (File('${slice.path}/debug/lib/${_libName()}').existsSync()) return true;
    }
  }
  return false;
}

// The kinds the core actually compiles in (connector/mod.rs KINDS). Kept here
// so a future kind rename fails this suite rather than silently blanking a row.
const _coreKinds = ['webdav', 'google_drive', 'onedrive', 'huawei_drive', 'icloud'];

StatusEvent _ev(int kind, {int pending = 0, String message = ''}) => (
      kind: kind,
      state: statusNameFor(kind),
      providerId: 'p1',
      pending: pending,
      total: 10,
      errorCode: kind == 3 ? 6 : 0,
      message: message,
    );

const _rows = <ProviderRow>[
  (kind: 'webdav', label: 'nas', displayName: 'Home NAS (WebDAV)', available: true),
  (kind: 'icloud', label: 'icloud', displayName: 'iCloud Drive (CloudKit container)', available: true),
  (kind: 'google_drive', label: 'g', displayName: 'Google Drive', available: false),
];

// Captures the value returned by pickProvider() in the dialog test.
ProviderRow? _picked;

class _PickerHost extends StatelessWidget {
  const _PickerHost({required this.rows});

  final List<ProviderRow> rows;

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      home: Scaffold(
        body: Builder(
          builder: (ctx) => ElevatedButton(
            key: const ValueKey('open'),
            onPressed: () async {
              _picked = await pickProvider(ctx, rows: rows);
            },
            child: const Text('open'),
          ),
        ),
      ),
    );
  }
}

void main() {
  group('status mapping (§3.10 -> §4.6)', () {
    test('idle -> caught up, records last sync', () {
      final c = StorageStatusController()..applyEvent(_ev(0));
      expect(c.snapshot.status, StorageUiStatus.idle);
      expect(c.snapshot.lastSyncTime, isNotNull);
    });

    test('syncing and progress both fold into syncing with count', () {
      final c = StorageStatusController();
      c.applyEvent(_ev(1, pending: 4));
      expect(c.snapshot.status, StorageUiStatus.syncing);
      expect(c.snapshot.pending, 4);
      c.applyEvent(_ev(2, pending: 2));
      expect(c.snapshot.status, StorageUiStatus.syncing);
    });

    test('error -> problem keeps the core text out of the subtitle', () {
      final c = StorageStatusController()..applyEvent(_ev(3, message: 'http: connection refused'));
      expect(c.snapshot.status, StorageUiStatus.problem);
      expect(c.snapshot.detail, "Couldn't reach the drive.");
      expect(c.snapshot.diagnostic, 'http: connection refused');
    });

    test('error codes map to plain §4.6 wording', () {
      StorageSnapshot snap(int code, {int kind = 3}) =>
          (StorageStatusController()..applyEvent((
                kind: kind,
                state: statusNameFor(kind),
                providerId: 'p1',
                pending: 0,
                total: 0,
                errorCode: code,
                message: 'technical text',
              )))
              .snapshot;

      expect(snap(6).detail, "Couldn't reach the drive.");
      expect(snap(10).detail, "Couldn't save on this device.");
      expect(snap(8).detail, 'Your privacy passphrase is needed.');
      expect(snap(5).detail, 'Please sign in again.');
      expect(snap(5).status, StorageUiStatus.signInNeeded,
          reason: 'an auth code is a sign-in problem even when the kind is error');
      expect(snap(0, kind: 4).detail, 'Please sign in again.');
      expect(snap(12).detail, "Something went wrong. We'll try again.");
    });

    test('auth_required -> sign-in needed', () {
      final c = StorageStatusController()..applyEvent(_ev(4));
      expect(c.snapshot.status, StorageUiStatus.signInNeeded);
    });

    test('returning to idle clears a stale error detail', () {
      final c = StorageStatusController()..applyEvent(_ev(3, message: 'boom'));
      c.applyEvent(_ev(0));
      expect(c.snapshot.status, StorageUiStatus.idle);
      expect(c.snapshot.detail, isNull);
      expect(c.snapshot.diagnostic, isNull);
    });

    test('a failing retry reverts to problem instead of wedging on syncing', () async {
      final c = StorageStatusController(onRetry: () async => throw Exception('offline'));
      c.applyEvent(_ev(3, message: 'boom'));
      await c.retry();
      expect(c.snapshot.status, StorageUiStatus.problem);
    });

    test('retry clears the stale error while the new pass runs', () async {
      final gate = Completer<void>();
      final c = StorageStatusController(onRetry: () => gate.future)
        ..applyEvent(_ev(3, message: 'boom'));
      final pending = c.retry();
      expect(c.snapshot.status, StorageUiStatus.syncing);
      expect(c.snapshot.detail, isNull, reason: 'old error text must not survive');
      expect(c.snapshot.diagnostic, isNull);
      gate.complete();
      await pending;
    });
  });

  group('chooser wording (§4.1 / §3.12)', () {
    test('every compiled-in kind has a description line', () {
      for (final kind in _coreKinds) {
        expect(providerDescriptor(kind), isNotEmpty, reason: 'kind=$kind');
      }
    });

    test('iCloud copy never implies whole-Drive access', () {
      expect(providerDescriptor('icloud'), contains('No access'));
      const row = (kind: 'icloud', label: 'i', displayName: 'iCloud Drive (CloudKit container)', available: true);
      expect(providerTitle(row), "This app's space in your iCloud");
      expect(providerTitle(row), isNot(contains('CloudKit')));
    });

    test('non-iCloud title keeps the core display name', () {
      const row = (kind: 'onedrive', label: 'o', displayName: 'OneDrive', available: true);
      expect(providerTitle(row), 'OneDrive');
    });
  });

  testWidgets('chooser renders compiled-in rows + honest iCloud copy', (tester) async {
    await tester.pumpWidget(_host(const PickProviderDialog(rows: _rows, currentKind: 'webdav')));
    expect(find.text('Home NAS (WebDAV)'), findsOneWidget);
    expect(find.text("This app's space in your iCloud"), findsOneWidget);
    // The core's internal jargon must never reach the user.
    expect(find.textContaining('CloudKit'), findsNothing);
    expect(find.byKey(const ValueKey('current-badge')), findsOneWidget);
  });

  testWidgets('continue is disabled until a row is picked, then returns it', (tester) async {
    _picked = null;
    await tester.pumpWidget(const _PickerHost(rows: _rows));
    await tester.tap(find.byKey(const ValueKey('open')));
    await tester.pumpAndSettle();

    // Disabled before a selection.
    expect(_continueButton(tester).onPressed, isNull);

    await tester.tap(find.text("This app's space in your iCloud"));
    await tester.pumpAndSettle();
    expect(_continueButton(tester).onPressed, isNotNull);

    await tester.tap(find.byKey(const ValueKey('continue')));
    await tester.pumpAndSettle();
    expect(_picked, isNotNull);
    expect(_picked!.kind, 'icloud');
  });

  testWidgets('an unavailable row cannot be selected', (tester) async {
    await tester.pumpWidget(_host(const PickProviderDialog(rows: _rows)));
    await tester.tap(find.text('Google Drive'));
    await tester.pump();
    expect(_continueButton(tester).onPressed, isNull);
  });

  testWidgets('StorageStatusCard shows syncing count and retry on problem', (tester) async {
    final c = StorageStatusController();
    c.applyEvent(_ev(1, pending: 4));
    await tester.pumpWidget(_host(StorageStatusCard(controller: c)));
    expect(find.text('Syncing…'), findsOneWidget);
    expect(find.text('4 items waiting'), findsOneWidget);

    // A pass announces itself before it knows the count, and one item is not
    // "1 items".
    c.applyEvent(_ev(1));
    await tester.pump();
    expect(find.text('Checking for changes…'), findsOneWidget);
    c.applyEvent(_ev(1, pending: 1));
    await tester.pump();
    expect(find.text('1 item waiting'), findsOneWidget);

    // §4.6: the subtitle is plain language; the core's technical message is
    // only revealed by expanding the card.
    c.applyEvent(_ev(3, message: 'http: error sending request for url (http://x/dav/)'));
    await tester.pump();
    expect(find.text('Problem syncing'), findsOneWidget);
    expect(find.text("Couldn't reach the drive."), findsOneWidget);
    expect(find.textContaining('error sending request'), findsNothing);
    expect(find.byKey(const ValueKey('try-again')), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey('status-subtitle')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('status-diagnostic')), findsOneWidget);
    expect(find.textContaining('error sending request'), findsOneWidget);
  });

  testWidgets('lock glyph appears when the privacy lock is on', (tester) async {
    final c = StorageStatusController()
      ..applyEvent(_ev(0))
      ..setVaultOn(true);
    await tester.pumpWidget(_host(StorageStatusCard(controller: c)));
    expect(find.byKey(const ValueKey('lock-glyph')), findsOneWidget);
  });

  group('status card actions (§4.6)', () {
    test('applyRetained seeds an error raised before the widget existed', () {
      final c = StorageStatusController()..applyRetained(_ev(3, message: 'network down'));
      expect(c.snapshot.status, StorageUiStatus.problem);
      expect(c.snapshot.detail, "Couldn't reach the drive.");
      expect(c.snapshot.diagnostic, 'network down');
    });

    test('applyRetained ignores a missing or idle event', () {
      final c = StorageStatusController()
        ..applyRetained(null)
        ..applyRetained(_ev(0));
      expect(c.snapshot.status, StorageUiStatus.idle);
      expect(c.snapshot.lastSyncTime, isNull);
    });

    testWidgets('problem wires Try again to onRetry and disables it when unwired',
        (tester) async {
      var retries = 0;
      final c = StorageStatusController(onRetry: () async => retries++)
        ..applyEvent(_ev(3, message: 'boom'));
      await tester.pumpWidget(_host(StorageStatusCard(controller: c)));
      await tester.tap(find.byKey(const ValueKey('try-again')));
      await tester.pumpAndSettle();
      expect(retries, 1);

      final unwired = StorageStatusController()..applyEvent(_ev(3, message: 'boom'));
      await tester.pumpWidget(_host(StorageStatusCard(controller: unwired)));
      expect(
        tester.widget<TextButton>(find.byKey(const ValueKey('try-again'))).onPressed,
        isNull,
      );
    });

    testWidgets('sign-in needed offers a separate Sign in action', (tester) async {
      var signIns = 0;
      var retries = 0;
      final c = StorageStatusController(
        onSignIn: () async => signIns++,
        onRetry: () async => retries++,
      )..applyEvent(_ev(4));
      await tester.pumpWidget(_host(StorageStatusCard(controller: c)));
      expect(find.byKey(const ValueKey('sign-in')), findsOneWidget);
      await tester.tap(find.byKey(const ValueKey('sign-in')));
      await tester.pumpAndSettle();
      expect(signIns, 1);
      expect(retries, 0, reason: 'a retry cannot fix an expired token');
    });
  });

  group('FFI smoke against the built library', () {
    final skip = _nativePresent
        ? (Platform.environment['KYLINDRIVER_CRED_STORE'] == 'memory'
            ? false
            : 'set KYLINDRIVER_CRED_STORE=memory (keeps credentials out of the OS keychain)')
        : 'libkylindriver not built (run build.py)';

    test('version + error message', () {
      final client = StorageClient.open(dataDir: Directory.systemTemp.createTempSync('kd').path);
      addTearDown(client.close);
      expect(client.version, greaterThan(0));
      expect(client.errorMessage(6), isNotEmpty);
    }, skip: skip);

    test('providers() lists only usable connectors (§4.1)', () {
      final client = StorageClient.open(dataDir: Directory.systemTemp.createTempSync('kd').path);
      addTearDown(client.close);
      final got = client.providers();
      expect(got, isNotEmpty);
      // Unavailable kinds must not be listed at all, not shown greyed out.
      expect(got.every((row) => row.available), isTrue);
      final kinds = got.map((r) => r.kind).toSet();
      expect(kinds, contains('webdav'));
      expect(kinds.every(_coreKinds.contains), isTrue, reason: 'kinds=$kinds');
      for (final row in got) {
        expect(providerDescriptor(row.kind), isNotEmpty, reason: 'kind=${row.kind}');
      }
    }, skip: skip);

    // Regression net for the status path: a fresh client has no retained
    // event, and a failed pass must reach the isolate as a decoded error
    // (proving the callback pointer is never dereferenced).
    test('a failing sync delivers a decoded error event', () async {
      // `connect` probes the endpoint and blocks this isolate, so the stand-in
      // WebDAV server has to live in its own isolate to answer the PROPFIND.
      final rx = ReceivePort();
      final server = await Isolate.spawn(_serveEmptyDav, rx.sendPort);
      addTearDown(() => server.kill(priority: Isolate.immediate));
      final ready = Completer<(int, SendPort)>();
      final stopped = Completer<void>();
      rx.listen((message) {
        if (message is List) {
          ready.complete((message[0] as int, message[1] as SendPort));
        } else if (message == 'stopped' && !stopped.isCompleted) {
          stopped.complete();
        }
      });
      final (port, control) = await ready.future;

      final client = StorageClient.open(
        dataDir: Directory.systemTemp.createTempSync('kd-status').path,
      );
      addTearDown(client.close);
      expect(client.lastStatus(), isNull, reason: 'nothing retained yet');

      final provider = client.connect(
        kind: 'webdav',
        label: 'Offline fixture',
        endpoint: 'http://127.0.0.1:$port/dav/',
        username: 'alice',
        password: 'app-password',
      );
      // …then take the drive away, so the sync pass cannot reach it.
      control.send('stop');
      await stopped.future;

      final terminal = Completer<StatusEvent>();
      client.onStatus((event) {
        if (event.kind == statusIdle ||
            event.kind == statusError ||
            event.kind == statusAuthRequired) {
          if (!terminal.isCompleted) terminal.complete(event);
        }
      });
      provider.sync();

      final event = await terminal.future.timeout(const Duration(seconds: 20));
      expect(event.kind, statusError,
          reason: 'an unreachable drive must end in a problem, not in syncing');
      expect(event.providerId, isNotEmpty);
      expect(event.errorCode, isNot(0));
      expect(client.lastStatus()?.kind, statusError);
      client.offStatus();
    }, skip: skip);
  });
}

FilledButton _continueButton(WidgetTester tester) =>
    tester.widget<FilledButton>(find.byKey(const ValueKey('continue')));

/// Answers every request with an empty WebDAV multistatus, enough for
/// `StorageClient.connect` to accept the endpoint. Runs in its own isolate so
/// the blocking FFI call on the test isolate cannot starve it; `stop` closes
/// the listening socket (killing the isolate would leave the backlog alive and
/// hang the next request until its timeout).
void _serveEmptyDav(SendPort events) async {
  final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
  final control = ReceivePort();
  events.send(<Object>[server.port, control.sendPort]);
  control.listen((message) async {
    if (message != 'stop') return;
    await server.close(force: true);
    control.close();
    events.send('stopped');
  });
  server.listen((request) async {
    request.response
      ..statusCode = 207
      ..headers.contentType = ContentType('application', 'xml', charset: 'utf-8')
      ..write('<?xml version="1.0" encoding="utf-8"?>'
          '<D:multistatus xmlns:D="DAV:"></D:multistatus>');
    await request.response.close();
  });
}

Widget _host(Widget child) => MaterialApp(home: Scaffold(body: child));
