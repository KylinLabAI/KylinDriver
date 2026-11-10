#!/usr/bin/env python3
"""Internal E2E helper: byte-identical conformance comparison.

Called by ``scripts/build.py test --e2e`` (through ``run.py``), never by CI YAML
directly. Exit 0 = conformance green, 1 = functional/conformance failure,
2 = environment or setup failure.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from canonical import (EXIT_OK, EXIT_FUNCTIONAL, EXIT_ENVIRONMENT,  # noqa: E402
                       ContractError, compare_result_files, validate_results)


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--results", action="append", default=[], required=True,
                        help="canonical result payload produced by a consumer app")
    parser.add_argument("--environment", action="append", default=[],
                        help="separate environment report produced by a consumer app")
    parser.add_argument("--golden", required=True, help="canonical expected results payload")
    parser.add_argument("--expect-version", default="",
                        help="assert sdk_version in every environment report equals this pin")
    parser.add_argument("--require-native-loaded", action="store_true",
                        help="assert the native-load state in every environment report")
    parser.add_argument("--negative-missing-lib", action="store_true",
                        help="C08 mode: the native library is deliberately absent, so a "
                             "hard load error (native_loaded false) is the expected outcome")
    return parser.parse_args(argv)


def load_json(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def main(argv=None):
    args = parse_args(argv)
    if not args.results:
        print("environment error: no result payload supplied", file=sys.stderr)
        return EXIT_ENVIRONMENT

    try:
        golden_payload = load_json(args.golden)
        if set(golden_payload) != {"results"}:
            raise ContractError("golden must contain only the results array")
        validate_results(golden_payload["results"])
        for results_path in args.results:
            payload = load_json(results_path)
            if set(payload) != {"results"}:
                raise ContractError(
                    "%s: result payload must contain only the results array" % results_path)
            validate_results(payload["results"])
        reports = [load_json(path) for path in args.environment]
    except (OSError, ValueError) as exc:
        print("environment error: %s" % exc, file=sys.stderr)
        return EXIT_ENVIRONMENT

    for results_path in args.results:
        ok, reason = compare_result_files(args.golden, results_path)
        if not ok:
            print("conformance failure: %s: %s" % (results_path, reason), file=sys.stderr)
            return EXIT_FUNCTIONAL
        for row in load_json(results_path)["results"]:
            if row["ok"] is not True:
                print("functional failure: %s: %s" % (results_path, row["case_id"]),
                      file=sys.stderr)
                return EXIT_FUNCTIONAL

    for report_path, report in zip(args.environment, reports):
        if args.expect_version and report.get("sdk_version") != args.expect_version:
            print("conformance failure: %s: sdk_version %r != pin %s"
                  % (report_path, report.get("sdk_version"), args.expect_version),
                  file=sys.stderr)
            return EXIT_FUNCTIONAL
        if args.require_native_loaded:
            native = report.get("native_loaded")
            expected = False if args.negative_missing_lib else True
            if native is not expected:
                print("functional failure: %s: native_loaded=%r, expected %r for %s mode"
                      % (report_path, native, expected,
                         "negative-missing-lib" if args.negative_missing_lib else "normal"),
                      file=sys.stderr)
                return EXIT_FUNCTIONAL

    print("conformance gate: %d result payload(s) byte-identical to %s"
          % (len(args.results), args.golden))
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main())
