"""Offline regression tests for the SDK standards contract layer.

These tests never touch the network, KylinArtifacts or a language toolchain;
they are the offline gate for the contracts introduced by TODO-011.
"""

from __future__ import annotations

import ast
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
CONSUMER = REPO_ROOT / "test" / "e2e" / "consumer"
SCRIPTS = CONSUMER / "scripts"
sys.path.insert(0, str(REPO_ROOT / "test"))
sys.path.insert(0, str(SCRIPTS))
import canonical  # noqa: E402
from tools import manifest  # noqa: E402


def load(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def build_module():
    spec = importlib.util.spec_from_file_location(
        "kd_build_under_test", REPO_ROOT / "scripts" / "build.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def e2e_run_module():
    spec = importlib.util.spec_from_file_location(
        "kd_e2e_run_under_test", SCRIPTS / "run.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class CaseSetTests(unittest.TestCase):
    def setUp(self):
        self.cases = load(CONSUMER / "cases" / "v1.json")
        self.golden_path = CONSUMER / "golden" / "v1.json"
        self.golden = load(self.golden_path)

    def test_small_deterministic_case_set_tied_to_abi_major(self):
        self.assertEqual(self.cases["case_set"], "v1")
        self.assertEqual(self.cases["abi_major"], 1)
        ids = [case["id"] for case in self.cases["cases"]]
        self.assertEqual(ids, ["C%02d" % n for n in range(1, 10)])
        for case in self.cases["cases"]:
            self.assertEqual(set(case["expected"]), {"ok", "error_code", "value"})
            self.assertIsInstance(case["expected"]["ok"], bool)
            self.assertIsInstance(case["expected"]["error_code"], int)
            self.assertIn("api", case)
            self.assertNotIn("timestamp", case)
            self.assertNotIn("network", case)

    def test_golden_is_canonical_and_matches_the_fixed_literals(self):
        expected_rows = [
            {"case_id": case["id"], **case["expected"]}
            for case in self.cases["cases"]
        ]
        canonical_bytes = canonical.canonical_json(
            canonical.results_payload(expected_rows)).encode("utf-8")
        self.assertEqual(canonical.read_results(self.golden_path), canonical_bytes)
        self.assertEqual(self.golden["results"], expected_rows)

    def test_negative_case_is_declared_as_a_separate_mode(self):
        negative = [case for case in self.cases["cases"]
                    if case.get("mode") == "negative-missing-lib"]
        self.assertEqual([case["id"] for case in negative], ["C08"])


class CanonicalContractTests(unittest.TestCase):
    def test_result_rows_reject_environment_metadata(self):
        row = {"case_id": "C01", "ok": True, "error_code": 0, "value": "x"}
        self.assertEqual(set(canonical.validate_results([row])[0]), set(row))
        noisy = dict(row, timestamp="2026-11-10", platform="windows-x64")
        with self.assertRaises(canonical.ContractError):
            canonical.validate_results([noisy])

    def test_byte_identical_comparison_catches_a_changed_value(self):
        golden = CONSUMER / "golden" / "v1.json"
        with tempfile.TemporaryDirectory() as tmp:
            same = Path(tmp) / "same.json"
            same.write_bytes(golden.read_bytes())
            ok, _ = canonical.compare_result_files(golden, same)
            self.assertTrue(ok)

            changed = load(golden)
            changed["results"][1]["value"] = "different"
            different = Path(tmp) / "different.json"
            different.write_bytes(
                canonical.canonical_json(changed).encode("utf-8"))
            ok, reason = canonical.compare_result_files(golden, different)
            self.assertFalse(ok)
            self.assertIn("byte-identical", reason)

    def test_environment_report_is_separate_and_native_load_is_asserted(self):
        env = {
            "product": "kylindriver", "sdk_version": "v0.1.0-rc1",
            "platform": "windows-x64", "language": "python", "binding": "ctypes",
            "native_loaded": True, "runner": "windows-x64",
        }
        canonical.assert_native_loaded(env)
        with self.assertRaises(canonical.ContractError):
            canonical.assert_native_loaded(dict(env, native_loaded=False))
        with self.assertRaises(canonical.ContractError):
            canonical.write_environment("/not/used", {"product": "kylindriver"})


class MatrixAndPinTests(unittest.TestCase):
    def test_matrix_covers_eleven_apps_six_platforms_eleven_languages(self):
        matrix = load(CONSUMER / "apps" / "matrix.json")
        apps = matrix["apps"]
        self.assertEqual(len(apps), 11)
        self.assertEqual(matrix["coverage"]["apps"], 11)
        self.assertEqual(matrix["coverage"]["platforms"], 6)
        self.assertEqual(matrix["coverage"]["languages"], 11)
        self.assertEqual(sum(a["kind"] == "platform-primary" for a in apps), 6)
        self.assertEqual(sum(a["kind"] == "language-primary" for a in apps), 5)
        self.assertEqual(len({a["name"] for a in apps}), 11)
        self.assertEqual(len({a["language"] for a in apps}), 11)
        self.assertEqual(
            {a["cell"] for a in apps},
            {"P1", "P2", "P3", "P4", "P5", "P6", "L1", "L2", "L3", "L4", "L5"})

    def test_declaration_and_evidence_are_pinned_with_real_checksums(self):
        declaration = load(CONSUMER / "kylinartifacts.json")
        evidence = load(CONSUMER / "published-assets.json")
        pinned = declaration["dependencies"][0]["version"]
        self.assertEqual(pinned, "v0.1.0-rc1")
        self.assertEqual(evidence["kind"], "published-asset-evidence")
        self.assertEqual(evidence["version"], pinned)
        self.assertEqual(evidence["git_tag"], "kylindriver-v0.1.0-rc1")
        self.assertGreaterEqual(len(evidence["assets"]), 14)
        for asset in evidence["assets"]:
            self.assertEqual(len(asset["sha256"]), 64)
            self.assertTrue(all(c in "0123456789abcdef" for c in asset["sha256"]))
            self.assertEqual(asset["filename"].count(pinned), 1)
            self.assertIn(asset["layer"], ("core", "wrapper"))
        platforms = {asset["platform"] for asset in evidence["assets"]}
        for slug in ("windows-x64", "linux-x64", "darwin-x64", "darwin-arm64",
                     "ios-arm64", "android-arm64", "ohos-arm64"):
            self.assertIn(slug, platforms)

    def test_evidence_matches_committed_producer_fixture(self):
        """Always-on offline producer to consumer regression (works in CI)."""
        fixture = load(REPO_ROOT / "test" / "fixtures" /
                       "kylindriver-v0.1.0-rc1-published-manifest.json")
        evidence = load(CONSUMER / "published-assets.json")
        self.assertEqual(fixture["schema_version"], "1.1.0")
        self.assertEqual(fixture["git_tag"], evidence["git_tag"])
        produced = {a["filename"]: (a["platform"], a["layer"], a["sha256"])
                    for a in fixture["assets"]}
        consumed = {a["filename"]: (a["platform"], a["layer"], a["sha256"])
                    for a in evidence["assets"]}
        self.assertEqual(consumed, produced)
        round_trip = manifest.round_trip(fixture)
        self.assertEqual(round_trip["schema_version"], "1.1.0")
        self.assertEqual(len(round_trip["assets"]), 14)
        self.assertEqual(round_trip["assets"][0]["filename"],
                         fixture["assets"][0]["filename"])

    def test_evidence_matches_the_real_central_store_manifest(self):
        """Extra host-only check: the committed fixture is real published data."""
        roots = [os.path.expanduser(os.environ.get(name, ""))
                 for name in ("KYLIN_OPC_DIR", "KYLINARTIFACTS_DIR",
                              "KYLIN_APP_DIR")]
        resolver = os.environ.get("KYLIN_RESOLVER_SKILL_DIR", "")
        if resolver:
            roots.append(str(Path(resolver).resolve().parents[2]))
        candidates = [Path(root) / "KylinArtifacts" / "manifest.json" for root in roots
                      if root]
        candidates += [Path(root) / "manifest.json" for root in roots if root]
        source = next((p for p in candidates if p.is_file()), None)
        if source is None:
            self.skipTest("central-store manifest not reachable in this environment")
        rows = load(source)
        entry = next((row for row in rows
                      if row.get("product") == "kylindriver"
                      and row.get("version") == "v0.1.0-rc1"), None)
        self.assertIsNotNone(entry, "published kylindriver v0.1.0-rc1 entry missing")
        real = {a["filename"]: (a["platform"], a["sha256"]) for a in entry["assets"]}
        evidence = load(CONSUMER / "published-assets.json")
        fixture = load(REPO_ROOT / "test" / "fixtures" /
                       "kylindriver-v0.1.0-rc1-published-manifest.json")
        for asset in evidence["assets"] + fixture["assets"]:
            self.assertIn(asset["filename"], real)
            self.assertEqual((asset["platform"], asset["sha256"]),
                             real[asset["filename"]],
                             "%s drifts from the published manifest" % asset["filename"])
        self.assertEqual(len(evidence["assets"]), len(real))
        self.assertEqual(len(fixture["assets"]), len(real))

    def test_kyart_lock_validation_rejects_a_fake_or_missing_lock(self):
        runner = e2e_run_module()
        with tempfile.TemporaryDirectory() as tmp:
            fake = Path(tmp) / "fake.lock"
            fake.write_text(canonical.canonical_json({
                "schema_version": "1.0.0", "product": "kylindriver",
                "version": "v0.1.0-rc1", "assets": [],
            }), encoding="utf-8")
            with self.assertRaises(canonical.ContractError):
                runner.validate_kyart_lock(fake, "v0.1.0-rc1")
            with self.assertRaises(canonical.ContractError):
                runner.validate_kyart_lock(Path(tmp) / "absent.lock", "v0.1.0-rc1")

            valid = Path(tmp) / "kylinartifacts.lock"
            valid.write_text(canonical.canonical_json({
                "schema_version": "2.0.0",
                "dependencies": [{
                    "product": "kylindriver", "version": "v0.1.0-rc1",
                    "platform": "auto", "platforms": {
                        "windows-x64": {"sha256": "a" * 64,
                                        "slots": ["windows-x64"]},
                    },
                }],
            }), encoding="utf-8")
            self.assertEqual(
                runner.validate_kyart_lock(valid, "v0.1.0-rc1")["product"],
                "kylindriver")

    def test_manifest_round_trip_is_additive_only(self):
        entry = {
            "schema_version": "1.1.0", "product": "kylindriver",
            "version": "v0.1.0-rc1", "git_tag": "kylindriver-v0.1.0-rc1",
            "future_top_level_field": 7,
            "assets": [{
                "filename": "kylindriver-v0.1.0-rc1-windows-x64.tar.gz",
                "platform": "windows-x64", "sha256": "a" * 64,
                "layer": "core", "download_url": "https://example.invalid/asset",
                "future_asset_field": "keep-me",
            }],
        }
        lock = manifest.round_trip(entry)
        self.assertEqual(lock["schema_version"], "1.1.0")
        self.assertEqual(lock["future_top_level_field"], 7)
        self.assertEqual(lock["assets"][0]["future_asset_field"], "keep-me")
        self.assertEqual(lock["assets"][0]["download_url"],
                         entry["assets"][0]["download_url"])
        self.assertEqual(lock["assets"][0]["filename"], entry["assets"][0]["filename"])
        self.assertEqual(lock["assets"][0]["sha256"], entry["assets"][0]["sha256"])
        with self.assertRaises(canonical.ContractError):
            manifest.producer_write(dict(entry, schema_version="3.0.0"))
        with self.assertRaises(canonical.ContractError):
            manifest.producer_write({"product": "kylindriver", "assets": []})


class BuildEntryTests(unittest.TestCase):
    def test_single_asset_size_guard_refuses_an_oversized_asset(self):
        module = build_module()
        self.assertEqual(module.MAX_ASSET_BYTES, 2 * 1024 ** 3)
        with tempfile.TemporaryDirectory() as tmp:
            small = Path(tmp) / "asset.tar.gz"
            small.write_bytes(b"payload")
            module.assert_asset_size(small)
        module.assert_asset_size(module.MAX_ASSET_BYTES)
        with self.assertRaises(SystemExit):
            module.assert_asset_size(module.MAX_ASSET_BYTES + 1)

    def test_package_actually_calls_the_size_guard(self):
        source = (REPO_ROOT / "scripts" / "build.py").read_text(encoding="utf-8")
        tree = ast.parse(source)
        package = next(node for node in tree.body
                       if isinstance(node, ast.FunctionDef) and node.name == "cmd_package")
        calls = [node for node in ast.walk(package)
                 if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
                 and node.func.id == "assert_asset_size"]
        self.assertTrue(calls, "cmd_package must enforce the 2 GB guard on a real asset")

    def test_e2e_is_an_option_of_build_and_test_not_a_new_entry(self):
        for subcommand in ("build", "test"):
            completed = subprocess.run(
                [sys.executable, str(REPO_ROOT / "scripts" / "build.py"),
                 subcommand, "--help"],
                cwd=str(REPO_ROOT), capture_output=True, text=True, check=True)
            self.assertIn("--e2e", completed.stdout)
            self.assertIn("--app", completed.stdout)
        completed = subprocess.run(
            [sys.executable, str(REPO_ROOT / "scripts" / "build.py"), "--help"],
            cwd=str(REPO_ROOT), capture_output=True, text=True, check=True)
        for subcommand in ("build", "test", "clean", "package", "publish"):
            self.assertIn(subcommand, completed.stdout)


if __name__ == "__main__":
    unittest.main()
