// One screen over the shared corpus runner: press "Run E2E" and read the
// per-case verdicts. The runner itself lives in samples/e2e/dart so all five
// Dart/Flutter samples exercise exactly the same code.

import 'package:flutter/material.dart';
import 'package:kylindriver_e2e/kylindriver_e2e.dart';

void main() => runApp(const SampleApp());

class SampleApp extends StatelessWidget {
  const SampleApp({super.key});

  @override
  Widget build(BuildContext context) => MaterialApp(
        title: 'KylinDriver E2E (Windows)',
        theme: ThemeData(colorSchemeSeed: Colors.indigo, useMaterial3: true),
        home: const E2EHomePage(),
      );
}

class E2EHomePage extends StatefulWidget {
  const E2EHomePage({super.key});

  @override
  State<E2EHomePage> createState() => _E2EHomePageState();
}

class _E2EHomePageState extends State<E2EHomePage> {
  bool _running = false;
  String? _error;
  List<E2ECaseResult> _cases = const <E2ECaseResult>[];

  Future<void> _run() async {
    setState(() {
      _running = true;
      _error = null;
      _cases = const <E2ECaseResult>[];
    });
    try {
      final report = await E2ERunner.run();
      if (!mounted) return;
      setState(() => _cases = report.cases);
    } on E2ESetupException catch (failure) {
      if (!mounted) return;
      setState(() => _error = failure.message);
    } catch (failure) {
      if (!mounted) return;
      setState(() => _error = '$failure');
    } finally {
      if (mounted) setState(() => _running = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final passed = _cases.where((entry) => entry.passed).length;
    return Scaffold(
      appBar: AppBar(title: const Text('KylinDriver E2E')),
      body: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Padding(
            padding: const EdgeInsets.all(16),
            child: FilledButton.icon(
              onPressed: _running ? null : _run,
              icon: const Icon(Icons.play_arrow),
              label: Text(_running ? 'Running…' : 'Run E2E'),
            ),
          ),
          if (_error != null)
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 16),
              child: Text(
                'Setup failed: $_error',
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
            ),
          if (_cases.isNotEmpty)
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
              child: Text('$passed passed, ${_cases.length - passed} failed'),
            ),
          Expanded(
            child: ListView.separated(
              itemCount: _cases.length,
              separatorBuilder: (_, __) => const Divider(height: 1),
              itemBuilder: (context, index) {
                final entry = _cases[index];
                return ListTile(
                  dense: true,
                  leading: Icon(
                    entry.passed ? Icons.check_circle : Icons.error,
                    color: entry.passed ? Colors.green : Colors.red,
                  ),
                  title: Text(entry.id),
                  subtitle: Text('${entry.status} — ${entry.detail}'),
                );
              },
            ),
          ),
        ],
      ),
    );
  }
}
