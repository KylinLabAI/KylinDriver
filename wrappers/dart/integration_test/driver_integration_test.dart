// On-device integration test (`flutter test integration_test` on a connected
// device / desktop host). It exercises the two TASK-401 acceptance paths:
//   1. the chooser renders the compiled-in rows (no network needed), and
//   2. saves one item and reads it back from a *fresh* local cache so the
//      bytes really round-trip through the WebDAV server.
//
// The save/read flow is gated on KYLINDRIVER_TEST_ENDPOINT / _USER / _PASS and
// skipped (with a reason) when unset. It requires the shared library to be
// reachable: on a desktop host the build tree is auto-discovered; on a mobile
// device pass an explicit call-site library path or use a bundled path. No
// module-location environment variable is read.

import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:kylindriver/kylindriver.dart';

final _endpoint = Platform.environment['KYLINDRIVER_TEST_ENDPOINT'];
final _user = Platform.environment['KYLINDRIVER_TEST_USER'];
final _pass = Platform.environment['KYLINDRIVER_TEST_PASS'];
final _hasFixture = _endpoint != null && _user != null && _pass != null;

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('chooser renders compiled-in rows on device', (tester) async {
    final client = StorageClient.open(
        dataDir: Directory.systemTemp.createTempSync('kd_it').path);
    addTearDown(client.close);
    final rows = client.providers();
    expect(rows, isNotEmpty);

    await tester.pumpWidget(MaterialApp(home: PickProviderDialog(rows: rows)));
    await tester.pumpAndSettle();
    expect(find.text('Choose where your data is saved'), findsOneWidget);
  });

  testWidgets('save and read back one item from a clean cache', (tester) async {
    const path = 'notes/it.txt';
    const payload = 'hello from dart';

    // 1. Write and push from the first client.
    final writer = StorageClient.open(
        dataDir: Directory.systemTemp.createTempSync('kd_writer').path);
    addTearDown(writer.close);
    final writerProvider = writer.connect(
      kind: 'webdav',
      label: 'ci',
      endpoint: _endpoint,
      username: _user,
      password: _pass,
    );
    writerProvider.put(path, payload.codeUnits);
    writerProvider.sync();
    // The upload must actually drain before we read from elsewhere.
    for (var i = 0; i < 100 && writer.queueStats().pending > 0; i++) {
      await tester.pump(const Duration(milliseconds: 100));
    }
    expect(writer.queueStats().pending, 0, reason: 'upload queue did not drain');

    // 2. A brand-new cache forces a download, so this proves the round-trip.
    final reader = StorageClient.open(
        dataDir: Directory.systemTemp.createTempSync('kd_reader').path);
    addTearDown(reader.close);
    final readerProvider = reader.connect(
      kind: 'webdav',
      label: 'ci',
      endpoint: _endpoint,
      username: _user,
      password: _pass,
    );
    final back = readerProvider.get(path);
    expect(String.fromCharCodes(back), payload);
  }, skip: !_hasFixture);
}
