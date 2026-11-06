"""Core conformance: the shared golden corpus straight through the raw C ABI.

No language binding is imported here — the adapter in `test/runners/abi.py`
mirrors the generated `kylindriver.h`, so this suite proves the kernel itself
produces the golden bytes, hashes, list ordering and typed errors. Wrapper
parity is asserted separately in `test/wrappers/`.
"""

from __future__ import annotations

import shutil
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
sys.path.insert(0, str(REPO / "test" / "runners"))
sys.path.insert(0, str(REPO / "wrappers" / "python" / "tests"))

import abi  # noqa: E402
import case_list  # noqa: E402
import env  # noqa: E402
from webdav_server import DavServer  # noqa: E402


class CoreCaseList(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        env.configure_headless_environment()

    def setUp(self) -> None:
        self.server = DavServer()
        self.root = env.runtime_dir("core-case-list")
        self.client = abi.AbiClient(
            data_dir=self.root,
            endpoint=self.server.url,
            label="Core conformance NAS",
        )

    def tearDown(self) -> None:
        self.client.close()
        self.server.close()
        shutil.rmtree(self.root, ignore_errors=True)

    def test_shared_case_list_matches_golden_values(self) -> None:
        cases = case_list.load()
        observations = case_list.run(cases, self.client)

        # One observation per case, in corpus order — a missing case would let a
        # regression hide behind a shorter run.
        self.assertEqual([item["id"] for item in observations], [case["id"] for case in cases])

        by_id = {item["id"]: item for item in observations}
        for case in cases:
            expected_error = case.get("expect_error")
            if expected_error is not None:
                self.assertEqual(by_id[case["id"]]["error"], expected_error)


if __name__ == "__main__":  # pragma: no cover
    unittest.main()
