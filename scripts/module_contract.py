"""Single source of truth for app-owned native module resolution.

The contract file lives in ``ci/module-contract.json``. This helper never reads
``KYLINDRIVER_LIBRARY``, ``KYLINDRIVER_LIB_DIR``, ``DYLD_LIBRARY_PATH``,
``LD_LIBRARY_PATH`` or ``KYLINDRIVER_NAPI_ADDON`` to locate a module. An
explicit call-site path and
executable/package-relative bundle paths are the only authorities.
"""
from __future__ import annotations

import json
import os
import platform as platform_mod
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CONTRACT_PATH = REPO_ROOT / "ci" / "module-contract.json"
CORE_MODULE_ID = "kylindriver-core"

FORBIDDEN_LOCATORS = (
    "KYLINDRIVER_LIBRARY",
    "KYLINDRIVER_LIB_DIR",
    "DYLD_LIBRARY_PATH",
    "LD_LIBRARY_PATH",
    "KYLINDRIVER_NAPI_ADDON",
)

REQUIRED_FIELDS = (
    "id",
    "platform_slices",
    "binding",
    "native_file",
    "dev_materialization_path",
    "build_stage_path",
    "install_path",
    "runtime_resolver",
    "integrity_proof",
)

_SYSTEM_PATH_PREFIXES = ("/usr/", "/lib/", "system32", "c:\\windows\\")


class ContractError(RuntimeError):
    """Raised when the module contract or a staged module is unusable."""


def load_contract(path: Path | str | None = None) -> dict:
    source = Path(path) if path is not None else CONTRACT_PATH
    try:
        data = json.loads(source.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise ContractError("cannot read module contract %s: %s" % (source, exc)) from exc
    if not isinstance(data.get("modules"), list) or not data["modules"]:
        raise ContractError("module contract %s has no modules" % source)
    ids = [entry.get("id") for entry in data["modules"]]
    if len(ids) != len(set(ids)):
        raise ContractError("module contract has duplicate module ids")
    return data


def validate_contract(path: Path | str | None = None) -> dict:
    data = load_contract(path)
    for entry in data["modules"]:
        missing = [field for field in REQUIRED_FIELDS if not entry.get(field)]
        if missing:
            raise ContractError(
                "module %r is missing contract fields: %s" % (entry.get("id"), ", ".join(missing)))
        for field in ("dev_materialization_path", "build_stage_path", "install_path"):
            value = str(entry[field]).lower()
            if any(value.startswith(prefix) for prefix in _SYSTEM_PATH_PREFIXES):
                raise ContractError(
                    "module %r field %s points to a system library directory" % (entry["id"], field))
    return data


def get_module(module_id: str = CORE_MODULE_ID, path: Path | str | None = None) -> dict:
    data = validate_contract(path)
    for entry in data["modules"]:
        if entry.get("id") == module_id:
            return entry
    raise ContractError("module contract has no module %r" % module_id)


def declared_version(product: str | None = None) -> str:
    """Return a dependency's pinned version from ``kylinartifacts.json``.

    The manifest is the single source of dependency facts; this contract only
    describes how the app consumes the module and never carries a second copy
    of its version. An absent or malformed declaration resolves to "".
    """
    if product is None:
        product = load_contract().get("product", "")
    path = REPO_ROOT / "kylinartifacts.json"
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return ""
    declared = data.get("dependencies") if isinstance(data, dict) else None
    if not isinstance(declared, list):
        return ""
    for dep in declared:
        if isinstance(dep, dict) and dep.get("product") == product:
            version = dep.get("version")
            if isinstance(version, str) and version.strip():
                return version.strip()
    return ""


def host_platform_slug() -> str:
    system = platform_mod.system().lower()
    arch = "arm64" if platform_mod.machine().lower() in ("arm64", "aarch64") else "x64"
    if system == "darwin":
        return "darwin-" + arch
    if system == "windows":
        return "windows-" + arch
    return "linux-" + arch


def native_file(platform_slug: str | None = None,
                module_id: str = CORE_MODULE_ID) -> str:
    module = get_module(module_id)
    slug = platform_slug or host_platform_slug()
    files = module.get("native_file")
    if isinstance(files, str):
        return files
    if not isinstance(files, dict):
        raise ContractError("module %s has no native_file table" % module_id)
    exact = files.get(slug)
    if exact:
        return exact
    family = slug.split("-", 1)[0] + "-*"
    exact = files.get(family)
    if exact:
        return exact
    raise ContractError("module %s has no native file for %s" % (module_id, slug))


def bundle_candidates(root: Path | str | None = None,
                      platform_slug: str | None = None,
                      config: str = "release") -> list[Path]:
    """App-owned search paths only, ordered by specificity."""
    base = Path(root) if root is not None else REPO_ROOT
    slug = platform_slug or host_platform_slug()
    name = native_file(slug)
    build_root = base / "build" / slug / config
    os_name, _, arch = slug.partition("-")
    paths = [
        build_root / "bin" / name,
        build_root / "lib" / name,
        build_root / "stage" / "lib" / name,
        build_root / "stage" / "core" / "lib" / os_name / arch / name,
        build_root / name,
        base / "vendor" / "kylindriver" / "bin" / name,
        base / "vendor" / "kylindriver" / "lib" / name,
        base / "vendor" / "kylindriver" / name,
        base / "bin" / name,
        base / "lib" / name,
        base / "lib" / slug / name,
        base / "native" / name,
    ]
    version = declared_version()
    if version:
        paths.append(base / version / "lib" / slug / name)
    return paths


def resolve_library(explicit_path: Path | str | None = None,
                    root: Path | str | None = None,
                    platform_slug: str | None = None,
                    config: str = "release") -> Path:
    """Resolve the native module or fail closed with an actionable error.

    An explicit path is exclusive: a typo must never silently fall back to a
    different build tree or a globally installed library.
    """
    slug = platform_slug or host_platform_slug()
    name = native_file(slug)
    if explicit_path:
        candidate = Path(explicit_path)
        if not candidate.is_file():
            raise ContractError(
                "native module kylindriver-core (%s) not found at explicit path %s; "
                "no fallback is attempted" % (name, candidate))
        return candidate.resolve()
    candidates = bundle_candidates(root, slug, config)
    for candidate in candidates:
        if candidate.is_file():
            return candidate.resolve()
    searched = ", ".join(str(path) for path in candidates)
    raise ContractError(
        "native module kylindriver-core (%s) not found for %s; stage it through "
        "'python scripts/build.py build' or the installed app bundle. "
        "Searched app-owned paths: %s" % (name, slug, searched))


def clean_environment(env: dict | None = None) -> dict:
    """Return a copy without module-location variables.

    Used only to prove clean-environment operation; the resolver itself does
    not read these variables, so their presence can never change the result.
    """
    source = dict(os.environ if env is None else env)
    for name in FORBIDDEN_LOCATORS:
        source.pop(name, None)
    return source
