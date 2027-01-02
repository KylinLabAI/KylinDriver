"""End-to-end tests for the Python ctypes wrapper against a real WebDAV server.

Run from the repo root after ``python scripts/build.py build``::

    python -m unittest discover -s wrappers/python/tests -v
"""

from __future__ import annotations

import base64
import hashlib
import json
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

# Headless CI has no OS secure store; keep credentials in process memory.
os.environ.setdefault("KYLINDRIVER_CRED_STORE", "memory")

from kylindriver import (  # noqa: E402
    Client,
    KD_E_INVALID_ARG,
    KD_E_NOT_FOUND,
    KD_E_VAULT,
    KylinDriverError,
    version,
)
from webdav_server import DavServer  # noqa: E402

SERVER = DavServer()
CASE_LIST = Path(__file__).resolve().parents[3] / "test" / "case_lists" / "core.json"
REPORT_SCHEMA = 1  # frozen by sdk-wrapper-e2e-plan.md Phase 0


def payload_of(case: dict) -> bytes:
    if "payload_utf8" in case:
        return case["payload_utf8"].encode("utf-8")
    if "payload_base64" in case:
        return base64.b64decode(case["payload_base64"], validate=True)
    return b"x"  # error cases still need a non-empty body


def emit_report(cases: list[dict], hashes: dict[str, str], list_order: list[str]) -> None:
    """Write the cross-language report when the build engine asks for one."""
    target = os.environ.get("KYLINDRIVER_REPORT_PATH")
    if not target:
        return
    report = {
        "schema": REPORT_SCHEMA,
        "platform": os.environ.get("KYLINDRIVER_PLATFORM", ""),
        "language": "python",
        "wrapper_version": os.environ.get("KYLINDRIVER_WRAPPER_VERSION", "0.1.2"),
        "core_version": os.environ.get("KYLINDRIVER_CORE_VERSION", "unknown"),
        "cases": cases,
        "hashes": dict(sorted(hashes.items())),
        "list_order": list_order,
    }
    path = Path(target)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def wait_for(what: str, predicate, timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {what}")


class WrapperTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.url = SERVER.url

    def setUp(self) -> None:
        SERVER.reset()
        self.temp = tempfile.TemporaryDirectory(prefix="kylindriver-py-")
        self.client = Client(self.temp.name, interval_ms=0)
        self.provider = self.client.connect(
            "webdav",
            label="Test DAV",
            endpoint=self.url,
            username="alice",
            password="app-password",
        )

    def tearDown(self) -> None:
        self.client.close()
        self.temp.cleanup()

    def test_roundtrip_list_and_delete(self) -> None:
        self.provider.put("a.txt", b"hello")
        self.assertEqual(self.provider.get("a.txt"), b"hello")

        wait_for("upload", lambda: SERVER.bytes_of("a.txt") == b"hello")
        page = self.provider.list("")
        item = next(item for item in page["items"] if item["path"] == "a.txt")
        self.assertEqual(item["size"], 5)
        self.assertTrue(item["local"])
        self.assertIn(item["state"], {"clean", "local_dirty"})

        self.provider.delete("a.txt")
        wait_for("remote delete", lambda: SERVER.bytes_of("a.txt") is None)
        with self.assertRaises(KylinDriverError) as caught:
            self.provider.get("a.txt")
        self.assertEqual(caught.exception.code, KD_E_NOT_FOUND)

    def test_unicode_paths_and_nested_folders(self) -> None:
        path = "文档/笔记.txt"
        self.provider.put(path, "你好，KylinDriver".encode("utf-8"))
        self.assertEqual(
            self.provider.get(path), "你好，KylinDriver".encode("utf-8")
        )
        wait_for(
            "nested upload",
            lambda: SERVER.bytes_of(path) == "你好，KylinDriver".encode("utf-8"),
        )
        paths = [item["path"] for item in self.provider.list("文档")["items"]]
        self.assertIn(path, paths)

    def test_golden_case_list(self) -> None:
        """Run the shared cross-language corpus through this wrapper (TASK-505)."""
        corpus = json.loads(CASE_LIST.read_text(encoding="utf-8"))
        # Schema 2 adds the behavioural `e2e` block; the `cases` reach below is unchanged.
        self.assertIn(corpus["schema"], (1, 2))

        cases: list[dict] = []
        hashes: dict[str, str] = {}
        list_order: list[str] = []

        for case in corpus["cases"]:
            case_id = case["id"]
            op = case["op"]
            expect_error = case.get("expect_error")

            try:
                result = self._run_case(case)
            except KylinDriverError as err:
                if expect_error is None:
                    self.fail(f"{case_id}: unexpected {err.name}: {err.message}")
                self.assertEqual(err.name, expect_error, case_id)
                cases.append(
                    {
                        "id": case_id,
                        "status": "pass",
                        "detail": "typed error matched",
                        "code": err.name,
                    }
                )
                continue

            if expect_error is not None:
                self.fail(f"{case_id}: expected {expect_error}, operation succeeded")

            if op == "get" and "sha256" in case:
                self.assertEqual(
                    hashlib.sha256(result).hexdigest(), case["sha256"], case_id
                )
            if "expected_paths" in case:
                self.assertEqual(
                    [item["path"] for item in result["items"]],
                    case["expected_paths"],
                    case_id,
                )

            if op == "put":
                hashes[case["path"]] = hashlib.sha256(payload_of(case)).hexdigest()
            elif op == "get":
                hashes[case["path"]] = hashlib.sha256(result).hexdigest()
            elif op == "list" and case["path"] == "":
                list_order = [item["path"] for item in result["items"]]
            cases.append(
                {"id": case_id, "status": "pass", "detail": "operation matched the corpus"}
            )

        wait_for("golden delete", lambda: SERVER.bytes_of("bin/blob.bin") is None)
        emit_report(cases, hashes, list_order)

    def _run_case(self, case: dict):
        op = case["op"]
        path = case["path"]
        if op == "put":
            if "payload_utf8" in case:
                payload = case["payload_utf8"].encode("utf-8")
            elif "payload_base64" in case:
                payload = base64.b64decode(case["payload_base64"], validate=True)
            else:
                payload = b"x"  # error cases still need a non-empty body
            self.provider.put(path, payload)
            return None
        if op == "get":
            return self.provider.get(path)
        if op == "list":
            return self.provider.list(path)
        if op == "delete":
            self.provider.delete(path)
            return None
        raise AssertionError(f"{case['id']}: unknown op {op!r}")

    def test_invalid_input_maps_to_typed_error(self) -> None:
        with self.assertRaises(KylinDriverError) as caught:
            self.provider.put("../escape", b"x")
        self.assertEqual(caught.exception.code, KD_E_INVALID_ARG)
        self.assertEqual(caught.exception.name, "KD_E_INVALID_ARG")

        with self.assertRaises(KylinDriverError) as caught:
            self.provider.get("")
        self.assertEqual(caught.exception.code, KD_E_INVALID_ARG)

    def test_chooser_version_and_auth(self) -> None:
        rows = self.client.providers()
        self.assertEqual(len(rows), 5)
        self.assertIn("webdav", [row["kind"] for row in rows])
        self.assertEqual(version(), 0x0000_0102)

        self.provider.put("auth.txt", b"x")
        wait_for("authenticated upload", lambda: SERVER.bytes_of("auth.txt") == b"x")
        self.assertTrue(
            any(header.startswith("Basic ") for header in SERVER.auth_headers())
        )

    def test_provider_close_is_non_destructive_and_remove_deletes(self) -> None:
        self.provider.put("keep.txt", b"keep")
        wait_for("upload", lambda: SERVER.bytes_of("keep.txt") == b"keep")

        # Closing a handle only releases it; configuration and credentials stay.
        self.provider.close()
        self.assertTrue(self.provider._closed)
        with self.assertRaises(RuntimeError):
            self.provider.get("keep.txt")

        replacement = self.client.connect(
            "webdav", endpoint=self.url, username="alice", password="app-password"
        )
        replacement.put("other.txt", b"other")
        wait_for("second provider upload", lambda: SERVER.bytes_of("other.txt") == b"other")

        # Removal is the explicit destructive operation.
        replacement.remove()
        with self.assertRaises(RuntimeError):
            replacement.put("after-remove.txt", b"x")

    def test_status_callback_stream(self) -> None:
        events: list[dict] = []
        self.client.on_status(events.append)
        try:
            self.provider.put("status.txt", b"s")
            self.provider.sync()
            wait_for("status event", lambda: bool(events))
            self.assertTrue(
                any(event["state"] in {"syncing", "idle", "progress"} for event in events)
            )
            # Flush-level events are global (empty provider id); a sync pass
            # reports the provider it is aligning.
            wait_for(
                "provider-scoped status",
                lambda: any(event["provider_id"] for event in events),
            )
        finally:
            self.client.off_status()

    def test_vault_seals_remote_bytes(self) -> None:
        self.provider.vault_enable("correct horse")
        self.assertTrue(self.provider.vault_status())

        secret = b"top secret"
        self.provider.put("secret.txt", secret)
        wait_for("sealed upload", lambda: SERVER.bytes_of("secret.txt") is not None)
        remote = SERVER.bytes_of("secret.txt")
        self.assertEqual(remote[0], 0x01)
        self.assertNotIn(secret, remote)

        self.assertEqual(self.provider.get("secret.txt"), secret)

        with self.assertRaises(KylinDriverError) as caught:
            self.provider.vault_disable("wrong")
        self.assertEqual(caught.exception.code, KD_E_VAULT)
        self.assertTrue(self.provider.vault_status())

        self.provider.vault_disable("correct horse")
        wait_for(
            "plaintext upload",
            lambda: SERVER.bytes_of("secret.txt") == secret,
        )
        self.assertFalse(self.provider.vault_status())


if __name__ == "__main__":
    unittest.main(verbosity=2)
