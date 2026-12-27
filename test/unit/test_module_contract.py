"""Unit tests for the single app-owned native module contract."""

from __future__ import annotations

import json
import re
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))

import module_contract  # noqa: E402

FORBIDDEN_PATTERNS = (
    re.compile(r"KYLINDRIVER_LIB_DIR"),
    re.compile(r"DYLD_LIBRARY_PATH"),
    re.compile(r"LD_LIBRARY_PATH"),
    re.compile(r"KYLINDRIVER_NAPI_ADDON"),
    re.compile(r"KYLINDRIVER_LIBRARY\s*="),
    re.compile(r"os\.environ(?:\.get)?\(\s*['\"]KYLINDRIVER_LIBRARY"),
    re.compile(r"process\.env\.KYLINDRIVER_LIBRARY"),
    re.compile(r"Platform\.environment\[\s*['\"]KYLINDRIVER_LIBRARY"),
    re.compile(r"System\.getenv\(\s*['\"]KYLINDRIVER_LIBRARY"),
    re.compile(r"std::env::var_os\(\s*['\"]KYLINDRIVER_LIBRARY"),
    re.compile(r"getenv\(\s*['\"]KYLINDRIVER_LIBRARY"),
    re.compile(r"(?:_putenv_s|setenv|unsetenv)\(\s*['\"]KYLINDRIVER_LIBRARY"),
    re.compile(r"ProcessInfo\.processInfo\.environment\[\s*['\"]KYLINDRIVER_LIBRARY"),
    re.compile(r"\.env\(\s*['\"]KYLINDRIVER_LIBRARY"),
    re.compile(r"\[\s*['\"]KYLINDRIVER_LIBRARY['\"]\s*\]\s*="),
    re.compile(r"environment\(\)\.put\(\s*['\"]KYLINDRIVER_LIBRARY"),
)

ALLOWED_SOURCE = {
    "scripts/module_contract.py",
    "test/unit/test_module_contract.py",
    "test/e2e/consumer/scripts/run.py",
    "test/integration/test_consumer_contract.py",
}

SKIP_DIRS = {".git", "build", "vendor", "node_modules", "target", "ci", "docs"}


class ModuleContractTests(unittest.TestCase):
    def test_contract_has_every_required_field(self) -> None:
        data = module_contract.validate_contract()
        self.assertEqual(data["product"], "kylindriver")
        ids = {entry.get("id") for entry in data["modules"]}
        self.assertIn("kylindriver-core", ids)
        self.assertIn("jna", ids)
        for entry in data["modules"]:
            for field in module_contract.REQUIRED_FIELDS:
                self.assertTrue(entry.get(field), "%s missing %s" % (entry.get("id"), field))
        # Dependency facts live only in kylinartifacts.json / kylinartifacts.lock.
        self.assertNotIn("version", data)
        declared_versions = {
            str(dep.get("version", "")).strip()
            for dep in json.loads((REPO / "kylinartifacts.json").read_text(encoding="utf-8"))
            .get("dependencies", [])
            if isinstance(dep, dict)
        }
        for entry in data["modules"]:
            for field in ("version_pin", "version", "artifact_version"):
                self.assertNotIn(str(entry.get(field, "")).strip(), declared_versions,
                                 "%s duplicates a declared version via %s"
                                 % (entry.get("id"), field))
        version = module_contract.declared_version()
        self.assertIn(version, declared_versions)
        self.assertTrue(any(version in candidate.parts for candidate in
                            module_contract.bundle_candidates(
                                root=REPO, platform_slug="windows-x64")))

    def test_declared_version_comes_from_manifest_not_a_contract_copy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "kylinartifacts.json").write_text(
                json.dumps({"dependencies": [
                    {"product": "kylindriver", "version": "v9.9.9"}]}),
                encoding="utf-8")
            with mock.patch.object(module_contract, "REPO_ROOT", root):
                self.assertEqual(module_contract.declared_version("kylindriver"), "v9.9.9")
        self.assertNotIn("version", module_contract.load_contract())

    def test_native_file_covers_every_contract_slice(self) -> None:
        module = module_contract.get_module()
        files = module["native_file"]
        for slug in module["platform_slices"]:
            self.assertTrue(
                files.get(slug) or files.get(slug.split("-", 1)[0] + "-*"),
                "no native file for %s" % slug,
            )

    def test_candidates_are_app_owned(self) -> None:
        for candidate in module_contract.bundle_candidates(root=REPO, platform_slug="windows-x64"):
            self.assertTrue(candidate.is_relative_to(REPO), str(candidate))
            lowered = str(candidate).lower()
            self.assertNotIn("system32", lowered)
            self.assertFalse(lowered.startswith(("/usr/", "/lib/")))

    def test_explicit_path_is_exclusive(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "missing" / module_contract.native_file("windows-x64")
            with self.assertRaises(module_contract.ContractError) as caught:
                module_contract.resolve_library(explicit_path=missing,
                                                root=REPO,
                                                platform_slug="windows-x64")
            self.assertIn("no fallback", str(caught.exception))

    def test_clean_environment_removes_module_locators(self) -> None:
        source = {name: "wrong" for name in module_contract.FORBIDDEN_LOCATORS}
        source["KYLINDRIVER_CRED_STORE"] = "memory"
        cleaned = module_contract.clean_environment(source)
        for name in module_contract.FORBIDDEN_LOCATORS:
            self.assertNotIn(name, cleaned)
        self.assertEqual(cleaned["KYLINDRIVER_CRED_STORE"], "memory")

    def test_committed_sources_do_not_read_module_locators(self) -> None:
        suffixes = {".py", ".js", ".mjs", ".dart", ".java", ".kt", ".swift",
                    ".c", ".h", ".rs", ".sh", ".txt", ".md", ".yml", ".yaml"}
        doc_suffixes = {".md", ".yml", ".yaml"}
        violations: list[str] = []
        for path in REPO.rglob("*"):
            if not path.is_file() or not path.suffix.lower() in suffixes:
                continue
            rel = path.relative_to(REPO)
            if any(part in SKIP_DIRS for part in rel.parts) or rel.as_posix() in ALLOWED_SOURCE:
                continue
            if rel.name != "CMakeLists.txt" and path.suffix.lower() != ".txt" and path.suffix.lower() not in suffixes:
                continue
            text = path.read_text(encoding="utf-8", errors="ignore")
            for line_no, line in enumerate(text.splitlines(), 1):
                if path.suffix.lower() in doc_suffixes:
                    for locator in module_contract.FORBIDDEN_LOCATORS:
                        if locator in line:
                            violations.append("%s:%d: literal module locator %s" % (
                                rel, line_no, locator))
                            break
                    continue
                for pattern in FORBIDDEN_PATTERNS:
                    if pattern.search(line):
                        violations.append("%s:%d: %s" % (rel, line_no, line.strip()))
        self.assertEqual(violations, [], "\n".join(violations))


class PublishedDependencyContractTests(unittest.TestCase):
    def test_declared_dependencies_exclude_self_product(self):
        """The root manifest's self-entry is this producer's version declaration,
        not a runtime requirement; published `<product>.json` must never carry it."""
        import build

        self.assertIn(
            {"product": "kylindriver", "version": build.module_contract.declared_version()},
            json.loads((REPO / "kylinartifacts.json").read_text(encoding="utf-8"))["dependencies"],
        )
        deps = build.declared_dependencies()
        self.assertNotIn(build.PRODUCT, [d["product"] for d in deps])


if __name__ == "__main__":
    unittest.main()
