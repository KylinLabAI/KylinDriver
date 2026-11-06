import 'dart:io' show Platform;

import 'package:flutter/material.dart';
import 'package:kylindriver/kylindriver.dart';

void main() {
  final client = StorageClient.open(dataDir: _dataDir());
  final status = StorageStatusController()..attach(client);
  runApp(KylinDriverExampleApp(
    rows: client.providers(),
    status: status,
    client: client,
  ));
}

/// Where the core keeps its local-first database and queue. Override with
/// `KYLINDRIVER_DATA` (defaults to `./kd-data` next to the executable).
String _dataDir() => Platform.environment['KYLINDRIVER_DATA'] ?? './kd-data';

/// Reference app: the two copy-paste components from `package:kylindriver`,
/// wired to a live core. The whole point is that an app ships these widgets and
/// five `StorageClient` calls — it never re-implements storage or sync.
class KylinDriverExampleApp extends StatelessWidget {
  const KylinDriverExampleApp({
    super.key,
    required this.rows,
    required this.status,
    this.client,
  });

  /// Rows from `StorageClient.providers()` (already filtered to the connectors
  /// compiled into this build).
  final List<ProviderRow> rows;

  final StorageStatusController status;

  /// Null in widget tests, which run without the native library.
  final StorageClient? client;

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'KylinDriver example',
      theme: ThemeData(colorSchemeSeed: Colors.teal, useMaterial3: true),
      home: HomePage(rows: rows, status: status, client: client),
    );
  }
}

class HomePage extends StatefulWidget {
  const HomePage({
    super.key,
    required this.rows,
    required this.status,
    this.client,
  });

  final List<ProviderRow> rows;
  final StorageStatusController status;
  final StorageClient? client;

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> {
  ProviderRow? _picked;
  Provider? _provider;
  bool _busy = false;

  Future<void> _choose() async {
    final row = await pickProvider(
      context,
      rows: widget.rows,
      currentKind: _picked?.kind,
    );
    if (row == null || !mounted) return;
    setState(() => _picked = row);
    if (row.kind == 'webdav' && widget.client != null) {
      await _connectWebDav(row);
    }
  }

  Future<void> _connectWebDav(ProviderRow row) async {
    final form = await showDialog<({String endpoint, String username, String password})>(
      context: context,
      builder: (_) => const _WebDavDialog(),
    );
    if (form == null || !mounted) return;

    setState(() => _busy = true);
    try {
      final provider = widget.client!.connect(
        kind: 'webdav',
        label: row.label,
        endpoint: form.endpoint,
        username: form.username,
        password: form.password,
      );
      provider.sync();
      if (mounted) setState(() => _provider = provider);
    } on KylinDriverError catch (error) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Could not connect: ${error.message}')),
        );
      }
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final picked = _picked;
    return Scaffold(
      appBar: AppBar(title: const Text('KylinDriver example')),
      body: Padding(
        padding: const EdgeInsets.all(24),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(
              picked == null
                  ? 'No storage selected yet.'
                  : 'Saving to ${picked.displayName}',
            ),
            const SizedBox(height: 12),
            FilledButton(
              onPressed: _busy ? null : _choose,
              child: const Text('Choose storage'),
            ),
            if (_provider != null) ...[
              const SizedBox(height: 8),
              OutlinedButton(
                onPressed: _busy ? null : () => _provider!.sync(),
                child: const Text('Sync now'),
              ),
            ],
            const SizedBox(height: 24),
            StorageStatusCard(controller: widget.status),
            const Spacer(),
            const Text(
              'Storage, sync, conflict and crypto behaviour all live in the '
              'Rust core. This app only marshals across FFI — see '
              'wrappers/dart for the wrapper itself.',
            ),
          ],
        ),
      ),
    );
  }
}

class _WebDavDialog extends StatefulWidget {
  const _WebDavDialog();

  @override
  State<_WebDavDialog> createState() => _WebDavDialogState();
}

class _WebDavDialogState extends State<_WebDavDialog> {
  final _endpoint = TextEditingController(text: 'https://nas.example/dav/');
  final _username = TextEditingController();
  final _password = TextEditingController();

  @override
  void dispose() {
    _endpoint.dispose();
    _username.dispose();
    _password.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('Connect a WebDAV account'),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          TextField(
            controller: _endpoint,
            decoration: const InputDecoration(labelText: 'Endpoint'),
          ),
          TextField(
            controller: _username,
            decoration: const InputDecoration(labelText: 'Username'),
          ),
          TextField(
            controller: _password,
            obscureText: true,
            decoration: const InputDecoration(labelText: 'Password'),
          ),
        ],
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(null),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: () => Navigator.of(context).pop((
            endpoint: _endpoint.text.trim(),
            username: _username.text.trim(),
            password: _password.text,
          )),
          child: const Text('Connect'),
        ),
      ],
    );
  }
}
