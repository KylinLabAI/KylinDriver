"""Run one built sample executable against the shared WebDAV fixture.

The desktop samples start the fixture themselves through `sample_stub.py`; the
mobile CI lanes have no shell on the device, so this harness owns the fixture,
passes `KYLINDRIVER_E2E_STUB` / `KYLINDRIVER_E2E_CONTROL`, runs the sample
binary locally (iOS simulator) or through a caller-supplied launcher, then
validates the report with `test/runners/report.py`.

    python3 test/e2e/run_sample.py --sample <exe> --language cpp \
        --platform android-arm64 [--launcher "adb shell cd ... &&"]

Exit codes: 0 report valid and no case failed, 1 a case failed or the report is
invalid, 2 setup failed (fixture, missing binary).
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "test" / "e2e"))
sys.path.insert(0, str(REPO / "test" / "runners"))

from fixtures import OutageThenProvider  # noqa: E402
import report as report_mod  # noqa: E402


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sample", required=True, help="sample executable")
    parser.add_argument("--language", required=True, help="binding under test")
    parser.add_argument("--platform", required=True, help="<os>-<arch> slug")
    parser.add_argument("--launcher", default="", help="prefix command (adb/hdc shell)")
    parser.add_argument("--report-dir", default="", help="where the sample writes its report")
    args = parser.parse_args(argv)

    sample = Path(args.sample)
    if not sample.is_file():
        print(f"missing sample binary {sample}", file=sys.stderr)
        return 2

    report_dir = Path(args.report_dir) if args.report_dir else sample.parent
    report_path = report_dir / f"report-{args.platform}-{args.language}.json"
    if report_path.exists():
        report_path.unlink()

    provider = OutageThenProvider()
    env = dict(os.environ)
    env.update({
        "KYLINDRIVER_E2E_STUB": provider.url,
        "KYLINDRIVER_CRED_STORE": "memory",
        "KYLINDRIVER_PLATFORM": args.platform,
        "KYLINDRIVER_REPORT_PATH": str(report_path),
    })

    # The launcher may be a shell pipeline (adb/hdc), so only that form needs a
    # shell; the direct form stays an argv list — passing the flags as a string
    # made subprocess try to execute "--self-test" as the program.
    if args.launcher:
        command: str | list[str] = f'{args.launcher} "{sample}" --self-test --report "{report_path}"'
    else:
        command = [str(sample), "--self-test", "--report", str(report_path)]
    try:
        completed = subprocess.run(command, env=env, shell=bool(args.launcher))
    finally:
        provider.close()

    if completed.returncode != 0:
        print(f"sample exited {completed.returncode}", file=sys.stderr)
        return 1
    if not report_path.is_file():
        print(f"sample wrote no report at {report_path}", file=sys.stderr)
        return 1

    document = json.loads(report_path.read_text(encoding="utf-8"))
    problems = report_mod.validate(document)
    if problems:
        for problem in problems:
            print(problem, file=sys.stderr)
        return 1
    failed = [case["id"] for case in document.get("cases", []) if case.get("status") == "fail"]
    if failed:
        print(f"failed cases: {failed}", file=sys.stderr)
        return 1
    print(f"report ok: {report_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
