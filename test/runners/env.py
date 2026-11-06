"""Shared helpers for the centralized conformance suites.

`test/core` (the kernel through the raw C ABI) and `test/wrappers` (the language
bindings) both run `test/case_lists/core.json` against the **packaged** artifact
(`build/<platform>/<config>/lib/`). This module deliberately stays independent of
`test/e2e/common.py`: the QA end-to-end suite owns its own helpers, and neither
conformance suite may start depending on the other layer.

Runtime output goes to the system temp folder (`%TEMP%/KylinDriver/conformance/`),
never into the repository tree.

The suites reuse the `DavServer` stub from `wrappers/python/tests` as their
provider fixture. That is a test HTTP server, not a binding: importing it never
exercises the Python wrapper, so `test/core` still measures the raw kernel.
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
from pathlib import Path
from uuid import uuid4

REPO = Path(__file__).resolve().parents[2]
BUILD = REPO / "build"
HEADLESS_CRED_STORE = "memory"


def host_platform() -> str:
    if sys.platform == "win32":
        return "windows-x64"
    if sys.platform == "darwin":
        import platform

        arch = "arm64" if platform.machine().lower() in {"arm64", "aarch64"} else "x64"
        return f"darwin-{arch}"
    if sys.platform.startswith("linux"):
        import platform

        arch = "arm64" if platform.machine().lower() in {"arm64", "aarch64"} else "x64"
        return f"linux-{arch}"
    raise RuntimeError(f"unsupported host platform: {sys.platform}")


def library_name(slug: str) -> str:
    if slug.startswith("windows"):
        return "kylindriver.dll"
    if slug.startswith("darwin"):
        return "libkylindriver.dylib"
    return "libkylindriver.so"


def build_config() -> str:
    """`debug` when the caller asked for it, else `release` (build.py sets the env)."""
    return os.environ.get("KYLINDRIVER_CONFIG", "release").strip() or "release"


def packaged_library() -> Path:
    """The artifact a consumer installs; a conformance run never trusts a build-tree copy."""
    slug = host_platform()
    candidate = BUILD / slug / build_config() / "lib" / library_name(slug)
    if candidate.is_file():
        return candidate
    raise AssertionError(
        "conformance suites run against the packaged artifact, and none was found at "
        f"{candidate}. Run `python scripts/build.py test --lang rust` first."
    )


def runtime_dir(name: str) -> Path:
    """Repo-scoped scratch dir inside the system temp folder, private to this process."""
    base = (
        Path(tempfile.gettempdir())
        / "KylinDriver"
        / "conformance"
        / f"{name}-{os.getpid()}-{uuid4().hex[:8]}"
    )
    if base.exists():
        shutil.rmtree(base)
    base.mkdir(parents=True, exist_ok=True)
    return base


def configure_headless_environment() -> None:
    """Pin the in-memory credential store (CI runners have no OS secure store)."""
    os.environ.setdefault("KYLINDRIVER_CRED_STORE", HEADLESS_CRED_STORE)
