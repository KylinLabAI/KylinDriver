// Command-line front end shared by `samples/e2e/dart/bin/kylindriver_e2e.dart`
// and every Flutter sample's `bin/e2e.dart`.

import 'dart:io';

import 'package:kylindriver/src/bindings.dart' show KdBindings;

import 'e2e_runner.dart';

/// Runs the corpus, writes `--report`, and returns the process exit code:
/// 0 pass, 1 case failure, 2 setup failure — the same contract as the Java
/// `E2ERunner.main`.
Future<int> runE2eCli(List<String> args) async {
  if (args.contains('--probe-missing-library')) {
    // XE-20's child mode: an exclusive explicit path does not exist, so opening
    // the library must fail with a message that names it.
    final library = _argument(args, '--library');
    if (library == null || library.isEmpty) {
      stderr.writeln('--library is required for --probe-missing-library');
      return 2;
    }
    try {
      KdBindings.open(libraryPath: library);
    } catch (failure) {
      stderr.writeln(failure);
      return 2;
    }
    return 0;
  }

  // `--self-test` needs no special handling: running the corpus is the test.
  final requestedReport = _argument(args, '--report');
  final E2EReport report;
  try {
    report = await E2ERunner.run();
  } on E2ESetupException catch (failure) {
    stderr.writeln('setup failed: ${failure.message}');
    return 2;
  } catch (failure) {
    stderr.writeln('setup failed: $failure');
    return 2;
  }

  final reportPath = requestedReport ??
      'build/reports/report-${report.platform}-${report.language}.json';
  try {
    final target = File(reportPath).absolute;
    target.parent.createSync(recursive: true);
    target.writeAsStringSync(report.encode(), flush: true);
    stdout.writeln(
      'sample ${report.language}: ${report.cases.length} cases, '
      '${report.failed} failed -> ${target.path}',
    );
    for (final entry in report.cases) {
      if (!entry.passed) {
        stdout.writeln('  ${entry.status} ${entry.id}: ${entry.detail}');
      }
    }
  } on FileSystemException catch (failure) {
    stderr.writeln('setup failed: $failure');
    return 2;
  }

  return report.failed == 0 ? 0 : 1;
}

String? _argument(List<String> args, String name) {
  final index = args.indexOf(name);
  if (index < 0 || index + 1 >= args.length) return null;
  return args[index + 1];
}
