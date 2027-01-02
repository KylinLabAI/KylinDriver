"""KylinDriver hermetic non-interactive dependency-bootstrap tests.

All I/O is hermetic (temp directories and mocked subprocesses). Coverage spans
the scoped Git env contract, redaction, lock-verified readiness failure modes,
the real build/E2E call sites, CI wrappers and operator documentation.
"""
import argparse
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import contextmanager, redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]


def load(name, rel):
    spec = importlib.util.spec_from_file_location(name, ROOT / rel)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BUILD = load("kd_build_bootstrap", "scripts/build.py")
HELPER = load("kd_with_git_env", "scripts/with_git_env.py")
CONSUMER_SCRIPTS = ROOT / "test" / "e2e" / "consumer" / "scripts"
if str(CONSUMER_SCRIPTS) not in sys.path:
    sys.path.insert(0, str(CONSUMER_SCRIPTS))
RUNNER = load("kd_consumer_run_bootstrap", "test/e2e/consumer/scripts/run.py")


@contextmanager
def clean_git_env(**extra):
    """Isolate a test from ambient CI GIT_CONFIG_* entries and the opt-out."""
    with mock.patch.dict(os.environ, {}, clear=False):
        for key in list(os.environ):
            if key.startswith("GIT_CONFIG_") or key == "KYLIN_ALLOW_GUI_CRED":
                os.environ.pop(key, None)
        os.environ.update(extra)
        yield


class EnvTests(unittest.TestCase):
    def test_append_preserves_git_config_pairs_at_next_free_index(self):
        env = {
            "GIT_CONFIG_COUNT": "2",
            "GIT_CONFIG_KEY_0": "http.proxy",
            "GIT_CONFIG_VALUE_0": "http://proxy.invalid",
            "GIT_CONFIG_KEY_1": "https.proxy",
            "GIT_CONFIG_VALUE_1": "http://proxy.invalid",
        }
        for module in (HELPER, BUILD):
            with self.subTest(module=module.__name__):
                got = module.non_interactive_git_env(dict(env), allow_gui_cred=False)
                self.assertEqual(got["GIT_CONFIG_COUNT"], "3")
                self.assertEqual(got["GIT_CONFIG_KEY_0"], "http.proxy")
                self.assertEqual(got["GIT_CONFIG_VALUE_0"], "http://proxy.invalid")
                self.assertEqual(got["GIT_CONFIG_KEY_1"], "https.proxy")
                self.assertEqual(got["GIT_CONFIG_VALUE_1"], "http://proxy.invalid")
                self.assertEqual(got["GIT_CONFIG_KEY_2"], "credential.helper")
                self.assertEqual(got["GIT_CONFIG_VALUE_2"], "")
                self.assertEqual(got["GIT_TERMINAL_PROMPT"], "0")

    def test_opt_out_only_removes_static_empty_helper(self):
        env = {
            "GIT_CONFIG_COUNT": "3",
            "GIT_CONFIG_KEY_0": "credential.helper",
            "GIT_CONFIG_VALUE_0": "",
            "GIT_CONFIG_KEY_1": "credential.helper",
            "GIT_CONFIG_VALUE_1": "manager",
            "GIT_CONFIG_KEY_2": "url.https://oauth2:REDACTED@gitee.com/.insteadOf",
            "GIT_CONFIG_VALUE_2": "https://gitee.com/",
        }
        for module in (HELPER, BUILD):
            with self.subTest(module=module.__name__):
                got = module.non_interactive_git_env(dict(env), allow_gui_cred=True)
                self.assertEqual(got["GIT_CONFIG_COUNT"], "2")
                self.assertEqual(got["GIT_CONFIG_KEY_0"], "credential.helper")
                self.assertEqual(got["GIT_CONFIG_VALUE_0"], "manager")
                self.assertIn("url.https://oauth2:REDACTED@gitee.com/.insteadOf",
                              got.values())
                self.assertEqual(got["GIT_TERMINAL_PROMPT"], "0")

    def test_ambient_opt_out_is_honored_and_can_be_overridden(self):
        with clean_git_env(**{"KYLIN_ALLOW_GUI_CRED": "1",
                              "GIT_CONFIG_COUNT": "1",
                              "GIT_CONFIG_KEY_0": "credential.helper",
                              "GIT_CONFIG_VALUE_0": ""}):
            got = HELPER.non_interactive_git_env()
            self.assertEqual(got["GIT_CONFIG_COUNT"], "0")
            self.assertNotIn("GIT_CONFIG_KEY_0", got)
            self.assertEqual(HELPER.non_interactive_git_env(
                allow_gui_cred=False)["GIT_CONFIG_KEY_0"], "credential.helper")

    def test_cli_wrapper_runs_command_with_scoped_env(self):
        with clean_git_env(), \
                mock.patch.object(HELPER.sys, "argv",
                                  ["with_git_env.py", "git", "clone", "x", "y"]), \
                mock.patch.object(HELPER.subprocess, "run",
                                  return_value=mock.Mock(returncode=7)) as proc:
            with self.assertRaises(SystemExit) as caught:
                HELPER.main()
            self.assertEqual(caught.exception.code, 7)
            env = proc.call_args.kwargs["env"]
            self.assertEqual(env["GIT_CONFIG_KEY_0"], "credential.helper")
            self.assertEqual(env["GIT_TERMINAL_PROMPT"], "0")


class RedactionTests(unittest.TestCase):
    def test_all_secret_shapes_are_masked(self):
        samples = (
            "fatal: https://oauth2:SECRET_TOKEN@gitee.com/x failed",
            "Authorization: Bearer SECRET_TOKEN",
            "AUTH=token SECRET_TOKEN",
            "authorization: Basic SECRET_TOKEN",
            '"GITHUB_TOKEN": "Bearer SECRET_TOKEN"',
            "'api_key': 'oauth SECRET_TOKEN'",
            'PASSWORD="SECRET_TOKEN"',
            "X-API-KEY: oauth SECRET_TOKEN",
            "CLIENT_SECRET=SECRET_TOKEN",
            "GITHUB_TOKEN=SECRET_TOKEN",
            "Bearer SECRET_TOKEN",
            "Basic SECRET_TOKEN",
            "token SECRET_TOKEN",
            "oauth SECRET_TOKEN",
        )
        for sample in samples:
            with self.subTest(sample=sample):
                masked = HELPER.redact_process_output(sample)
                self.assertNotIn("SECRET_TOKEN", masked)
                self.assertIn("***", masked)
        self.assertNotIn("oauth2:SECRET_TOKEN", HELPER.redact_process_output(
            "https://oauth2:SECRET_TOKEN@gitee.com/x"))

    def test_limit_applies_to_the_replayed_tail(self):
        text = "prefix " + ("x" * 300) + " TOKEN=SECRET_TOKEN"
        masked = HELPER.redact_process_output(text, limit=40)
        self.assertLessEqual(len(masked), 40)
        self.assertNotIn("SECRET_TOKEN", masked)


HOST = "darwin-arm64"
PRODUCT = "kylindriver"
VERSION = "v0.1.0"
SLOT = "darwin-arm64"
OTHER_SLOT = "darwin-x64"
SHA = "a" * 64
OTHER_SHA = "c" * 64
INDEX_NAME = HELPER.SLOT_INDEX


class ReadyTree:
    """A temp manifest/lock/store/vendor tree that proves its committed lock."""

    def __init__(self, root):
        self.root = Path(root)
        self.meta = self.root / "meta"
        self.store = self.root / "store-root"
        self.repo = self.root / "repo"
        self.entry = self.store / "store" / PRODUCT / VERSION
        self.meta.mkdir(parents=True, exist_ok=True)
        self.repo.mkdir(parents=True, exist_ok=True)
        (self.entry / "include").mkdir(parents=True, exist_ok=True)
        (self.entry / "include" / "kylindriver.h").write_text("// core\n", encoding="utf-8")
        slot_dir = self.entry / "lib" / SLOT
        slot_dir.mkdir(parents=True, exist_ok=True)
        (slot_dir / "libkylindriver.dylib").write_text("core\n", encoding="utf-8")
        self.write_index()
        self.write_manifest()
        self.write_lock()
        vendor = self.repo / "vendor"
        if not os.path.lexists(vendor):
            vendor.mkdir()
        self.link = self.repo / "vendor" / PRODUCT
        if self.link.is_symlink() or self.link.exists():
            self.link.unlink()
        os.symlink(self.entry, self.link)

    def write_index(self, sha=SHA):
        payload = {"slots": {SLOT: {"sha256": sha}}}
        (self.entry / INDEX_NAME).write_text(json.dumps(payload), encoding="utf-8")

    def write_manifest(self, version=VERSION):
        payload = {"schema_version": "1.0.0", "dependencies": [{
            "product": PRODUCT, "version": version,
            "link": "vendor/%s" % PRODUCT}]}
        (self.meta / HELPER.MANIFEST_NAME).write_text(
            json.dumps(payload), encoding="utf-8")

    def write_lock(self, version=VERSION, proof_sha=SHA, proof_slot=SLOT,
                   include_proof_slot=True, include_resolved=True, slots=None):
        proof = {"sha256": proof_sha, "slots": slots or [SLOT]}
        if include_proof_slot:
            proof["proof_slot"] = proof_slot
        payload = {
            "schema_version": "2.0.0",
            "dependencies": [{
                "product": PRODUCT, "version": version,
                "link": "vendor/%s" % PRODUCT, "link_mode": "softlink",
                "store_entry": "store/%s/%s" % (PRODUCT, version),
                "platforms": {HOST: proof},
            }],
        }
        if include_resolved:
            payload["resolved"] = [{
                "filename": "%s-%s-%s.tar.gz" % (PRODUCT, version, SLOT),
                "platform": SLOT, "sha256": SHA,
            }]
        (self.meta / HELPER.LOCK_NAME).write_text(
            json.dumps(payload), encoding="utf-8")

    def readiness(self, module=HELPER):
        return module.dependency_readiness(
            manifest_path=self.meta / HELPER.MANIFEST_NAME,
            lock_path=self.meta / HELPER.LOCK_NAME,
            host=HOST, store=self.store, repo_root=self.repo)

    def action(self, force=False, skip=False, module=HELPER):
        return module.dependency_action(
            force, skip,
            manifest_path=self.meta / HELPER.MANIFEST_NAME,
            lock_path=self.meta / HELPER.LOCK_NAME,
            host=HOST, store=self.store, repo_root=self.repo)


class ReadinessTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.tree = ReadyTree(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_ready_tree_is_proven_by_helper_and_build_entry(self):
        for module in (HELPER, BUILD):
            with self.subTest(module=module.__name__):
                self.assertEqual(self.tree.readiness(module), (True, "ready"))

    def test_legacy_lock_without_proof_slot_remains_proven(self):
        self.tree.write_lock(include_proof_slot=False, include_resolved=False)
        self.assertEqual(self.tree.readiness(), (True, "ready"))

    def test_declared_proof_slot_missing_from_index_fails_closed(self):
        self.tree.write_lock(proof_slot="wasm-any")
        ready, reason = self.tree.readiness()
        self.assertFalse(ready)
        self.assertIn("lacks declared proof slot", reason)
        self.assertIn("wasm-any", reason)

    def test_missing_manifest_lock_store_and_host_proof_fail_closed(self):
        manifest = self.tree.meta / HELPER.MANIFEST_NAME
        lock = self.tree.meta / HELPER.LOCK_NAME
        manifest.unlink()
        self.assertFalse(self.tree.readiness()[0])
        self.tree.write_manifest()
        lock.unlink()
        self.assertFalse(self.tree.readiness()[0])
        self.tree.write_lock()
        shutil.rmtree(self.tree.entry)
        self.assertFalse(self.tree.readiness()[0])
        self.tree = ReadyTree(self.tmp.name)
        self.tree.write_lock(slots=[SLOT])
        payload = json.loads((self.tree.meta / HELPER.LOCK_NAME).read_text(encoding="utf-8"))
        payload["dependencies"][0]["platforms"] = {}
        (self.tree.meta / HELPER.LOCK_NAME).write_text(json.dumps(payload), encoding="utf-8")
        ready, reason = self.tree.readiness()
        self.assertFalse(ready)
        self.assertIn("no proof for", reason)

    def test_no_declaration_is_vacuously_ready_but_malformed_or_extra_lock_is_not(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertTrue(HELPER.dependency_readiness(
                manifest_path=root / "absent.json", lock_path=root / "absent.lock",
                store=root / "store", repo_root=root)[0])
            manifest = root / HELPER.MANIFEST_NAME
            manifest.write_text(json.dumps({"dependencies": []}), encoding="utf-8")
            self.assertTrue(HELPER.dependency_readiness(
                manifest_path=manifest, lock_path=root / HELPER.LOCK_NAME,
                store=root / "store", repo_root=root)[0])
            (root / HELPER.LOCK_NAME).write_text(json.dumps({
                "schema_version": "2.0.0", "dependencies": [{
                    "product": PRODUCT, "version": VERSION}]}), encoding="utf-8")
            ready, reason = HELPER.dependency_readiness(
                manifest_path=manifest, lock_path=root / HELPER.LOCK_NAME,
                store=root / "store", repo_root=root)
            self.assertFalse(ready)
            self.assertIn("lock declares dependencies", reason)

    def test_explicit_null_and_malformed_structures_fail_closed(self):
        manifest = self.tree.meta / HELPER.MANIFEST_NAME
        lock = self.tree.meta / HELPER.LOCK_NAME
        for value in (None, "not-a-list", {"product": PRODUCT}, ["not-a-dict"]):
            with self.subTest(manifest_dependencies=value):
                manifest.write_text(json.dumps({"dependencies": value}), encoding="utf-8")
                self.assertFalse(self.tree.readiness()[0])
        self.tree.write_manifest()
        for key, value in (("dependencies", None), ("resolved", None)):
            with self.subTest(lock_key=key):
                payload = json.loads(lock.read_text(encoding="utf-8"))
                payload[key] = value
                lock.write_text(json.dumps(payload), encoding="utf-8")
                ready, reason = self.tree.readiness()
                self.assertFalse(ready)
                self.assertIn("malformed", reason)
            self.tree.write_lock()
        payload = json.loads(lock.read_text(encoding="utf-8"))
        proof = payload["dependencies"][0]["platforms"][HOST]
        for key, value in (("platforms", None), ("slots", None),
                           ("proof_slot", None), ("sha256", None)):
            with self.subTest(proof_key=key):
                self.tree.write_lock()
                payload = json.loads(lock.read_text(encoding="utf-8"))
                if key == "platforms":
                    payload["dependencies"][0][key] = value
                else:
                    payload["dependencies"][0]["platforms"][HOST][key] = value
                lock.write_text(json.dumps(payload), encoding="utf-8")
                ready, reason = self.tree.readiness()
                self.assertFalse(ready)
                expected = "no proof" if key == "platforms" else "proof"
                self.assertIn(expected, reason)

    def test_sha_index_bytes_and_resolved_proof_fail_closed(self):
        self.tree.write_manifest(version="v9.9.9")
        self.assertIn("manifest pins", self.tree.readiness()[1])
        self.tree.write_manifest()
        self.tree.write_lock(proof_sha=None)
        self.assertIn("no sha256", self.tree.readiness()[1])
        self.tree.write_lock()
        self.tree.write_index(sha=OTHER_SHA)
        self.assertIn("sha256 does not match", self.tree.readiness()[1])
        self.tree.write_index()
        payload = json.loads((self.tree.meta / HELPER.LOCK_NAME).read_text(encoding="utf-8"))
        payload["resolved"][0]["sha256"] = OTHER_SHA
        (self.tree.meta / HELPER.LOCK_NAME).write_text(json.dumps(payload), encoding="utf-8")
        ready, reason = self.tree.readiness()
        self.assertFalse(ready)
        self.assertIn("does not prove locked slot", reason)

    def test_slot_bytes_ignore_index_file_and_require_slot_specific_payload(self):
        slot_dir = self.tree.entry / "lib" / SLOT
        for path in slot_dir.iterdir():
            path.unlink()
        (slot_dir / INDEX_NAME).write_text("{}\n", encoding="utf-8")
        self.assertFalse(HELPER._slot_present(self.tree.entry, SLOT))
        self.assertIsNone(HELPER._slot_anchor(self.tree.entry, SLOT))
        ready, reason = self.tree.readiness()
        self.assertFalse(ready)
        self.assertIn("bytes missing", reason)
        (slot_dir / "libkylindriver.dylib").write_text("core\n", encoding="utf-8")
        self.tree.write_lock(slots=[SLOT, OTHER_SLOT])
        self.tree.write_index()
        (self.tree.entry / "lib" / OTHER_SLOT).mkdir()
        (self.tree.entry / "lib" / OTHER_SLOT / INDEX_NAME).write_text("{}\n", encoding="utf-8")
        ready, reason = self.tree.readiness()
        self.assertFalse(ready)
        self.assertIn(OTHER_SLOT, reason)

    def test_vendor_link_provenance_ignores_index_files(self):
        self.tree.link.unlink()
        mirror = self.tree.repo / "vendor" / PRODUCT
        mirror.mkdir(parents=True)
        index_source = self.tree.entry / "include" / INDEX_NAME
        index_source.write_text("{}\n", encoding="utf-8")
        os.link(index_source, mirror / INDEX_NAME)
        ready, reason = self.tree.readiness()
        self.assertFalse(ready)
        self.assertIn("does not resolve", reason)
        shutil.rmtree(mirror)
        os.symlink(self.tree.entry, mirror)
        self.assertEqual(self.tree.readiness(), (True, "ready"))

    def test_force_skip_and_conflict_decisions(self):
        for module in (HELPER, BUILD):
            with self.subTest(module=module.__name__):
                self.assertEqual(self.tree.action(module=module), ("skip", "ready"))
                self.assertEqual(self.tree.action(force=True, module=module)[0], "install")
                self.assertEqual(self.tree.action(skip=True, module=module)[0], "skip")
                with self.assertRaises(module.ContractError):
                    self.tree.action(force=True, skip=True, module=module)


class CallSiteTests(unittest.TestCase):
    def setUp(self):
        self._clean_env = clean_git_env()
        self._clean_env.__enter__()

    def tearDown(self):
        self._clean_env.__exit__(None, None, None)

    def test_build_run_scopes_and_captures_kyart_output(self):
        proc = mock.Mock(returncode=0, stdout="install "
                         "https://oauth2:SECRET_TOKEN@gitee.com/x\n")
        with mock.patch.object(BUILD, "DRY_RUN", False), \
                mock.patch.object(BUILD.shutil, "which", return_value="/usr/bin/python"), \
                mock.patch.object(BUILD.subprocess, "run", return_value=proc) as run_mock, \
                redirect_stdout(io.StringIO()) as stdout:
            BUILD.run([sys.executable, "scripts/kyart.py", "install", "--frozen"])
        kwargs = run_mock.call_args.kwargs
        self.assertEqual(kwargs["env"]["GIT_CONFIG_KEY_0"], "credential.helper")
        self.assertEqual(kwargs["stdout"], subprocess.PIPE)
        self.assertNotIn("SECRET_TOKEN", stdout.getvalue())
        self.assertIn("***@", stdout.getvalue())

    def test_build_run_failure_artifact_is_redacted_and_in_system_temp(self):
        proc = mock.Mock(returncode=2, stdout="fatal: Authorization: Bearer SECRET_TOKEN")
        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.object(BUILD, "DRY_RUN", False), \
                    mock.patch.object(BUILD.shutil, "which", return_value="/usr/bin/python"), \
                    mock.patch.object(BUILD.subprocess, "run", return_value=proc), \
                    mock.patch.object(BUILD.tempfile, "gettempdir", return_value=tmp), \
                    redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()) as stderr:
                with self.assertRaises(SystemExit):
                    BUILD.run([sys.executable, "scripts/kyart.py", "publish", "--notes", "note"],
                              display=[sys.executable, "scripts/kyart.py", "publish",
                                       "--notes", "<1-byte release note>"])
            logs = list((Path(tmp) / "KylinDriver" / "bootstrap-logs").glob("*.log"))
            self.assertEqual([p.name for p in logs], ["kyart-publish.log"])
            body = logs[0].read_text(encoding="utf-8")
            self.assertNotIn("SECRET_TOKEN", body)
            self.assertIn("Bearer ***", body)
            self.assertNotIn("SECRET_TOKEN", stderr.getvalue())

    def test_non_kyart_run_keeps_plain_streaming_and_environment(self):
        proc = mock.Mock(returncode=0)
        with mock.patch.object(BUILD, "DRY_RUN", False), \
                mock.patch.object(BUILD.shutil, "which", return_value="/usr/bin/python"), \
                mock.patch.object(BUILD.subprocess, "run", return_value=proc) as run_mock, \
                redirect_stdout(io.StringIO()):
            BUILD.run([sys.executable, "-c", "pass"])
        kwargs = run_mock.call_args.kwargs
        self.assertNotIn("stdout", kwargs)
        self.assertNotIn("credential.helper", str(kwargs.get("env") or {}))

    def test_provision_clone_is_scoped_and_redacts_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            proc = mock.Mock(returncode=2,
                             stderr="fatal: https://oauth2:SECRET_TOKEN@gitee.com/x denied")
            with mock.patch.object(BUILD, "CACHE_ROOT", Path(tmp) / "cache"), \
                    mock.patch.object(BUILD, "DRY_RUN", False), \
                    mock.patch.object(BUILD.shutil, "which", return_value="/usr/bin/git"), \
                    mock.patch.object(BUILD, "KYLINARTIFACTS_REPO",
                                      "https://gitee.com/KylinLab/KylinArtifacts.git"), \
                    mock.patch.object(BUILD.subprocess, "run", return_value=proc) as run_mock, \
                    mock.patch.object(BUILD.tempfile, "gettempdir", return_value=tmp), \
                    redirect_stdout(io.StringIO()) as stdout:
                self.assertIsNone(BUILD.provision_kyart())
            env = run_mock.call_args.kwargs["env"]
            self.assertEqual(env["GIT_CONFIG_KEY_0"], "credential.helper")
            body = (Path(tmp) / "KylinDriver" / "bootstrap-logs"
                    / "kyart-tooling-clone.log").read_text(encoding="utf-8")
            self.assertNotIn("SECRET_TOKEN", body)
            self.assertIn("***@", body)
            self.assertNotIn("SECRET_TOKEN", stdout.getvalue())

    def test_e2e_stage_forwards_force_skip_with_scoped_env(self):
        args = argparse.Namespace(app="", platform="auto", lang="all", version="",
                                  strict=False, force_install=True, skip_install=False,
                                  negative_missing_lib=False)
        # Pin platform detection: on Windows, platform.system() can fall back
        # to shelling out to `ver` through subprocess.check_output when WMI is
        # unavailable, which the mocked subprocess.run below would intercept.
        with mock.patch.object(BUILD, "DRY_RUN", False), \
                mock.patch.object(BUILD.platform_mod, "system", return_value="Linux"), \
                mock.patch.object(BUILD.subprocess, "run",
                                  return_value=mock.Mock(returncode=0)) as run_mock, \
                redirect_stdout(io.StringIO()):
            self.assertEqual(BUILD.e2e_consumer_stage(args, False), 0)
        argv = run_mock.call_args.args[0]
        self.assertIn("--force-install", argv)
        self.assertNotIn("--skip-install", argv)
        self.assertEqual(run_mock.call_args.kwargs["env"]["GIT_CONFIG_KEY_0"],
                         "credential.helper")

    def test_cmd_test_wires_hermetic_unit_gate(self):
        order = []
        args = argparse.Namespace(command="test", dry_run=False, e2e=False,
                                  force_install=False, skip_install=False, lang="all",
                                  platform="auto", version="", strict=False,
                                  allow_cross=False, config="release",
                                  no_install=False, no_package=False, no_sdk=False)
        with mock.patch.object(BUILD.module_contract, "validate_contract",
                               side_effect=lambda *a, **k: order.append("contract")), \
                mock.patch.object(BUILD, "run_python_unit_gate",
                                  side_effect=lambda: order.append("unit")), \
                mock.patch.object(BUILD, "standards_suites"), \
                mock.patch.object(BUILD, "select_langs", return_value=[]), \
                mock.patch.object(BUILD, "ordered_langs", side_effect=lambda x: x), \
                mock.patch.object(BUILD, "resolve_platform", return_value="darwin-arm64"), \
                mock.patch.object(BUILD, "ensure_layout", return_value=Path("unused")), \
                mock.patch.object(BUILD, "resolve_version", return_value="v0.1.0"), \
                redirect_stdout(io.StringIO()):
            self.assertEqual(BUILD.cmd_test(args), 0)
        self.assertEqual(order, ["contract", "unit"])

    def test_main_rejects_conflicting_flags_before_dispatch(self):
        with mock.patch.object(BUILD.sys, "argv",
                               ["build.py", "test", "--force-install", "--skip-install"]):
            with self.assertRaises(SystemExit) as caught:
                BUILD.main()
        self.assertEqual(caught.exception.code, 2)


class ConsumerRunnerTests(unittest.TestCase):
    def setUp(self):
        self._clean_env = clean_git_env()
        self._clean_env.__enter__()

    def tearDown(self):
        self._clean_env.__exit__(None, None, None)

    def test_conflict_fails_closed_before_any_contract_work(self):
        with mock.patch.object(RUNNER, "load_json",
                               side_effect=AssertionError("contract loaded")):
            with redirect_stderr(io.StringIO()) as errors:
                self.assertEqual(RUNNER.main(["--force-install", "--skip-install"]), 2)
        self.assertIn("mutually exclusive", errors.getvalue())

    def test_ready_tree_prints_skip_and_never_resolves_kyart(self):
        with mock.patch.object(RUNNER, "dependency_action",
                               return_value=("skip", "ready")), \
                mock.patch.object(RUNNER, "resolve_kyart",
                                  side_effect=AssertionError("kyart resolved")), \
                redirect_stdout(io.StringIO()) as stdout:
            self.assertEqual(RUNNER.main(["--dry-run"]), 0)
        self.assertIn("==> deps already satisfy kylindriver kylinartifacts.lock; "
                      "skip kyart install", stdout.getvalue())

    def test_restore_call_site_scopes_and_captures_kyart(self):
        with tempfile.TemporaryDirectory() as tmp:
            cli = Path(tmp) / "kyart.py"
            cli.write_text("pass\n", encoding="utf-8")
            calls = []

            def fake_run(argv, **kwargs):
                calls.append((argv, kwargs))
                if "install" in argv and "--frozen" in argv:
                    return mock.Mock(returncode=0,
                                     stdout="https://oauth2:SECRET_TOKEN@gitee.com/x\n")
                return mock.Mock(returncode=2, stdout="", stderr="")

            with mock.patch.object(RUNNER, "dependency_action",
                                   return_value=("install", "unit-unready")), \
                    mock.patch.object(RUNNER, "validate_kyart_lock",
                                      return_value={"product": PRODUCT}), \
                    mock.patch.object(RUNNER, "resolve_kyart", return_value=cli), \
                    mock.patch.object(RUNNER.subprocess, "run", side_effect=fake_run), \
                    redirect_stdout(io.StringIO()) as stdout, \
                    redirect_stderr(io.StringIO()):
                RUNNER.main(["--kyart", str(cli), "--out-dir", tmp])
            self.assertTrue(calls)
            argv, kwargs = calls[0]
            self.assertIn("--frozen", argv)
            self.assertEqual(kwargs["env"]["GIT_CONFIG_KEY_0"], "credential.helper")
            self.assertTrue(kwargs.get("capture_output"))
            self.assertNotIn("SECRET_TOKEN", stdout.getvalue())
            self.assertIn("***@", stdout.getvalue())

    def test_restore_failure_writes_redacted_system_temp_artifact(self):
        with tempfile.TemporaryDirectory() as tmp:
            proc = mock.Mock(returncode=2, stderr="fatal: Authorization: Bearer SECRET_TOKEN")
            with mock.patch.object(RUNNER.tempfile, "gettempdir", return_value=tmp), \
                    mock.patch.object(RUNNER.subprocess, "run", return_value=proc), \
                    redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                code, _ = RUNNER.restore_published_bytes(
                    [sys.executable, "kyart.py", "install", "--frozen"], "unit-unready")
            self.assertEqual(code, 2)
            artifact = (Path(tmp) / "KylinDriver" / "bootstrap-logs"
                        / "kyart-install.log").read_text(encoding="utf-8")
            self.assertNotIn("SECRET_TOKEN", artifact)
            self.assertIn("Bearer ***", artifact)
            self.assertIn("action=install reason=unit-unready", artifact)


class ContractTests(unittest.TestCase):
    WORKFLOWS = (
        ".github/workflows/ci.yml",
        ".github/workflows/release.yml",
        ".woodpecker/ci-hub.yaml",
        ".woodpecker/release-hub.yaml",
    )

    def test_ci_git_steps_use_wrapper_without_global_helper_or_opt_out(self):
        for rel in self.WORKFLOWS:
            text = (ROOT / rel).read_text(encoding="utf-8")
            with self.subTest(path=rel):
                git_lines = [line for line in text.splitlines()
                             if re.match(
                                 r"^\s*(?:-\s*)?(?:python3 scripts/with_git_env\.py\s+)?"
                                 r"git (?:clone|fetch|push)\b", line)]
                self.assertTrue(git_lines)
                for line in git_lines:
                    self.assertIn("with_git_env.py", line)
                    self.assertNotIn("${GH_TOKEN}@", line)
                    self.assertNotIn("${GITEE_TOKEN}@", line)
                # These steps authenticate through GIT_CONFIG_* url.insteadOf
                # token rewrite, which is compatible with the default empty
                # helper; no private-mirror opt-out is required here.
                self.assertNotIn("gh auth setup-git", text)
                self.assertNotIn("KYLIN_ALLOW_GUI_CRED", text)
                self.assertNotIn("git config --global credential.helper", text)

    def test_ci_keeps_existing_token_injection(self):
        for rel in self.WORKFLOWS:
            text = (ROOT / rel).read_text(encoding="utf-8")
            with self.subTest(path=rel):
                self.assertRegex(text, r"GIT_CONFIG_KEY_\d+=.*insteadOf")
                self.assertTrue("GH_TOKEN" in text or "GITEE_RELEASE_TOKEN" in text)

    def test_operator_docs_state_the_contract(self):
        scripts = (ROOT / "scripts" / "README.md").read_text(encoding="utf-8")
        suite = (ROOT / "test" / "README.md").read_text(encoding="utf-8")
        e2e = (ROOT / "test" / "e2e" / "consumer" / "README.md").read_text(encoding="utf-8")
        self.assertIn("KYLIN_ALLOW_GUI_CRED=1", scripts)
        self.assertIn("--force-install", scripts)
        self.assertIn("--skip-install", scripts)
        self.assertIn("==> deps already satisfy kylindriver kylinartifacts.lock; "
                      "skip kyart install", scripts)
        self.assertIn("[non-interactive dependency bootstrap best practice]"
                      "(../../../../KylinLab.OPC/KylinLab.OPC.Engineering/best_practice/"
                      "non-interactive-dependency-bootstrap-keychain-popups.md)", scripts)
        self.assertIn("test/unit/test_non_interactive_git_env.py", suite)
        self.assertIn("KYLIN_ALLOW_GUI_CRED=1", e2e)
        self.assertIn("no KyArt or Git invocation", e2e)


if __name__ == "__main__":
    unittest.main()
