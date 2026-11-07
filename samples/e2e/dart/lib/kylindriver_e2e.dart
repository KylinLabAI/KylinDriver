/// The shared Dart/Flutter corpus runner for the KylinDriver end-to-end suite.
///
/// Runs the 11 op cases from `test/case_lists/core.json` plus `XE-01` …
/// `XE-20` through `package:kylindriver` and produces the frozen report
/// document that `test/runners/report.py` validates and diffs.
library;

export 'src/cli.dart' show runE2eCli;
export 'src/e2e_runner.dart'
    show
        E2ECaseResult,
        E2EOptions,
        E2EReport,
        E2ERunner,
        E2ESetupException,
        hostPlatform;
