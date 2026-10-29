#!/usr/bin/env python3
"""KylinDriver unified build entry point (tech_design.md §3.9).

Every build operation goes through this file: ``build`` compiles the Rust core
and regenerates the C header, ``test`` runs the format/lint/test/case-list
gates, ``e2e`` runs the QA end-to-end suite against the *packaged* artifact,
``package`` emits ``build/<os-arch>/``, ``publish`` stages a KylinArtifacts
manifest fragment for the release workflow, and ``clean`` removes build output.

The script is stdlib-only (Python 3.11+) and never writes outside ``build/``.

Usage:
    python scripts/build.py build   [--debug] [--target os-arch] [--with-icloud-bridge]
    python scripts/build.py test    [--skip-wrappers]
    python scripts/build.py e2e    [--skip-packaged-check]
    python scripts/build.py clean  [target ...]
    python scripts/build.py package [--skip-tests] [--debug] [--with-icloud-bridge]
    python scripts/build.py publish --version v0.1.0-rc1
"""

from __future__ import annotations

import argparse
import base64
import gzip
import hashlib
import io
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "build"
HEADER = BUILD / "include" / "kylindriver.h"
CASE_LIST = ROOT / "test" / "case_lists" / "core.json"
E2E_TESTS = ROOT / "test" / "e2e"
PY_WRAPPER = ROOT / "wrappers" / "python"
PY_TESTS = PY_WRAPPER / "tests"
FFI_PY = PY_WRAPPER / "kylindriver" / "_ffi.py"

ERROR_CODES = (
    "KD_OK",
    "KD_E_INVALID_ARG",
    "KD_E_BUFFER_TOO_SMALL",
    "KD_E_NOT_FOUND",
    "KD_E_PROVIDER_UNAVAILABLE",
    "KD_E_AUTH_REQUIRED",
    "KD_E_NETWORK",
    "KD_E_STALE",
    "KD_E_VAULT",
    "KD_E_QUEUE_FULL",
    "KD_E_STORAGE",
    "KD_E_UNSUPPORTED",
    "KD_E_INTERNAL",
)

MIN_SDK = {
    "windows-x64": "windows-10",
    "linux-x64": "glibc-2.35",
    "darwin-x64": "macos-11.0",
    "darwin-arm64": "macos-11.0",
}

# The iCloud connector is a Swift/CloudKit bridge linked into the crate, so it can
# only be built where Apple's toolchain and SDK exist (tech_design.md §3.6). It is
# off by default: the default gate never needs swiftc, and other platforms link
# the connector without it.
ICLOUD_BRIDGE_FEATURE = "icloud-bridge"


class BuildError(RuntimeError):
    """A failed build gate. The message is the actionable diagnosis."""


# ---------------------------------------------------------------------------
# helpers
# ---------------------------------------------------------------------------


def host_platform() -> str:
    system = sys.platform
    machine = platform.machine().lower()
    arch = "arm64" if machine in {"arm64", "aarch64"} else "x64"
    if system == "win32":
        return f"windows-{arch}"
    if system == "darwin":
        return f"darwin-{arch}"
    if system.startswith("linux"):
        return f"linux-{arch}"
    raise BuildError(f"unsupported host platform: {system}/{machine}")


def cargo_profile(debug: bool) -> str:
    return "debug" if debug else "release"


def cargo_args(debug: bool, *args: str) -> list[str]:
    profile = [] if debug else ["--release"]
    return ["cargo", *args, *profile]


def require_icloud_bridge_host() -> None:
    """Gate `--with-icloud-bridge` on an Apple host with the Swift compiler."""
    if not host_platform().startswith("darwin"):
        raise BuildError(
            "--with-icloud-bridge links the Swift CloudKit bridge and is only "
            "available on macOS/iOS hosts"
        )
    if shutil.which("swiftc") is None:
        raise BuildError(
            "--with-icloud-bridge needs swiftc; install the Xcode command line tools"
        )


def run(cmd: list[str], *, env: dict[str, str] | None = None) -> None:
    printable = " ".join(cmd)
    print(f"\n$ {printable}", flush=True)
    merged = os.environ.copy()
    if env:
        merged.update(env)
    result = subprocess.run(
        cmd,
        cwd=ROOT,
        env=merged,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    output = result.stdout or ""
    if output:
        print(output.rstrip(), flush=True)
    if result.returncode != 0:
        raise BuildError(f"command failed ({result.returncode}): {printable}")


def run_capture(cmd: list[str]) -> str:
    result = subprocess.run(
        cmd,
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if result.returncode != 0:
        raise BuildError(
            f"command failed ({result.returncode}): {' '.join(cmd)}\n{result.stdout}"
        )
    return result.stdout


def read_version() -> str:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if not match:
        raise BuildError("workspace Cargo.toml has no version")
    return match.group(1)


def library_name(platform_slug: str) -> str:
    if platform_slug.startswith("windows"):
        return "kylindriver.dll"
    if platform_slug.startswith("darwin"):
        return "libkylindriver.dylib"
    return "libkylindriver.so"


def target_dir(debug: bool) -> Path:
    return ROOT / "target" / cargo_profile(debug)


def check_headers() -> None:
    """A handwritten C header is a defect: cbindgen owns ``kylindriver.h``."""
    try:
        tracked = run_capture(["git", "ls-files", "*.h", "*.hpp"])
    except (BuildError, FileNotFoundError):
        print("warning: git unavailable; skipping tracked-header drift check")
        return
    files = [line for line in tracked.splitlines() if line.strip()]
    if files:
        raise BuildError(
            "handwritten C headers are not allowed; cbindgen generates "
            "build/include/kylindriver.h:\n  " + "\n  ".join(files)
        )


def check_header_generated() -> None:
    if not HEADER.is_file():
        raise BuildError(
            f"{HEADER} is missing; the cbindgen build script did not run"
        )
    text = HEADER.read_text(encoding="utf-8", errors="replace")
    if "Generated by cbindgen" not in text:
        raise BuildError(f"{HEADER} does not carry the generated-header banner")


def error_codes_from_header() -> set[str]:
    text = HEADER.read_text(encoding="utf-8", errors="replace")
    return set(re.findall(r"\bKD_(?:OK|E_[A-Z_]+)\b", text))


def error_codes_from_python() -> set[str]:
    text = FFI_PY.read_text(encoding="utf-8")
    return set(re.findall(r"\bKD_(?:OK|E_[A-Z_]+)\b", text))


# ---------------------------------------------------------------------------
# case lists
# ---------------------------------------------------------------------------


def payload_of(case: dict) -> bytes | None:
    if "payload_utf8" in case:
        return case["payload_utf8"].encode("utf-8")
    if "payload_base64" in case:
        return base64.b64decode(case["payload_base64"], validate=True)
    return None


def validate_case_lists() -> None:
    if not CASE_LIST.is_file():
        raise BuildError(f"missing shared case list: {CASE_LIST}")
    data = json.loads(CASE_LIST.read_text(encoding="utf-8"))
    if data.get("schema") != 1:
        raise BuildError(f"{CASE_LIST}: unsupported schema {data.get('schema')!r}")

    header_codes = error_codes_from_header()
    python_codes = error_codes_from_python()
    missing_header = set(ERROR_CODES) - header_codes
    missing_python = set(ERROR_CODES) - python_codes
    if missing_header:
        raise BuildError(f"header is missing error codes: {sorted(missing_header)}")
    if missing_python:
        raise BuildError(f"_ffi.py is missing error codes: {sorted(missing_python)}")

    seen: set[str] = set()
    for case in data.get("cases", []):
        case_id = case.get("id")
        if not case_id or case_id in seen:
            raise BuildError(f"case id is missing or duplicated: {case_id!r}")
        seen.add(case_id)

        op = case.get("op")
        if op not in {"put", "get", "list", "delete"}:
            raise BuildError(f"{case_id}: unknown op {op!r}")
        if not isinstance(case.get("path", ""), str):
            raise BuildError(f"{case_id}: path must be a string")

        expect_error = case.get("expect_error")
        if expect_error is not None:
            if expect_error not in ERROR_CODES:
                raise BuildError(f"{case_id}: unknown error code {expect_error!r}")
            if payload_of(case) is not None:
                raise BuildError(f"{case_id}: error cases carry no payload")
            continue

        payload = payload_of(case)
        if op in {"put", "get"}:
            if "sha256" not in case:
                raise BuildError(f"{case_id}: {op} case needs an expected sha256")
            if payload is not None:
                digest = hashlib.sha256(payload).hexdigest()
                if digest != case["sha256"]:
                    raise BuildError(
                        f"{case_id}: payload sha256 {digest} != {case['sha256']}"
                    )
                if "size" in case and len(payload) != case["size"]:
                    raise BuildError(
                        f"{case_id}: payload size {len(payload)} != {case['size']}"
                    )
        if op == "list" and not isinstance(case.get("expected_paths"), list):
            raise BuildError(f"{case_id}: list case needs expected_paths")
        if op == "delete" and not case.get("path"):
            raise BuildError(f"{case_id}: delete case needs a path")

    print(f"case lists: {len(seen)} cases valid")


# ---------------------------------------------------------------------------
# commands
# ---------------------------------------------------------------------------


def build(debug: bool = False, target: str | None = None, icloud_bridge: bool = False) -> None:
    slug = host_platform()
    if target and target != slug:
        raise BuildError(
            f"--target {target} is not supported on this host ({slug}); "
            "cross-compilation needs a dedicated toolchain and is handled in CI"
        )
    print(f"KylinDriver {read_version()} — building for {slug}")
    run(["cargo", "--version"])
    run(["rustc", "--version"])
    check_headers()
    args = cargo_args(debug, "build", "--workspace")
    if icloud_bridge:
        require_icloud_bridge_host()
        args += ["--features", ICLOUD_BRIDGE_FEATURE]
        print("iCloud bridge: linking the Swift CloudKit bridge into this build")
    run(args)
    check_header_generated()
    lib = target_dir(debug) / library_name(slug)
    if not lib.is_file():
        raise BuildError(f"expected library was not produced: {lib}")
    print(f"\nlibrary: {lib}\nheader:  {HEADER}")


def python_wrapper_tests() -> None:
    if not PY_TESTS.is_dir():
        raise BuildError(f"missing Python wrapper tests: {PY_TESTS}")
    if sys.version_info < (3, 11):
        raise BuildError("the Python wrapper requires Python 3.11+")
    env = {
        "KYLINDRIVER_CRED_STORE": "memory",
        "PYTHONIOENCODING": "utf-8",
    }
    run(
        [sys.executable, "-m", "unittest", "discover", "-s", str(PY_TESTS), "-v"],
        env=env,
    )


def test(skip_wrappers: bool = False, debug: bool = False) -> None:
    run(["cargo", "fmt", "--all", "--", "--check"])
    run(["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])
    run(["cargo", "test", "--workspace"])
    build(debug=debug)
    validate_case_lists()
    if skip_wrappers:
        print("skipping wrapper tests (--skip-wrappers)")
        return
    python_wrapper_tests()


def e2e(skip_packaged_check: bool = False) -> None:
    """Run the QA end-to-end suite against the packaged artifact.

    The E2E cases (Stage J, sourced from `ta_plan.md`) must exercise the
    artifact a consumer installs, never a build-tree binary — so this command
    first asserts `build/<os-arch>/` exists (a package step must have run),
    and the suite verifies the loaded library resolves inside it.
    """
    if not E2E_TESTS.is_dir():
        raise BuildError(f"missing E2E suite: {E2E_TESTS}")
    if sys.version_info < (3, 11):
        raise BuildError("the E2E suite requires Python 3.11+")
    slug = host_platform()
    packaged = BUILD / slug / library_name(slug)
    if not packaged.is_file() and not skip_packaged_check:
        raise BuildError(
            f"no packaged artifact at {packaged}; run "
            "`python scripts/build.py package` first (E2E never trusts a build-tree binary)"
        )
    env = {
        "KYLINDRIVER_CRED_STORE": "memory",
        "KYLINDRIVER_LIBRARY": str(packaged),
        "PYTHONIOENCODING": "utf-8",
    }
    run(
        [sys.executable, "-m", "unittest", "discover", "-s", str(E2E_TESTS), "-v"],
        env=env,
    )


def clean(targets: list[str] | None = None) -> None:
    """Remove build output (targeted by os-arch slug, or everything)."""
    host = host_platform()
    slugs = targets or [host]
    for slug in slugs:
        directory = BUILD / slug
        if directory.is_dir():
            shutil.rmtree(directory)
            print(f"removed {directory}")
        else:
            print(f"nothing to remove at {directory}")
    if BUILD.is_dir() and not any(BUILD.iterdir()):
        BUILD.rmdir()
        print(f"removed empty {BUILD}")
    print("note: build/include/<header> is cargo-managed; run `build` to regenerate it")


def package(debug: bool = False, skip_tests: bool = False, icloud_bridge: bool = False) -> Path:
    if not skip_tests:
        test(debug=debug)
        if icloud_bridge:
            # The gate above runs without the bridge, so it never needs a Swift
            # toolchain. Test and rebuild the configuration that does carry it,
            # so the packaged library is the linked one — and was tested as such.
            run(["cargo", "test", "--workspace", "--features", ICLOUD_BRIDGE_FEATURE])
            build(debug=debug, icloud_bridge=True)
    else:
        build(debug=debug, icloud_bridge=icloud_bridge)
        validate_case_lists()

    slug = host_platform()
    version = read_version()
    out = BUILD / slug
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)

    lib = target_dir(debug) / library_name(slug)
    if not lib.is_file():
        raise BuildError(f"missing library: {lib}")
    shutil.copy2(lib, out / lib.name)

    if slug.startswith("windows"):
        import_lib = target_dir(debug) / "kylindriver.dll.lib"
        if import_lib.is_file():
            shutil.copy2(import_lib, out / import_lib.name)

    shutil.copy2(HEADER, out / "kylindriver.h")
    license_file = ROOT / "LICENSE"
    if not license_file.is_file():
        raise BuildError("LICENSE is missing; Apache-2.0 packaging requires it")
    shutil.copy2(license_file, out / "LICENSE")

    metadata = {
        "name": "kylindriver",
        "version": version,
        "platform": slug,
        "abi_version": 0x0000_0100,
        "library": lib.name,
        "header": "kylindriver.h",
        "license": "Apache-2.0",
        "min_sdk": MIN_SDK.get(slug, "unknown"),
    }
    (out / "kylindriver.json").write_text(
        json.dumps(metadata, indent=2) + "\n", encoding="utf-8"
    )

    sums = []
    for item in sorted(out.iterdir()):
        if item.name == "SHA256SUMS":
            continue
        digest = hashlib.sha256(item.read_bytes()).hexdigest()
        sums.append(f"{digest}  {item.name}")
    (out / "SHA256SUMS").write_text("\n".join(sums) + "\n", encoding="utf-8")

    print(f"\npackage: {out}")
    for line in sums:
        print(f"  {line}")
    return out


def make_tarball(package_dir: Path, destination: Path) -> None:
    """Deterministic tar.gz: sorted entries, zeroed mtimes and ownership."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w") as tar:
        for item in sorted(package_dir.iterdir()):
            info = tarfile.TarInfo(item.name)
            info.size = item.stat().st_size
            info.mtime = 0
            info.mode = 0o644
            info.uid = 0
            info.gid = 0
            info.uname = ""
            info.gname = ""
            with item.open("rb") as handle:
                tar.addfile(info, handle)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with destination.open("wb") as handle:
        with gzip.GzipFile(fileobj=handle, mode="wb", mtime=0) as gz:
            gz.write(raw.getvalue())


def publish(version: str, icloud_bridge: bool = False) -> Path:
    if not re.fullmatch(r"v\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", version):
        raise BuildError(f"--version must look like v0.1.0-rc1, got {version!r}")
    crate_version = read_version()
    if not version.startswith(f"v{crate_version}"):
        raise BuildError(
            f"--version {version} does not match the crate version {crate_version}"
        )

    package_dir = package(icloud_bridge=icloud_bridge)
    slug = host_platform()
    release = BUILD / "release"
    release.mkdir(parents=True, exist_ok=True)
    filename = f"kylindriver-{version}-{slug}.tar.gz"
    tarball = release / filename
    make_tarball(package_dir, tarball)

    digest = hashlib.sha256(tarball.read_bytes()).hexdigest()
    entry = {
        "filename": filename,
        "platform": slug,
        "sha256": digest,
        "size": tarball.stat().st_size,
        "min_sdk": MIN_SDK.get(slug, "unknown"),
        "layer": "core",
        "download_url": (
            "https://github.com/KylinLabAI/KylinArtifacts/releases/download/"
            f"kylindriver-{version}/{filename}"
        ),
    }
    manifest = {
        "product": "kylindriver",
        "version": version,
        "git_tag": f"kylindriver-{version}",
        "assets": [entry],
    }
    manifest_path = release / "kylinartifacts.json"
    manifest_path.write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )

    print(f"\nstaged artifact: {tarball}")
    print(f"staged manifest: {manifest_path}")
    print(
        "upload is owned by the release workflow: publish this asset with "
        "`python scripts/kyart.py publish` from KylinArtifacts (pre-release channel)"
    )
    return tarball


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="build.py", description="KylinDriver unified build entry point"
    )
    sub = parser.add_subparsers(dest="command", required=True)

    build_cmd = sub.add_parser("build", help="compile the core and generate the header")
    build_cmd.add_argument("--debug", action="store_true", help="debug profile")
    build_cmd.add_argument("--release", action="store_true", help="release profile (default)")
    build_cmd.add_argument("--target", help="os-arch slug (native only)")
    build_cmd.add_argument(
        "--with-icloud-bridge",
        action="store_true",
        help="link the Swift CloudKit bridge (Apple hosts only)",
    )

    test_cmd = sub.add_parser("test", help="run every quality gate")
    test_cmd.add_argument(
        "--skip-wrappers", action="store_true", help="skip language wrapper tests"
    )

    e2e_cmd = sub.add_parser("e2e", help="run the QA end-to-end suite (packaged artifact)")
    e2e_cmd.add_argument(
        "--skip-packaged-check",
        action="store_true",
        help="do not require build/<os-arch>/ to exist first",
    )

    clean_cmd = sub.add_parser("clean", help="remove build output")
    clean_cmd.add_argument(
        "targets", nargs="*", help="os-arch slugs to clean (default: this host)"
    )

    package_cmd = sub.add_parser("package", help="emit build/<os-arch>/")
    package_cmd.add_argument("--debug", action="store_true", help="debug profile")
    package_cmd.add_argument(
        "--skip-tests", action="store_true", help="package without running the gates"
    )
    package_cmd.add_argument(
        "--with-icloud-bridge",
        action="store_true",
        help="link the Swift CloudKit bridge (Apple hosts only)",
    )

    publish_cmd = sub.add_parser("publish", help="stage a KylinArtifacts release")
    publish_cmd.add_argument("--version", required=True, help="release tag, e.g. v0.1.0-rc1")
    publish_cmd.add_argument(
        "--with-icloud-bridge",
        action="store_true",
        help="ship the Apple artifact with the Swift CloudKit bridge linked in",
    )

    args = parser.parse_args(argv)
    try:
        if args.command == "build":
            build(
                debug=args.debug,
                target=args.target,
                icloud_bridge=args.with_icloud_bridge,
            )
        elif args.command == "test":
            test(skip_wrappers=args.skip_wrappers)
        elif args.command == "e2e":
            e2e(skip_packaged_check=args.skip_packaged_check)
        elif args.command == "clean":
            clean(args.targets)
        elif args.command == "package":
            package(
                debug=args.debug,
                skip_tests=args.skip_tests,
                icloud_bridge=args.with_icloud_bridge,
            )
        elif args.command == "publish":
            publish(args.version, icloud_bridge=args.with_icloud_bridge)
    except BuildError as err:
        print(f"\nbuild.py: error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
