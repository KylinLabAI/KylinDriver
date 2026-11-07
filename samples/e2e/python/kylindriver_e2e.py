"""Shared Python runner for the KylinDriver sample apps (`sample-*-python-test`).

The runner drives the golden cross-language corpus (`test/case_lists/core.json`)
through the Python binding (`wrappers/python`) and writes the frozen E2E report
consumed by `test/runners/report.py` (`XL-01` … `XL-04`).

It is deliberately a *consumer*: the WebDAV provider is the shared fixture hosted
by `test/e2e/sample_stub.py`, exactly like the native samples, so the Python lane
observes the same remote behaviour as every other language.

    python test/e2e/sample_stub.py --json     # prints dav_url / control_url
    set KYLINDRIVER_E2E_STUB / KYLINDRIVER_E2E_CONTROL
    python samples/e2e/python/kylindriver_e2e.py --self-test --report <path>

Exit codes follow the sample contract: 0 all cases passed, 1 a case failed,
2 setup failed (missing library, missing stub, corpus error).
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import platform as platform_host
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
CORPUS = REPO / "test" / "case_lists" / "core.json"
REPORT_SCHEMA = 1
DEFAULT_REPORT = REPO / "build" / "reports"

sys.path.insert(0, str(REPO / "wrappers" / "python"))

import kylindriver  # noqa: E402  (path set above)


def platform_slug() -> str:
    """`<os>-<arch>` as frozen by the report schema."""
    machine = platform_host.machine().lower()
    arch = "arm64" if machine in ("arm64", "aarch64") else "x64"
    system = platform_host.system().lower()
    if system == "windows":
        return f"windows-{arch}"
    if system == "darwin":
        return f"darwin-{arch}"
    return f"linux-{arch}"


def payload_of(case: dict) -> bytes:
    if "payload_utf8" in case:
        return case["payload_utf8"].encode("utf-8")
    if "payload_base64" in case:
        return base64.b64decode(case["payload_base64"], validate=True)
    return b"x"


def run_case(provider, case: dict):
    op = case["op"]
    path = case["path"]
    if op == "put":
        provider.put(path, payload_of(case))
        return None
    if op == "get":
        return provider.get(path)
    if op == "list":
        return provider.list(path)
    if op == "delete":
        provider.delete(path)
        return None
    raise ValueError(f"unknown corpus op {op!r}")


def collect(runner, corpus: dict) -> tuple[list[dict], dict[str, str], list[str]]:
    cases: list[dict] = []
    hashes: dict[str, str] = {}
    list_order: list[str] = []

    for case in corpus["cases"]:
        case_id = case["id"]
        expect_error = case.get("expect_error")
        try:
            result = run_case(runner.provider, case)
        except kylindriver.KylinDriverError as err:
            if expect_error is None:
                cases.append({"id": case_id, "status": "fail",
                              "detail": f"unexpected {err.name}: {err.message}"})
                continue
            if err.name != expect_error:
                cases.append({"id": case_id, "status": "fail",
                              "detail": f"expected {expect_error}, got {err.name}"})
                continue
            cases.append({"id": case_id, "status": "pass",
                          "detail": "typed error matched", "code": err.name})
            continue

        if expect_error is not None:
            cases.append({"id": case_id, "status": "fail",
                          "detail": f"expected {expect_error}, operation succeeded"})
            continue

        if case["op"] == "get" and "sha256" in case:
            digest = hashlib.sha256(result).hexdigest()
            if digest != case["sha256"]:
                cases.append({"id": case_id, "status": "fail",
                              "detail": f"sha256 {digest} != {case['sha256']}"})
                continue
        if "expected_paths" in case:
            paths = [item["path"] for item in result["items"]]
            if paths != case["expected_paths"]:
                cases.append({"id": case_id, "status": "fail",
                              "detail": f"paths {paths} != {case['expected_paths']}"})
                continue

        if case["op"] == "put":
            hashes[case["path"]] = hashlib.sha256(payload_of(case)).hexdigest()
        elif case["op"] == "get":
            hashes[case["path"]] = hashlib.sha256(result).hexdigest()
        elif case["op"] == "list" and case["path"] == "":
            list_order = [item["path"] for item in result["items"]]
        cases.append({"id": case_id, "status": "pass",
                      "detail": "operation matched the corpus"})

    return cases, hashes, list_order


def error_text_cases(client) -> list[dict]:
    """XE-01 / XE-19: the ABI version and the stable error text table."""
    cases = []
    abi = kylindriver.version()
    cases.append({
        "id": "XE-01", "status": "pass" if abi == 0x100 else "fail",
        "detail": f"abi_version=0x{abi:04x}",
    })
    codes = list(range(0, 13))
    bad = [code for code in codes if not kylindriver.error_message(code)]
    cases.append({
        "id": "XE-19", "status": "fail" if bad else "pass",
        "detail": f"codes_without_text={bad}",
    })
    return cases


def write_report(path: Path, report: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true",
                        help="accepted for the sample contract; the corpus always runs")
    parser.add_argument("--report", default="", help="report path")
    parser.add_argument("--platform", default="", help="override the <os>-<arch> slug")
    args = parser.parse_args(argv)

    dav = os.environ.get("KYLINDRIVER_E2E_STUB", "")
    if not dav:
        print("KYLINDRIVER_E2E_STUB must point at test/e2e/sample_stub.py --json", file=sys.stderr)
        return 2

    report_path = args.report or os.environ.get(
        "KYLINDRIVER_REPORT_PATH",
        str(DEFAULT_REPORT / f"report-{args.platform or platform_slug()}-python.json"),
    )
    try:
        corpus = json.loads(CORPUS.read_text(encoding="utf-8"))
    except (OSError, ValueError) as err:
        print(f"cannot read the corpus: {err}", file=sys.stderr)
        return 2

    os.environ.setdefault("KYLINDRIVER_CRED_STORE", "memory")
    data_dir = tempfile.mkdtemp(prefix="kylindriver-py-sample-")

    try:
        client = kylindriver.Client(data_dir, interval_ms=0)
    except Exception as err:  # missing library or unusable data dir
        print(f"cannot create the client: {err}", file=sys.stderr)
        return 2

    try:
        provider = client.connect(
            "webdav",
            label="Sample DAV",
            endpoint=dav,
            username="alice",
            password="app-password",
        )
        runner = type("Runner", (), {"provider": provider})()
        cases, hashes, list_order = collect(runner, corpus)
        cases.extend(error_text_cases(client))
    finally:
        client.close()

    failed = [case["id"] for case in cases if case["status"] == "fail"]
    report = {
        "schema": REPORT_SCHEMA,
        "platform": args.platform or platform_slug(),
        "language": "python",
        "wrapper_version": os.environ.get("KYLINDRIVER_WRAPPER_VERSION", "0.1.0"),
        "core_version": os.environ.get("KYLINDRIVER_CORE_VERSION", "unknown"),
        "cases": cases,
        "hashes": dict(sorted(hashes.items())),
        "list_order": list_order,
    }
    write_report(Path(report_path), report)

    for case in cases:
        print(f"{case['status']:>4} {case['id']}: {case['detail']}")
    print(f"report: {report_path}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
