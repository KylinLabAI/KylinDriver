"""Gate for the cross-language corpus: run `XE-01` … `XE-20` and prove the tooling.

`e2e_report.py` is the Phase 0 reference adapter; this module is the gate that
makes it part of `python scripts/build.py test --lang rust`:

- the report validates against the frozen schema,
- every corpus id appears exactly once and none fails,
- the evidence (hashes, list order) matches the corpus,
- the diff tool says identical documents agree and detects a regression,
- the subset modes (`XL-03`/`XL-04`) only compare local-only cases,
- a baseline report (all cases skipped) is schema-valid and diffs clean.
"""

from __future__ import annotations

import copy
import json
import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
for extra in (REPO / "test" / "runners", REPO / "test" / "e2e"):
    if str(extra) not in sys.path:
        sys.path.insert(0, str(extra))

import e2e_report  # noqa: E402
import report as report_mod  # noqa: E402


class E2EReportGate(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        os.environ.setdefault("KYLINDRIVER_CRED_STORE", "memory")
        # The C ABI is the reference every wrapper report is diffed against.
        cls.target = e2e_report.run(language="abi")
        cls.report = report_mod.load(cls.target)
        cls.problems = report_mod.validate(cls.report)
        cls.scratch = Path(
            tempfile.mkdtemp(prefix="kylindriver-report-", dir=tempfile.gettempdir())
        )

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.scratch, ignore_errors=True)

    # -- the run itself -----------------------------------------------------

    def test_report_matches_the_frozen_schema(self) -> None:
        self.assertEqual(self.problems, [])

    def test_every_corpus_id_appears_once(self) -> None:
        ids = [case["id"] for case in self.report["cases"]]
        self.assertEqual(ids, e2e_report.CASE_ORDER)

    def test_no_case_fails(self) -> None:
        failures = [case for case in self.report["cases"] if case["status"] == "fail"]
        self.assertEqual(failures, [], f"cases failed: {failures}")
        for case in self.report["cases"]:
            if case["status"] == "skip":
                self.assertTrue(case["detail"], f"{case['id']} skipped without a reason")

    def test_evidence_matches_the_corpus(self) -> None:
        expected_hashes = {
            "notes/hello.txt": "07f7acd87330e8576802ffcd893971921691d22f64f85e8cf523c5f020ccc396",
            "文档/笔记.txt": "7b72dce648c9823e971f3eeea3aaddec23383dff8e5ec8d26ba18d8ba305d101",
            "bin/blob.bin": "40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880",
        }
        for path, digest in expected_hashes.items():
            self.assertEqual(self.report["hashes"].get(path), digest, path)
        self.assertEqual(self.report["list_order"], e2e_report.ROOT_LISTING)

    # -- the diff tool ------------------------------------------------------

    def test_diff_accepts_identical_documents(self) -> None:
        twin = copy.deepcopy(self.report)
        twin["language"] = "reference-copy"
        result = report_mod.diff([self.report, twin], mode="xl01")
        self.assertTrue(result["ok"], result["differences"])
        executed = [case["id"] for case in self.report["cases"] if case["status"] != "skip"]
        self.assertEqual(result["compared_cases"], len(executed))

    def test_diff_detects_a_case_and_hash_regression(self) -> None:
        broken = copy.deepcopy(self.report)
        broken["language"] = "regressed"
        for case in broken["cases"]:
            if case["id"] == "XE-10":
                case["status"] = "fail"
                case["code"] = "KD_E_INTERNAL"
        broken["hashes"]["notes/hello.txt"] = "0" * 64
        result = report_mod.diff([self.report, broken], mode="xl01")
        self.assertFalse(result["ok"])
        kinds = {(item["kind"], item["subject"]) for item in result["differences"]}
        self.assertIn(("case_status", "XE-10"), kinds)
        self.assertIn(("case_code", "XE-10"), kinds)
        self.assertIn(("hash", "notes/hello.txt"), kinds)

    def test_subset_modes_compare_only_local_cases(self) -> None:
        twin = copy.deepcopy(self.report)
        twin["language"] = "wasm"
        result = report_mod.diff([self.report, twin], mode="xl03")
        executed = [
            case["id"] for case in self.report["cases"]
            if case["status"] != "skip" and case["id"] in report_mod.local_only_cases()
        ]
        self.assertEqual(result["compared_cases"], len(executed))
        self.assertTrue(result["ok"])

        broken = copy.deepcopy(twin)
        for case in broken["cases"]:
            if case["id"] == "XE-07":
                case["status"] = "fail"
        result = report_mod.diff([self.report, broken], mode="xl03")
        self.assertFalse(result["ok"])
        self.assertIn(
            ("case_status", "XE-07"),
            {(item["kind"], item["subject"]) for item in result["differences"]},
        )

        # A case outside the local-only set is not compared in this mode.
        network = copy.deepcopy(twin)
        for case in network["cases"]:
            if case["id"] == "XE-05":
                case["status"] = "fail"
        result = report_mod.diff([self.report, network], mode="xl03")
        self.assertTrue(result["ok"], result["differences"])

    def test_baseline_report_is_valid_and_diffs_clean(self) -> None:
        empty = report_mod.baseline(
            language="go",
            platform=self.report["platform"],
            wrapper_version="0.1.0",
            core_version=self.report["core_version"],
            detail="suite does not execute the shared corpus yet",
        )
        self.assertEqual(report_mod.validate(empty), [])
        result = report_mod.diff([self.report, empty], mode="xl01")
        self.assertTrue(result["ok"], result["differences"])
        self.assertEqual(result["compared_cases"], 0)

    def test_report_round_trips_through_disk(self) -> None:
        target = self.scratch / "report.json"
        report_mod.write(target, self.report)
        reloaded = json.loads(target.read_text(encoding="utf-8"))
        self.assertEqual(report_mod.validate(reloaded), [])
        self.assertEqual(reloaded, self.report)


if __name__ == "__main__":
    unittest.main(verbosity=2)
