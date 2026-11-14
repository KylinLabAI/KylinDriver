"""iOS XCFramework packaging contract (plan §6 Phase 3).

These assertions run on any host: the bundle is assembled from synthetic `.a`
inputs, so the layout is verified without an Apple toolchain. Real slice
production is exercised by the macOS CI lane when it packages `ios-arm64`.
"""

import importlib.util
import plistlib
import re
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


def _load_build():
    spec = importlib.util.spec_from_file_location("build", REPO / "scripts" / "build.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class XCFrameworkPackaging(unittest.TestCase):
    def test_ios_slice_is_static_and_desktop_stays_dynamic(self):
        build = _load_build()
        self.assertEqual(build.library_name("ios-arm64"), "libkylindriver.a")
        self.assertEqual(build.library_name("ios-sim-arm64"), "libkylindriver.a")
        self.assertEqual(build.library_name("darwin-arm64"), "libkylindriver.dylib")
        self.assertEqual(build.library_name("android-arm64"), "libkylindriver.so")
        self.assertEqual(build.library_name("windows-x64"), "kylindriver.dll")

    def test_xcframework_declares_device_and_simulator_slices(self):
        build = _load_build()
        with tempfile.TemporaryDirectory(prefix="KylinDriver-xcframework-") as raw:
            root = Path(raw)
            header = root / "kylindriver.h"
            header.write_text("/* generated header */\n", encoding="utf-8")
            slices = []
            for slug, identifier, platform, variant, arch in build.XCFRAMEWORK_SLICES:
                library = root / slug / "libkylindriver.a"
                library.parent.mkdir(parents=True, exist_ok=True)
                library.write_bytes(b"fake static archive for " + slug.encode())
                slices.append({"library": library, "header": header,
                               "identifier": identifier, "platform": platform,
                               "variant": variant, "arch": arch})
            bundle = root / "KylinDriver.xcframework"
            build.build_xcframework(bundle, slices, "v0.1.0-rc1")

            top = plistlib.loads((bundle / "Info.plist").read_bytes())
            self.assertEqual(top["CFBundlePackageType"], "XFWK")
            self.assertEqual(top["XCFrameworkFormatVersion"], "1.0")
            available = {entry["LibraryIdentifier"]: entry
                         for entry in top["AvailableLibraries"]}
            self.assertEqual(set(available), {"ios-arm64", "ios-arm64-simulator",
                                              "ios-x86_64-simulator"})
            device = available["ios-arm64"]
            self.assertEqual(device["SupportedPlatform"], "ios")
            self.assertEqual(device["SupportedArchitectures"], ["arm64"])
            self.assertNotIn("SupportedPlatformVariant", device)
            for identifier in ("ios-arm64-simulator", "ios-x86_64-simulator"):
                self.assertEqual(available[identifier]["SupportedPlatformVariant"],
                                 "simulator")
            for entry in available.values():
                self.assertEqual(entry["LibraryPath"], "libkylindriver.a")

            for identifier in available:
                slice_dir = bundle / identifier
                self.assertTrue((slice_dir / "libkylindriver.a").is_file())
                self.assertTrue((slice_dir / "Headers" / "kylindriver.h").is_file())
                info = plistlib.loads((slice_dir / "Info.plist").read_bytes())
                self.assertEqual(info["CFBundleShortVersionString"], "0.1.0-rc1")
                # The bundle members are static archives, never a dylib.
                self.assertEqual(list(slice_dir.glob("*.dylib")), [])

    def test_xcframework_asset_name_is_a_publishable_core_slice(self):
        build = _load_build()
        name = build.asset_name("v0.1.0-rc1", "ios-arm64-xcframework", ".tar.gz")
        match = build.ASSET_NAME_RE.match(name)
        self.assertIsNotNone(match, name)
        self.assertIsNone(match.group("language"))
        # A distinct slot from the raw device slice, or the store collapses them.
        self.assertEqual(match.group("platform"), "ios-arm64-xcframework")
        self.assertNotEqual(match.group("platform"), "ios-arm64")
        self.assertEqual(match.group("ext"), ".tar.gz")
