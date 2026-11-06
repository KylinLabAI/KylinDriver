"""Wrapper conformance: coverage registry + binding/ABI parity on the shared corpus.

Two duties:

1. **No silent gap** — `wrappers.json` must account for every shipped binding under
   `wrappers/`, and every entry it declares must exist. A new binding that never
   states how it covers `test/case_lists/core.json` fails this suite.
2. **Parity** — the Python binding (runnable in-process with the stdlib only) must
   return observations byte-identical to the raw C ABI: same payload hashes, same
   list ordering, same typed errors.
"""

from __future__ import annotations

import json
import shutil
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
sys.path.insert(0, str(REPO / "test" / "runners"))
sys.path.insert(0, str(REPO / "wrappers" / "python"))
sys.path.insert(0, str(REPO / "wrappers" / "python" / "tests"))

import abi  # noqa: E402
import case_list  # noqa: E402
import env  # noqa: E402
from kylindriver import Client, KylinDriverError  # noqa: E402
from webdav_server import DavServer  # noqa: E402

REGISTRY = HERE / "wrappers.json"


def registry() -> dict:
    data = json.loads(REGISTRY.read_text(encoding="utf-8"))
    if data.get("schema") != 1:
        raise AssertionError(f"{REGISTRY}: unsupported schema {data.get('schema')!r}")
    return data


class PythonWrapperAdapter:
    """The corpus adapter for the ctypes binding; typed errors become CaseFailure."""

    def __init__(self, provider) -> None:
        self.provider = provider

    def _call(self, func, *args):
        try:
            return func(*args)
        except KylinDriverError as err:
            raise case_list.CaseFailure(err.name, err.message) from err

    def put(self, path: str, payload: bytes) -> None:
        self._call(self.provider.put, path, payload)

    def get(self, path: str) -> bytes:
        return self._call(self.provider.get, path)

    def list(self, prefix: str) -> list[str]:
        page = self._call(self.provider.list, prefix)
        return [item["path"] for item in page["items"]]

    def delete(self, path: str) -> None:
        self._call(self.provider.delete, path)


class WrapperConformance(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        env.configure_headless_environment()

    def test_registry_covers_every_shipped_wrapper(self) -> None:
        shipped = sorted(
            item.name for item in (REPO / "wrappers").iterdir() if item.is_dir()
        )
        registered = sorted(entry["lang"] for entry in registry()["wrappers"])
        self.assertEqual(
            registered,
            shipped,
            "wrappers.json must list every shipped binding exactly once",
        )

    def test_registry_entries_exist(self) -> None:
        for entry in registry()["wrappers"]:
            path = REPO / entry["entry"]
            self.assertTrue(
                path.exists(), f"{entry['lang']}: missing conformance entry {path}"
            )

    def test_wrapper_suite_entries_use_the_shared_corpus(self) -> None:
        # A `wrapper-suite` claim means that suite runs the shared corpus itself;
        # if it stops referencing it, the claim (and cases.json) would be stale.
        for entry in registry()["wrappers"]:
            if entry["case_list"] != "wrapper-suite":
                continue
            text = (REPO / entry["entry"]).read_text(encoding="utf-8")
            self.assertIn("case_lists", text, f"{entry['lang']}: no shared case list")
            self.assertIn("core.json", text, f"{entry['lang']}: no shared case list")

    def test_python_wrapper_matches_raw_abi(self) -> None:
        cases = case_list.load()
        server = DavServer()
        abi_root = env.runtime_dir("wrapper-parity-abi")
        wrapper_root = env.runtime_dir("wrapper-parity-python")

        abi_client = abi.AbiClient(
            data_dir=abi_root, endpoint=server.url, label="Parity reference NAS"
        )
        try:
            abi_observations = case_list.run(cases, abi_client)
        finally:
            abi_client.close()

        server.reset()

        wrapper = Client(str(wrapper_root), interval_ms=0)
        provider = None
        try:
            provider = wrapper.connect(
                "webdav",
                label="Parity wrapper NAS",
                endpoint=server.url,
                username="alice",
                password="app-password",
            )
            wrapper_observations = case_list.run(cases, PythonWrapperAdapter(provider))
        finally:
            if provider is not None:
                provider.close()
            wrapper.close()
            server.close()
            shutil.rmtree(abi_root, ignore_errors=True)
            shutil.rmtree(wrapper_root, ignore_errors=True)

        self.assertEqual(wrapper_observations, abi_observations)


if __name__ == "__main__":  # pragma: no cover
    unittest.main()
