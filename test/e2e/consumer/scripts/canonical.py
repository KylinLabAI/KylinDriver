"""Canonical result payload and separate environment report for the consumer E2E layer.

The compared payload holds only the ``results`` array: UTF-8, sorted keys, fixed
separators, no timestamps, absolute paths, host names or environment metadata.
Environment metadata lives in a separate report file. See
``sdk-e2e-sample-app-matrix.md`` section 5.3.

This module lives INSIDE the consumer subtree: the E2E helpers must not import
from the SDK repo's other test trees.
"""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any

EXIT_OK = 0
EXIT_FUNCTIONAL = 1
EXIT_ENVIRONMENT = 2

RESULT_KEYS = frozenset({"case_id", "ok", "error_code", "value"})
CASE_ID = re.compile(r"^C\d{2}$")
ENVIRONMENT_KEYS = (
    "product", "sdk_version", "platform", "language", "binding",
    "native_loaded", "runner",
)


class ContractError(ValueError):
    """A result payload or environment report violates the E2E contract."""


def canonical_json(obj: Any) -> str:
    return json.dumps(obj, ensure_ascii=False, sort_keys=True,
                      separators=(",", ":")) + "\n"


def validate_results(rows: Any) -> list:
    if not isinstance(rows, list) or not rows:
        raise ContractError("results must be a non-empty array")
    ids = []
    for row in rows:
        if not isinstance(row, dict):
            raise ContractError("each result must be an object")
        if set(row) != RESULT_KEYS:
            raise ContractError(
                "result row keys must be exactly %s; environment metadata belongs "
                "in the separate report" % sorted(RESULT_KEYS))
        if not isinstance(row["case_id"], str) or not CASE_ID.match(row["case_id"]):
            raise ContractError("case_id must match C01..C99")
        if not isinstance(row["ok"], bool):
            raise ContractError("ok must be a boolean")
        if not isinstance(row["error_code"], int) or isinstance(row["error_code"], bool):
            raise ContractError("error_code must be an integer")
        value = row["value"]
        if value is not None and not isinstance(value, (str, int, float, bool)):
            raise ContractError("value must be a JSON scalar")
        ids.append(row["case_id"])
    if len(set(ids)) != len(ids):
        raise ContractError("duplicate case_id in results")
    return rows


def results_payload(rows: Any) -> dict:
    return {"results": validate_results(rows)}


def write_results(path: Any, rows: Any) -> Path:
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(canonical_json(results_payload(rows)).encode("utf-8"))
    return target


def write_environment(path: Any, env: dict) -> Path:
    missing = [key for key in ENVIRONMENT_KEYS if key not in env]
    if missing:
        raise ContractError("environment report is missing %s" % missing)
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(canonical_json(env).encode("utf-8"))
    return target


def assert_native_loaded(env: dict) -> None:
    if env.get("native_loaded") is not True:
        raise ContractError(
            "native_loaded must be asserted true by the wrapper/runtime; "
            "a pure-language fallback is a functional failure")


def read_results(path: Any) -> bytes:
    target = Path(path)
    if not target.is_file():
        raise ContractError("missing results file: %s" % target)
    # A Windows app may write CRLF; the canonical payload is defined with LF.
    # Normalise the line endings once so byte-identical comparison is portable.
    raw = target.read_bytes().replace(b"\r\n", b"\n")
    payload = json.loads(raw.decode("utf-8"))
    if set(payload) != {"results"}:
        raise ContractError("results payload must contain only the results array")
    validate_results(payload["results"])
    return raw


def compare_result_files(golden_path: Any, actual_path: Any) -> tuple:
    """Byte-identical comparison of two canonical result payloads."""
    golden = read_results(golden_path)
    actual = read_results(actual_path)
    if golden == actual:
        return True, "byte-identical"
    return False, "results payload is not byte-identical to the golden"
