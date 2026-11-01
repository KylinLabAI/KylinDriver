"""Shared helpers for the KylinDriver QA end-to-end suite.

Stage J rules encoded here (ta_plan.md "Test package" + ta_solution.md §6):

- E2E runs against the **packaged** artifact (`build/<platform>/<config>/`), never a
  build-tree binary. `packaged_library()` fails the run otherwise.
- Runtime output goes to the system temp folder, never into the repo tree.
- Credentials stay in the in-memory store: CI runners have no OS secure store.
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
import time
from pathlib import Path
from uuid import uuid4

REPO = Path(__file__).resolve().parents[2]
BUILD = REPO / "build"
E2E = Path(__file__).resolve().parent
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
    """The artifact a consumer installs, or a clear failure saying why not."""
    slug = host_platform()
    candidate = BUILD / slug / build_config() / "lib" / library_name(slug)
    if candidate.is_file():
        return candidate
    raise AssertionError(
        "E2E must run against the packaged artifact, and none was found at "
        f"{candidate}. Run `python scripts/build.py test --lang rust` first "
        "(ta_plan.md: never a locally rebuilt build-tree binary)."
    )


def runtime_dir(name: str) -> Path:
    """Repo-scoped scratch dir inside the system temp folder, empty for this run.

    Unique per PROCESS (TODO-004): the base path used to be deterministic, so two
    concurrent suite runs on the same host — or a killed run's orphan worker still
    holding `meta.db` — collided on the same directory: `shutil.rmtree` died with
    WinError 32 and every client write hit the 5 s SQLite busy timeout, crawling
    passes past the `wait_for` budget (the windows-x64 flake). A per-process
    suffix makes each run's scratch private.
    """
    base = (
        Path(tempfile.gettempdir())
        / "KylinDriver"
        / "e2e"
        / f"{name}-{os.getpid()}-{uuid4().hex[:8]}"
    )
    # An interrupted earlier run leaves queued rows behind; reusing them silently
    # changes this run's expected counts, so every case starts from clean state.
    if base.exists():
        shutil.rmtree(base)
    base.mkdir(parents=True, exist_ok=True)
    return base


def configure_headless_environment() -> None:
    """Pin the in-memory credential store and the packaged library path."""
    os.environ.setdefault("KYLINDRIVER_CRED_STORE", HEADLESS_CRED_STORE)
    os.environ["KYLINDRIVER_LIBRARY"] = str(packaged_library())
    if str(REPO / "wrappers" / "python") not in sys.path:
        sys.path.insert(0, str(REPO / "wrappers" / "python"))


def wait_for(what: str, predicate, timeout: float = 20.0) -> bool:
    """Poll until `predicate()` is true; the worker flushes asynchronously."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {what}")
