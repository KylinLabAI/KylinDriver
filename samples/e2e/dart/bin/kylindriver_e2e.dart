// Shared corpus runner CLI: the Dart equivalent of
// `samples/e2e/java/.../E2ERunner.main`.
//
//   dart run bin/kylindriver_e2e.dart --self-test \
//       --report build/reports/report-<platform>-dart.json
//
// Exit codes: 0 pass, 1 case failure, 2 setup failure.

import 'dart:io';

import 'package:kylindriver_e2e/kylindriver_e2e.dart';

Future<void> main(List<String> args) async {
  exitCode = await runE2eCli(args);
}
