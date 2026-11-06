import 'package:flutter_test/flutter_test.dart';
import 'package:kylindriver/kylindriver.dart';
import 'package:kylindriver_example/main.dart';

void main() {
  const rows = <ProviderRow>[
    (
      kind: 'webdav',
      label: 'Home NAS',
      displayName: 'WebDAV / NAS',
      available: true,
    ),
  ];

  testWidgets('pickProvider returns a row and the status card renders',
      (tester) async {
    // No native library in tests: the controller is never attached to a client.
    final status = StorageStatusController();

    await tester.pumpWidget(KylinDriverExampleApp(rows: rows, status: status));

    expect(find.text('Choose storage'), findsOneWidget);
    expect(find.byType(StorageStatusCard), findsOneWidget);
    expect(find.text('No storage selected yet.'), findsOneWidget);

    await tester.tap(find.text('Choose storage'));
    await tester.pumpAndSettle();
    expect(find.text('WebDAV / NAS'), findsOneWidget);

    await tester.tap(find.text('WebDAV / NAS'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Continue'));
    await tester.pumpAndSettle();

    expect(find.text('Saving to WebDAV / NAS'), findsOneWidget);
    expect(find.text('Choose storage'), findsOneWidget);
  });
}
