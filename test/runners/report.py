"""Frozen E2E report schema, validator, and cross-report diff (`XL-01` … `XL-04`).

Phase 0 of `sdk-wrapper-e2e-plan.md` (§4.1/§7.2 item 12) freezes the report shape
here so every later binding emits the same document, and gives CI one tool that
answers "are these languages doing the same thing on the same corpus?":

- `XL-01` — same platform, different languages.
- `XL-02` — same language, different OSes.
- `XL-03` — WASM (local-only subset).
- `XL-04` — mobile (local-only subset).

A diff compares per-case status **and** the typed `code` each case reported, plus
the content hashes and the list order. Host-only fields (`platform`, `language`,
version strings, timestamps) are never counted as differences; their equality is
enforced by the mode instead (XL-01 requires one platform, XL-02 one language).

Only the **corpus subset a wrapper executes** is compared: a case any report
marked `skip` is out of scope (and `case_missing` is not a difference), and hashes
/ list order are compared only where every report recorded them.

Local-only case ids are read from the corpus (`e2e.local_only`), not hard-coded,
so the subset modes stay in sync with `core.json`.

Usage:

    python test/runners/report.py validate build/reports/report-windows-x64-python.json
    python test/runners/report.py diff --mode xl01 a.json b.json [c.json ...]

Exit code is 0 when the documents agree, 1 when they differ or are invalid.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

SCHEMA_VERSION = 1
REPO = Path(__file__).resolve().parents[2]
CORPUS = REPO / "test" / "case_lists" / "core.json"

HOST_FIELDS = (
    "schema",
    "platform",
    "language",
    "wrapper_version",
    "core_version",
    "abi_version",
    "generated_at",
)
REQUIRED_FIELDS = (
    "schema",
    "platform",
    "language",
    "wrapper_version",
    "core_version",
    "cases",
    "hashes",
    "list_order",
)
CASE_STATUSES = ("pass", "fail", "skip")
PLATFORM_RE = re.compile(r"^(windows|darwin|linux|android|ios|ohos|wasm32)-[a-z0-9]+$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
CODE_RE = re.compile(r"^KD_[A-Z_]+$")

MODES = ("xl01", "xl02", "xl03", "xl04")
LOCAL_ONLY_MODES = ("xl03", "xl04")


def local_only_cases() -> list[str]:
    corpus = json.loads(CORPUS.read_text(encoding="utf-8"))
    return list(corpus["e2e"]["local_only"])


def load(path: str | Path) -> dict:
    return json.loads(Path(path).read_text(encoding="utf-8"))


def write(path: str | Path, report: dict) -> Path:
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return target


def validate(report: object) -> list[str]:
    """Return the list of schema violations; empty means valid."""
    errors: list[str] = []
    if not isinstance(report, dict):
        return [f"report is {type(report).__name__}, expected object"]

    for field in REQUIRED_FIELDS:
        if field not in report:
            errors.append(f"missing required field '{field}'")
    if errors:
        return errors

    if report["schema"] != SCHEMA_VERSION:
        errors.append(f"schema is {report['schema']!r}, expected {SCHEMA_VERSION}")
    if not isinstance(report["platform"], str) or not PLATFORM_RE.match(report["platform"]):
        errors.append(f"platform {report['platform']!r} is not '<os>-<arch>'")
    for field in ("language", "wrapper_version", "core_version"):
        value = report[field]
        if not isinstance(value, str) or not value:
            errors.append(f"{field} must be a non-empty string")

    if "abi_version" in report and not isinstance(report["abi_version"], int):
        errors.append("abi_version must be an integer")
    if "generated_at" in report and not isinstance(report["generated_at"], str):
        errors.append("generated_at must be a string")

    cases = report["cases"]
    if not isinstance(cases, list):
        errors.append("cases must be an array")
    else:
        seen: set[str] = set()
        for index, entry in enumerate(cases):
            where = f"cases[{index}]"
            if not isinstance(entry, dict):
                errors.append(f"{where} is not an object")
                continue
            for field in ("id", "status", "detail"):
                if field not in entry:
                    errors.append(f"{where} missing '{field}'")
            case_id = entry.get("id")
            if not isinstance(case_id, str) or not case_id:
                errors.append(f"{where}.id must be a non-empty string")
            elif case_id in seen:
                errors.append(f"{where}.id '{case_id}' is duplicated")
            else:
                seen.add(case_id)
            if entry.get("status") not in CASE_STATUSES:
                errors.append(f"{where}.status {entry.get('status')!r} is not one of {CASE_STATUSES}")
            if not isinstance(entry.get("detail"), str):
                errors.append(f"{where}.detail must be a string")
            code = entry.get("code")
            if code is not None and (not isinstance(code, str) or not CODE_RE.match(code)):
                errors.append(f"{where}.code {code!r} is not a KD_* name")
            extra = set(entry) - {"id", "status", "detail", "code"}
            if extra:
                errors.append(f"{where} has unknown fields {sorted(extra)}")

    hashes = report["hashes"]
    if not isinstance(hashes, dict):
        errors.append("hashes must be an object")
    else:
        for path, digest in hashes.items():
            if not isinstance(path, str) or not path:
                errors.append("hashes keys must be non-empty strings")
            if not isinstance(digest, str) or not SHA256_RE.match(digest):
                errors.append(f"hashes['{path}'] is not a lowercase sha256")
    if not isinstance(report["list_order"], list) or not all(
        isinstance(item, str) for item in report["list_order"]
    ):
        errors.append("list_order must be an array of strings")

    error_codes = report.get("error_codes")
    if error_codes is not None:
        if not isinstance(error_codes, dict) or not all(
            isinstance(k, str) and isinstance(v, str) for k, v in error_codes.items()
        ):
            errors.append("error_codes must map strings to strings")

    extra_top = set(report) - set(HOST_FIELDS) - set(REQUIRED_FIELDS) - {"error_codes"}
    if extra_top:
        errors.append(f"unknown top-level fields {sorted(extra_top)}")
    return errors


def baseline(
    language: str,
    platform: str,
    wrapper_version: str,
    core_version: str,
    detail: str,
    abi_version: int | None = None,
) -> dict:
    """A valid report for a suite that does not run the shared corpus yet.

    Every corpus case, op and behavioural, is `skip` with `detail`, so the
    document records the baseline honestly: no case is claimed as executed.
    """
    corpus = json.loads(CORPUS.read_text(encoding="utf-8"))
    ids = [case["id"] for case in corpus["cases"]]
    ids += [case["id"] for case in corpus.get("e2e", {}).get("cases", [])]
    cases = [{"id": case_id, "status": "skip", "detail": detail} for case_id in ids]
    report = {
        "schema": SCHEMA_VERSION,
        "platform": platform,
        "language": language,
        "wrapper_version": wrapper_version,
        "core_version": core_version,
        "cases": cases,
        "hashes": {},
        "list_order": [],
    }
    if abi_version is not None:
        report["abi_version"] = abi_version
    return report


def corpus_fragment(observations: list[dict]) -> dict:
    """Report fields (`cases`, `hashes`, `list_order`) from corpus observations.

    `observations` are what `case_list.run` returns; the caller supplies the
    host fields. Interpreting them here keeps every language's report byte
    comparable on the parts that matter.
    """
    cases: list[dict] = []
    hashes: dict[str, str] = {}
    list_order: list[str] = []
    for observation in observations:
        case_id = observation["id"]
        detail = "operation matched the corpus"
        entry = {"id": case_id, "status": "pass", "detail": detail}
        if "error" in observation:
            entry["code"] = observation["error"]
            entry["detail"] = "typed error matched"
        cases.append(entry)
        if observation.get("path") and observation.get("sha256"):
            hashes[observation["path"]] = observation["sha256"]
        if observation.get("op") == "list" and observation.get("path") == "":
            list_order = list(observation["paths"])
    return {"cases": cases, "hashes": hashes, "list_order": list_order}


def _case_map(report: dict) -> dict[str, dict]:
    return {entry["id"]: entry for entry in report["cases"]}


def _values(labels: list[str], values: list) -> list[list]:
    return [[label, value] for label, value in zip(labels, values)]


def diff(reports: list[dict], mode: str = "xl01", subset: list[str] | None = None) -> dict:
    """Compare two or more validated reports; returns a machine-readable diff."""
    if mode not in MODES:
        raise ValueError(f"unknown mode {mode!r}; expected one of {MODES}")
    if len(reports) < 2:
        raise ValueError("a diff needs at least two reports")

    labels = [f"{r['platform']}/{r['language']}" for r in reports]
    differences: list[dict] = []

    def add(kind: str, subject: object, values: list) -> None:
        differences.append({"kind": kind, "subject": subject, "values": values})

    if mode == "xl01":
        platforms = {r["platform"] for r in reports}
        if len(platforms) > 1:
            add("platform", "mode requires one platform", sorted(platforms))
    if mode == "xl02":
        languages = {r["language"] for r in reports}
        if len(languages) > 1:
            add("language", "mode requires one language", sorted(languages))

    if mode in LOCAL_ONLY_MODES:
        wanted = subset if subset is not None else local_only_cases()
        case_ids = [case for case in wanted]
    else:
        union: list[str] = []
        for report in reports:
            for entry in report["cases"]:
                if entry["id"] not in union:
                    union.append(entry["id"])
        case_ids = union

    maps = [_case_map(report) for report in reports]
    compared = 0
    for case_id in case_ids:
        entries = [case_map.get(case_id) for case_map in maps]
        if any(entry is None for entry in entries):
            # A case a report does not carry is not part of the subset it
            # executes; the subset modes exist to bracket that.
            continue
        if any(entry["status"] == "skip" for entry in entries):
            continue
        compared += 1
        statuses = [entry["status"] for entry in entries]
        if len(set(statuses)) > 1:
            add("case_status", case_id, _values(labels, statuses))
        codes = [entry.get("code") for entry in entries]
        if len({code or "" for code in codes}) > 1:
            add("case_code", case_id, _values(labels, codes))

    # Compare only reports that recorded digests: a skip baseline has none, and
    # requiring every report to carry a path would let one baseline void the
    # comparison between the languages that did execute the case.
    hash_reports = [(label, report) for label, report in zip(labels, reports)
                    if report["hashes"]]
    if len(hash_reports) >= 2:
        hash_keys = set(hash_reports[0][1]["hashes"])
        for _, report in hash_reports[1:]:
            hash_keys &= set(report["hashes"])
        hash_labels = [label for label, _ in hash_reports]
        for path in sorted(hash_keys):
            digests = [report["hashes"][path] for _, report in hash_reports]
            if len(set(digests)) > 1:
                add("hash", path, _values(hash_labels, digests))

    # An empty list order means the wrapper did not execute a listing case.
    order_reports = [(label, tuple(report["list_order"])) for label, report in zip(labels, reports)
                     if report["list_order"]]
    if len(order_reports) >= 2 and len({order for _, order in order_reports}) > 1:
        add("list_order", "root listing",
            _values([label for label, _ in order_reports], [list(order) for _, order in order_reports]))

    return {
        "mode": mode,
        "ok": not differences,
        "reports": labels,
        "compared_cases": compared,
        "differences": differences,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="KylinDriver E2E report tool")
    sub = parser.add_subparsers(dest="command", required=True)

    validate_parser = sub.add_parser("validate", help="validate report documents")
    validate_parser.add_argument("reports", nargs="+")

    diff_parser = sub.add_parser("diff", help="compare report documents")
    diff_parser.add_argument("--mode", choices=MODES, default="xl01")
    diff_parser.add_argument("--json-out", default="")
    diff_parser.add_argument("reports", nargs="+")

    args = parser.parse_args(argv)

    if args.command == "validate":
        failed = False
        for path in args.reports:
            problems = validate(load(path))
            if problems:
                failed = True
                print(f"INVALID {path}")
                for problem in problems:
                    print(f"  - {problem}")
            else:
                print(f"ok      {path}")
        return 1 if failed else 0

    reports = [load(path) for path in args.reports]
    for path, report in zip(args.reports, reports):
        problems = validate(report)
        if problems:
            print(f"INVALID {path}")
            for problem in problems:
                print(f"  - {problem}")
            return 1

    result = diff(reports, mode=args.mode)
    if args.json_out:
        write(args.json_out, result)
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
