"""OHOS `.har` packaging contract (plan §6 Phase 4).

The container is assembled from synthetic `.so` inputs, so the layout can be
verified without the OHOS SDK on any host. The real NAPI shim is compiled by the
OHOS lane when `scripts/build.py package --lang arkts --platform ohos-arm64
--allow-cross` runs with the NDK present.
"""

import importlib.util
import tarfile
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


def _load_build():
    spec = importlib.util.spec_from_file_location("build", REPO / "scripts" / "build.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class HarPackaging(unittest.TestCase):
    def test_har_asset_name_is_a_publishable_arkts_package(self):
        build = _load_build()
        name = build.asset_name("v0.1.0-rc1", "ohos-arm64", ".har",
                                language=build.LANG_TOKEN["arkts"])
        self.assertEqual(name, "kylindriver-v0.1.0-rc1-arkts-ohos-arm64.har")
        match = build.ASSET_NAME_RE.match(name)
        self.assertIsNotNone(match, name)
        self.assertEqual(match.group("language"), "arkts")
        self.assertEqual(match.group("platform"), "ohos-arm64")
        # ArkTS is its own store slot, never merged into the `ts-any` asset.
        self.assertNotEqual(build.LANG_TOKEN["arkts"], build.LANG_TOKEN["node"])

    def test_har_embeds_the_compiled_slices(self):
        build = _load_build()
        with tempfile.TemporaryDirectory(prefix="KylinDriver-har-") as raw:
            base = Path(raw)
            libs = base / "pkg" / "arkts" / "libs" / "arm64-v8a"
            libs.mkdir(parents=True)
            (libs / "libkylindriver.so").write_bytes(b"fake core slice")
            (libs / "libkylindriver_napi.so").write_bytes(b"fake napi shim")

            build._arkts_har(base, "v0.1.0-rc1")

            container = base / "pkg" / "kylindriver-v0.1.0-rc1-arkts-ohos-arm64.har"
            self.assertTrue(container.is_file())
            with tarfile.open(container) as tar:
                members = {member.name for member in tar.getmembers()}
            for required in ("oh-package.json5", "Index.ets", "src/main/module.json5",
                             "src/main/ets/index.ets", "README.md", "LICENSE",
                             "libs/arm64-v8a/libkylindriver.so",
                             "libs/arm64-v8a/libkylindriver_napi.so"):
                self.assertIn(required, members)
            # A library always ships ArkTS source, never a prebuilt desktop library.
            self.assertFalse(any(name.endswith((".dll", ".dylib")) for name in members))

    def test_har_is_source_only_without_an_ohos_build(self):
        build = _load_build()
        with tempfile.TemporaryDirectory(prefix="KylinDriver-har-src-") as raw:
            base = Path(raw)
            build._arkts_har(base, "v0.1.0-rc1")
            container = base / "pkg" / "kylindriver-v0.1.0-rc1-arkts-ohos-arm64.har"
            self.assertTrue(container.is_file())
            with tarfile.open(container) as tar:
                members = {member.name for member in tar.getmembers()}
            self.assertIn("oh-package.json5", members)
            self.assertFalse(any(name.startswith("libs/") for name in members))

    def test_arkts_build_is_a_noop_off_the_ohos_row(self):
        build = _load_build()
        with tempfile.TemporaryDirectory(prefix="KylinDriver-arkts-") as raw:
            base = Path(raw)
            # A desktop row must not fail `--lang all`; the ArkTS package is OHOS-only.
            build._arkts_build(base, "windows-x64", "release")
            self.assertFalse((base / "pkg" / "arkts").exists())
