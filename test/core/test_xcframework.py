"""iOS XCFramework packaging contract (plan §6 Phase 3).

These assertions run on any host: the bundle is assembled from synthetic `.a`
inputs, so the layout is verified without an Apple toolchain. Real slice
production is exercised by the macOS CI lane when it packages `ios-arm64`.
"""

import importlib.util
import re
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


def _load_build():
    spec = importlib.util.spec_from_file_location("build", REPO / "scripts" / "build.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_ios_slice_is_static_and_desktop_stays_dynamic():
    build = _load_build()
    assert build.library_name("ios-arm64") == "libkylindriver.a"
    assert build.library_name("ios-sim-arm64") == "libkylindriver.a"
    assert build.library_name("darwin-arm64") == "libkylindriver.dylib"
    assert build.library_name("android-arm64") == "libkylindriver.so"
    assert build.library_name("windows-x64") == "kylindriver.dll"


def test_xcframework_declares_device_and_simulator_slices():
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

        import plistlib
        top = plistlib.loads((bundle / "Info.plist").read_bytes())
        assert top["CFBundlePackageType"] == "XFWK"
        assert top["XCFrameworkFormatVersion"] == "1.0"
        available = {entry["LibraryIdentifier"]: entry
                     for entry in top["AvailableLibraries"]}
        assert set(available) == {"ios-arm64", "ios-arm64-simulator",
                                  "ios-x86_64-simulator"}
        device = available["ios-arm64"]
        assert device["SupportedPlatform"] == "ios"
        assert device["SupportedArchitectures"] == ["arm64"]
        assert "SupportedPlatformVariant" not in device
        for identifier in ("ios-arm64-simulator", "ios-x86_64-simulator"):
            assert available[identifier]["SupportedPlatformVariant"] == "simulator"
        for entry in available.values():
            assert entry["LibraryPath"] == "libkylindriver.a"

        for identifier in available:
            slice_dir = bundle / identifier
            assert (slice_dir / "libkylindriver.a").is_file()
            assert (slice_dir / "Headers" / "kylindriver.h").is_file()
            info = plistlib.loads((slice_dir / "Info.plist").read_bytes())
            assert info["CFBundleShortVersionString"] == "0.1.0-rc1"
            # The bundle members are static archives, never a dylib.
            assert not list(slice_dir.glob("*.dylib"))


def test_xcframework_asset_name_is_a_publishable_core_slice():
    build = _load_build()
    name = build.asset_name("v0.1.0-rc1", "ios-arm64", ".xcframework.tar.gz")
    match = build.ASSET_NAME_RE.match(name)
    assert match is not None, name
    assert match.group("language") is None
    assert match.group("platform") == "ios-arm64"
    assert match.group("ext") == ".xcframework.tar.gz"
    assert re.search(r"ios-arm64", name)
