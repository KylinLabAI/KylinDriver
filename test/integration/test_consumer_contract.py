"""Integration checks for the strict external-consumer E2E contract.

Runs offline: no KylinArtifacts access, no published bytes, no device. It proves
the consumer subtree's isolation, the committed pin, the producer to consumer
asset-name round-trip, the kyart lock fail-closed gate, the single build entry
wiring and the helper exit codes.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
CONSUMER = REPO_ROOT / "test" / "e2e" / "consumer"
SCRIPTS = CONSUMER / "scripts"
sys.path.insert(0, str(SCRIPTS))
import canonical  # noqa: E402

LOCAL_PATH = re.compile(r"(?<![\w/-])(?:core|wrappers|include|build|vendor)/|\.\./")
OUTSIDE_IMPORT = re.compile(r"^\s*(?:from|import)\s+(?:tools|test\.tools)\b", re.M)
FORBIDDEN_ENV = "KYLINDRIVER_LIBRARY"


def load(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def build_module():
    spec = importlib.util.spec_from_file_location(
        "kd_build_consumer_test", REPO_ROOT / "scripts" / "build.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def e2e_run_module():
    spec = importlib.util.spec_from_file_location(
        "kd_e2e_run_integration", SCRIPTS / "run.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run_helper(script, *args, env=None):
    return subprocess.run(
        [sys.executable, str(SCRIPTS / script), *args],
        cwd=str(REPO_ROOT), capture_output=True, text=True, env=env)


def run_build_entry(*args):
    return subprocess.run(
        [sys.executable, str(REPO_ROOT / "scripts" / "build.py"), *args],
        cwd=str(REPO_ROOT), capture_output=True, text=True)


def valid_lock(tmp, version="v0.1.0-rc1"):
    path = Path(tmp) / "kylinartifacts.lock"
    path.write_text(canonical.canonical_json({
        "schema_version": "2.0.0",
        "dependencies": [{
            "product": "kylindriver", "version": version, "platform": "auto",
            "platforms": {"windows-x64": {"sha256": "a" * 64,
                                          "slots": ["windows-x64"]}},
        }],
    }), encoding="utf-8")
    return path


def recording_cli(tmp, marker):
    """Fake KylinArtifacts CLI: records its argv, never touches the network."""
    path = Path(tmp) / "kyart.py"
    path.write_text(
        "import json, pathlib, sys\n"
        "pathlib.Path(%r).write_text(json.dumps(sys.argv[1:]), encoding='utf-8')\n"
        "sys.exit(0)\n" % str(marker), encoding="utf-8")
    return path


class IsolationTests(unittest.TestCase):
    def test_consumer_subtree_is_isolated_from_sdk_sources_and_test_trees(self):
        scanned = []
        for path in sorted(CONSUMER.rglob("*")):
            if not path.is_file() or path.suffix == ".md":
                continue
            if path.suffix not in (".json", ".py", ".toml", ".yaml", ".yml",
                                   ".js", ".ts", ".dart", ".go"):
                continue
            text = path.read_text(encoding="utf-8")
            self.assertIsNone(
                LOCAL_PATH.search(text),
                "%s references a local source/build path" % path.relative_to(REPO_ROOT))
            self.assertIsNone(
                OUTSIDE_IMPORT.search(text),
                "%s imports from the SDK's other test trees" % path.relative_to(REPO_ROOT))
            scanned.append(path.name)
        for expected in ("kylinartifacts.json", "published-assets.json",
                         "run.py", "compare.py", "canonical.py"):
            self.assertIn(expected, scanned)

    def test_declaration_and_evidence_are_committed_and_pinned(self):
        declaration = load(CONSUMER / "kylinartifacts.json")
        evidence = load(CONSUMER / "published-assets.json")
        self.assertEqual(declaration["dependencies"][0]["product"], "kylindriver")
        self.assertEqual(declaration["dependencies"][0]["version"], evidence["version"])
        self.assertTrue(evidence["git_tag"].startswith("kylindriver-"))
        self.assertGreaterEqual(len(evidence["assets"]), 14)

    def test_evidence_filenames_match_the_producer_asset_contract(self):
        module = build_module()
        evidence = load(CONSUMER / "published-assets.json")
        for asset in evidence["assets"]:
            platform = asset["platform"]
            language = None
            slug = platform
            if platform.endswith("-any"):
                language = platform[:-len("-any")]
                slug = "any"
            ext = ".tar.gz" if asset["filename"].endswith(".tar.gz") \
                else Path(asset["filename"]).suffix
            self.assertEqual(
                module.asset_name(evidence["version"], slug, ext, language),
                asset["filename"],
                "%s drifts from the producer asset-name contract" % platform)


class HelperExitCodeTests(unittest.TestCase):
    def test_compare_returns_zero_one_and_two(self):
        golden = CONSUMER / "golden" / "v1.json"
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            same = tmp / "same.json"
            # Build the canonical payload independently from the case spec,
            # not by copying the golden (a copy would be a tautology).
            cases = load(CONSUMER / "cases" / "v1.json")
            canonical.write_results(same, [
                {"case_id": case["id"], **case["expected"]}
                for case in cases["cases"]
            ])
            self.assertEqual(same.read_bytes(), golden.read_bytes())
            env = tmp / "env.json"
            canonical.write_environment(env, {
                "product": "kylindriver", "sdk_version": "v0.1.0-rc1",
                "platform": "windows-x64", "language": "python", "binding": "ctypes",
                "native_loaded": True, "runner": "windows-x64",
            })

            green = run_helper("compare.py", "--golden", str(golden),
                               "--results", str(same), "--environment", str(env),
                               "--expect-version", "v0.1.0-rc1",
                               "--require-native-loaded")
            self.assertEqual(green.returncode, 0, green.stderr)

            changed = load(golden)
            changed["results"][1]["value"] = "wrong"
            bad = tmp / "bad.json"
            bad.write_bytes(canonical.canonical_json(changed).encode("utf-8"))
            mismatch = run_helper("compare.py", "--golden", str(golden),
                                  "--results", str(bad))
            self.assertEqual(mismatch.returncode, 1, mismatch.stderr)

            missing = run_helper("compare.py", "--golden", str(golden),
                                 "--results", str(tmp / "absent.json"))
            self.assertEqual(missing.returncode, 2, missing.stderr)

            fallback_env = tmp / "fallback.json"
            canonical.write_environment(fallback_env, {
                "product": "kylindriver", "sdk_version": "v0.1.0-rc1",
                "platform": "windows-x64", "language": "python", "binding": "ctypes",
                "native_loaded": False, "runner": "windows-x64",
            })
            fallback = run_helper("compare.py", "--golden", str(golden),
                                  "--results", str(same),
                                  "--environment", str(fallback_env),
                                  "--require-native-loaded")
            self.assertEqual(fallback.returncode, 1, fallback.stderr)

            negative = run_helper("compare.py", "--golden", str(golden),
                                  "--results", str(same),
                                  "--environment", str(fallback_env),
                                  "--require-native-loaded",
                                  "--negative-missing-lib")
            self.assertEqual(negative.returncode, 0, negative.stderr)

    def test_run_helper_is_fail_closed_and_dry_run_is_plan_only(self):
        green = run_helper("run.py", "--dry-run")
        self.assertEqual(green.returncode, 0, green.stderr)
        self.assertIn("pin=v0.1.0-rc1", green.stdout)
        self.assertIn("PLAN ONLY", green.stdout)

        selected = run_helper("run.py", "--dry-run", "--platform", "darwin-arm64")
        self.assertEqual(selected.returncode, 0, selected.stderr)
        self.assertIn("sampleMacNodeTest", selected.stdout)
        self.assertIn("sampleMacWasmTest", selected.stdout)

        ohos = run_helper("run.py", "--dry-run", "--platform", "ohos-arm64")
        self.assertEqual(ohos.returncode, 0, ohos.stderr)
        self.assertIn("sampleOhosArkTSTest", ohos.stdout)
        self.assertNotIn("sampleMacWasmTest", ohos.stdout)

        negative = run_helper("run.py", "--dry-run", "--negative-missing-lib")
        self.assertEqual(negative.returncode, 0, negative.stderr)

        strict = run_helper("run.py", "--dry-run", "--strict")
        self.assertEqual(strict.returncode, 2, strict.stderr)
        self.assertIn("cannot produce release evidence", strict.stderr)

        drift = run_helper("run.py", "--dry-run", "--version", "v9.9.9")
        self.assertEqual(drift.returncode, 2, drift.stderr)
        self.assertIn("version drift", drift.stderr)

        unknown = run_helper("run.py", "--dry-run", "--app", "sampleDoesNotExist")
        self.assertEqual(unknown.returncode, 2, unknown.stderr)

        dev_env = dict(os.environ)
        dev_env[FORBIDDEN_ENV] = "C:/some/local/library.dll"
        linked = run_helper("run.py", "--dry-run", env=dev_env)
        self.assertEqual(linked.returncode, 2, linked.stderr)
        self.assertIn("development-linked", linked.stderr)

    def test_single_build_entry_really_runs_the_e2e_helper(self):
        plan = run_build_entry("test", "--e2e", "--dry-run")
        self.assertEqual(plan.returncode, 0, plan.stderr)
        self.assertIn("PLAN ONLY", plan.stdout)

        build_plan = run_build_entry("build", "--e2e", "--dry-run")
        self.assertEqual(build_plan.returncode, 0, build_plan.stderr)
        self.assertIn("PLAN ONLY", build_plan.stdout)

        strict = run_build_entry("test", "--e2e", "--dry-run", "--strict")
        self.assertEqual(strict.returncode, 2, strict.stderr)
        self.assertIn("cannot produce release evidence", strict.stderr)

        real = run_build_entry("test", "--e2e")
        self.assertEqual(real.returncode, 2, real.stderr)
        self.assertIn("kyart lock", real.stderr)

    def test_real_mode_validates_the_lock_kyart_will_actually_read(self):
        runner = e2e_run_module()
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            marker = tmp / "kyart-argv.json"
            cli = recording_cli(tmp, marker)
            runner.KYART_LOCK = valid_lock(tmp)
            with contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()) as errors:
                code = runner.main([
                    "--app", "sampleMacNodeTest", "--kyart", str(cli),
                    "--out-dir", str(tmp), "--strict",
                ])
            self.assertEqual(code, 2, errors.getvalue())
            self.assertIn("declared but not implemented", errors.getvalue())
            argv = json.loads(marker.read_text(encoding="utf-8"))
            self.assertIn("--frozen", argv)
            self.assertIn("--strict", argv)

            with contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()) as build_errors:
                build_code = runner.main([
                    "--app", "sampleMacNodeTest", "--build-only",
                    "--kyart", str(cli), "--strict",
                ])
            self.assertEqual(build_code, 2, build_errors.getvalue())

    def test_missing_or_fake_kyart_lock_fails_closed(self):
        runner = e2e_run_module()
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            cli = recording_cli(tmp, tmp / "argv.json")
            runner.KYART_LOCK = tmp / "absent.lock"
            with contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()) as missing_errors:
                missing_code = runner.main([
                    "--app", "sampleMacNodeTest", "--kyart", str(cli),
                ])
            self.assertEqual(missing_code, 2)
            self.assertIn("kyart lock", missing_errors.getvalue())

            fake = tmp / "fake.lock"
            fake.write_text(canonical.canonical_json({
                "schema_version": "1.0.0", "assets": [],
            }), encoding="utf-8")
            runner.KYART_LOCK = fake
            with contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()) as fake_errors:
                fake_code = runner.main([
                    "--app", "sampleMacNodeTest", "--kyart", str(cli),
                ])
            self.assertEqual(fake_code, 2)
            self.assertIn("schema_version 2.0.0", fake_errors.getvalue())

            malformed = tmp / "malformed.lock"
            malformed.write_text(canonical.canonical_json({
                "schema_version": "2.0.0",
                "dependencies": [{
                    "product": "kylindriver", "version": "v0.1.0-rc1",
                    "platforms": {"windows-x64": {"sha256": None, "slots": []}},
                }],
            }), encoding="utf-8")
            runner.KYART_LOCK = malformed
            with contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()) as malformed_errors:
                malformed_code = runner.main([
                    "--app", "sampleMacNodeTest", "--kyart", str(cli),
                ])
            self.assertEqual(malformed_code, 2)
            self.assertIn("sha256/slots proof", malformed_errors.getvalue())

    def test_negative_mode_runs_end_to_end_with_an_implemented_cell(self):
        runner = e2e_run_module()
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            marker = tmp / "kyart-argv.json"
            cli = recording_cli(tmp, marker)
            app_marker = tmp / "app-argv.json"
            app = tmp / "fake_app.py"
            app.write_text(
                "import json, pathlib, sys\n"
                "args = sys.argv[1:]\n"
                "pathlib.Path(%r).write_text(json.dumps(args), encoding='utf-8')\n"
                "out = pathlib.Path(args[args.index('--out') + 1])\n"
                "env = pathlib.Path(args[args.index('--environment') + 1])\n"
                "out.write_text(json.dumps({'results': [{'case_id': 'C08',"
                " 'error_code': 0, 'ok': True, 'value': 'hard-load-error'}]},"
                " sort_keys=True, separators=(',', ':')) + chr(10), encoding='utf-8')\n"
                "env.write_text(json.dumps({'product': 'kylindriver',"
                " 'sdk_version': 'v0.1.0-rc1', 'platform': 'windows-x64',"
                " 'language': 'js-lite', 'binding': 'wasm',"
                " 'native_loaded': False, 'runner': 'windows-x64'},"
                " sort_keys=True, separators=(',', ':')) + chr(10), encoding='utf-8')\n"
                % str(app_marker), encoding="utf-8")
            matrix_path = tmp / "matrix.json"
            matrix_path.write_text(canonical.canonical_json({
                "schema": 1,
                "coverage": {"apps": 1, "platforms": 1, "languages": 1},
                "apps": [{
                    "cell": "L5", "name": "sampleMacWasmTest",
                    "platform": "any", "language": "js-lite",
                    "kind": "language-primary", "runner": "macos-headless-browser",
                    "implemented": True,
                    "command": [sys.executable, str(app)],
                    "build_command": [sys.executable, "-c", "pass"],
                }],
            }), encoding="utf-8")
            runner.MATRIX = matrix_path
            runner.KYART_LOCK = valid_lock(tmp)
            with contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()) as errors:
                code = runner.main([
                    "--app", "sampleMacWasmTest", "--negative-missing-lib",
                    "--kyart", str(cli), "--out-dir", str(tmp),
                ])
            self.assertEqual(code, 0, errors.getvalue())
            self.assertIn("--negative-missing-lib",
                          json.loads(app_marker.read_text(encoding="utf-8")))


if __name__ == "__main__":
    unittest.main()
