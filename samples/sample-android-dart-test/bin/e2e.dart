// CI entry point: the same corpus and report as the Java/Rust runners.
//
//   dart run bin/e2e.dart --self-test --report <path>
//
// Exit codes: 0 pass, 1 case failure, 2 setup failure.

import 'dart:io';

import 'package:kylindriver_e2e/kylindriver_e2e.dart';

Future<void> main(List<String> args) async {
  exitCode = await runE2eCli(args);
}
