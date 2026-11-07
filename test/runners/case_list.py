"""Executor for the shared golden corpus (`test/case_lists/core.json`).

Both conformance suites hand this the same corpus and an adapter for the entry
under test (raw C ABI or a language binding). Case order is significant — later
cases read paths written by earlier ones — so the corpus always runs in file
order and the first mismatch fails the run with the case `id`.
"""

from __future__ import annotations

import base64
import hashlib
import json
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CASE_LIST = REPO / "test" / "case_lists" / "core.json"


class CaseFailure(AssertionError):
    """An operation failed with a `KD_E_*` code reported by the adapter."""

    def __init__(self, name: str, message: str = "") -> None:
        self.name = name
        self.message = message
        super().__init__(f"{name}: {message}" if message else name)


def load() -> list[dict]:
    data = json.loads(CASE_LIST.read_text(encoding="utf-8"))
    if data.get("schema") not in (1, 2):
        raise AssertionError(f"{CASE_LIST}: unsupported schema {data.get('schema')!r}")
    cases = data.get("cases", [])
    if not cases:
        raise AssertionError(f"{CASE_LIST}: no cases")
    return cases


def payload_of(case: dict) -> bytes | None:
    if "payload_utf8" in case:
        return case["payload_utf8"].encode("utf-8")
    if "payload_base64" in case:
        return base64.b64decode(case["payload_base64"], validate=True)
    return None


def run(cases: list[dict], adapter) -> list[dict]:
    """Execute every case through `adapter`, returning one observation per case.

    The observations are the comparable surface: the payload hash for `get`, the
    ordered paths for `list`, the typed error name for an error case. Two adapters
    observing the same corpus must return equal lists.
    """
    observations: list[dict] = []
    for case in cases:
        try:
            observations.append(_run_case(case, adapter))
        except AssertionError as err:
            raise AssertionError(f"{case['id']}: {err}") from err
    return observations


def _run_case(case: dict, adapter) -> dict:
    op = case["op"]
    path = case.get("path", "")
    expect_error = case.get("expect_error")

    try:
        if op == "put":
            payload = payload_of(case)
            payload = b"x" if payload is None else payload
            adapter.put(path, payload)
            result = payload
        elif op == "get":
            result = adapter.get(path)
        elif op == "list":
            result = adapter.list(path)
        elif op == "delete":
            adapter.delete(path)
            result = None
        else:
            raise AssertionError(f"unknown op {op!r}")
    except CaseFailure as err:
        if expect_error is None:
            raise AssertionError(f"unexpected {err.name} ({err.message})") from err
        if err.name != expect_error:
            raise AssertionError(f"expected {expect_error}, got {err.name}") from err
        return {"id": case["id"], "op": op, "error": err.name}

    if expect_error is not None:
        raise AssertionError(f"expected {expect_error}, operation succeeded")

    if op in ("put", "get"):
        digest = hashlib.sha256(result).hexdigest()
        if op == "get" and "sha256" in case and digest != case["sha256"]:
            raise AssertionError(f"sha256 {digest} != {case['sha256']}")
        return {"id": case["id"], "op": op, "path": path, "sha256": digest}
    if op == "list":
        paths = list(result)
        if "expected_paths" in case and paths != case["expected_paths"]:
            raise AssertionError(f"paths {paths} != {case['expected_paths']}")
        return {"id": case["id"], "op": op, "path": path, "paths": paths}
    return {"id": case["id"], "op": op}
