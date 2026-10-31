"""ctypes mirror of the generated ``kylindriver.h`` (ABI v0.1.0).

This module only declares the C surface. Behaviour lives in the Rust core;
``kylindriver`` forwards to it. Keep the struct layout in sync with
``build/include/kylindriver.h`` (cbindgen regenerates that file on every build).
"""

from __future__ import annotations

import ctypes
import os
import sys
from pathlib import Path

# Error codes (tech_design.md §3.8, append-only).
KD_OK = 0
KD_E_INVALID_ARG = 1
KD_E_BUFFER_TOO_SMALL = 2
KD_E_NOT_FOUND = 3
KD_E_PROVIDER_UNAVAILABLE = 4
KD_E_AUTH_REQUIRED = 5
KD_E_NETWORK = 6
KD_E_STALE = 7
KD_E_VAULT = 8
KD_E_QUEUE_FULL = 9
KD_E_STORAGE = 10
KD_E_UNSUPPORTED = 11
KD_E_INTERNAL = 12

ERROR_NAMES = {
    KD_OK: "KD_OK",
    KD_E_INVALID_ARG: "KD_E_INVALID_ARG",
    KD_E_BUFFER_TOO_SMALL: "KD_E_BUFFER_TOO_SMALL",
    KD_E_NOT_FOUND: "KD_E_NOT_FOUND",
    KD_E_PROVIDER_UNAVAILABLE: "KD_E_PROVIDER_UNAVAILABLE",
    KD_E_AUTH_REQUIRED: "KD_E_AUTH_REQUIRED",
    KD_E_NETWORK: "KD_E_NETWORK",
    KD_E_STALE: "KD_E_STALE",
    KD_E_VAULT: "KD_E_VAULT",
    KD_E_QUEUE_FULL: "KD_E_QUEUE_FULL",
    KD_E_STORAGE: "KD_E_STORAGE",
    KD_E_UNSUPPORTED: "KD_E_UNSUPPORTED",
    KD_E_INTERNAL: "KD_E_INTERNAL",
}

# Status kinds (tech_design.md §3.10).
STATUS_IDLE = 0
STATUS_SYNCING = 1
STATUS_PROGRESS = 2
STATUS_ERROR = 3
STATUS_AUTH_REQUIRED = 4

STATUS_NAMES = {
    STATUS_IDLE: "idle",
    STATUS_SYNCING: "syncing",
    STATUS_PROGRESS: "progress",
    STATUS_ERROR: "error",
    STATUS_AUTH_REQUIRED: "auth_required",
}


class KdClientConfig(ctypes.Structure):
    _fields_ = [
        ("data_dir", ctypes.c_char_p),
        ("interval_ms", ctypes.c_uint64),
        ("on_reconnect", ctypes.c_bool),
        ("metered_ok", ctypes.c_bool),
        ("log_level", ctypes.c_int32),
        ("logger", ctypes.c_void_p),
        ("kv_user", ctypes.c_void_p),
        ("kv_get", ctypes.c_void_p),
        ("kv_set", ctypes.c_void_p),
        ("kv_del", ctypes.c_void_p),
        ("kv_list", ctypes.c_void_p),
    ]


class KdProviderInfo(ctypes.Structure):
    _fields_ = [
        ("kind", ctypes.c_char * 32),
        ("label", ctypes.c_char * 64),
        ("display_name", ctypes.c_char * 96),
        ("available", ctypes.c_bool),
    ]


class KdProbeResult(ctypes.Structure):
    _fields_ = [
        ("available", ctypes.c_bool),
        ("detail", ctypes.c_char * 128),
    ]


class KdConnectRequest(ctypes.Structure):
    _fields_ = [
        ("kind", ctypes.c_char_p),
        ("label", ctypes.c_char_p),
        ("endpoint", ctypes.c_char_p),
        ("username", ctypes.c_char_p),
        ("password", ctypes.c_char_p),
    ]


class KdSyncOptions(ctypes.Structure):
    _fields_ = [("restore_probe", ctypes.c_bool)]


class KdListPage(ctypes.Structure):
    _fields_ = [
        ("next", ctypes.c_char * 64),
        ("total", ctypes.c_uint32),
    ]


class KdStatusEvent(ctypes.Structure):
    _fields_ = [
        ("kind", ctypes.c_int32),
        ("provider_id", ctypes.c_char * 64),
        ("pending", ctypes.c_uint32),
        ("total", ctypes.c_uint32),
        ("error_code", ctypes.c_int32),
        ("message", ctypes.c_char * 256),
    ]


KdStatusCallback = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(KdStatusEvent))


def _library_names() -> list[str]:
    if sys.platform == "win32":
        return ["kylindriver.dll"]
    if sys.platform == "darwin":
        return ["libkylindriver.dylib"]
    return ["libkylindriver.so"]


def _candidate_paths() -> list[Path]:
    candidates: list[Path] = []
    override = os.environ.get("KYLINDRIVER_LIBRARY")
    if override:
        candidates.append(Path(override))

    here = Path(__file__).resolve()
    repo = here.parents[3]  # wrappers/python/kylindriver/_ffi.py -> repo root
    names = _library_names()

    for profile in ("release", "debug"):
        for name in names:
            candidates.append(repo / "target" / profile / name)

    build_root = repo / "build"
    if build_root.is_dir():
        for child in sorted(build_root.iterdir()):
            if child.is_dir():
                for profile in ("release", "debug"):
                    for name in names:
                        candidates.append(child / profile / "lib" / name)
                for name in names:
                    candidates.append(child / name)

    for name in names:
        candidates.append(here.parent / name)
    return candidates


def load_library() -> ctypes.CDLL:
    """Load ``libkylindriver`` from ``KYLINDRIVER_LIBRARY`` or a local build."""
    errors: list[str] = []
    for path in _candidate_paths():
        if not path.is_file():
            continue
        try:
            library = ctypes.CDLL(str(path))
        except OSError as err:  # pragma: no cover - platform specific
            errors.append(f"{path}: {err}")
            continue
        _declare(library)
        return library

    searched = "\n".join(f"  {path}" for path in _candidate_paths())
    detail = f"\nloader errors:\n{chr(10).join(errors)}" if errors else ""
    raise OSError(
        "libkylindriver was not found. Build it with "
        "`python scripts/build.py build` or set KYLINDRIVER_LIBRARY."
        f"\nsearched:\n{searched}{detail}"
    )


def _declare(lib: ctypes.CDLL) -> None:
    c = ctypes
    lib.kd_client_new.argtypes = [c.POINTER(KdClientConfig), c.POINTER(c.c_void_p)]
    lib.kd_client_new.restype = c.c_int32
    lib.kd_client_free.argtypes = [c.c_void_p]
    lib.kd_client_free.restype = None

    lib.kd_provider_count.argtypes = [c.c_void_p, c.POINTER(c.c_uint32)]
    lib.kd_provider_count.restype = c.c_int32
    lib.kd_provider_info_get.argtypes = [
        c.c_void_p,
        c.c_uint32,
        c.POINTER(KdProviderInfo),
    ]
    lib.kd_provider_info_get.restype = c.c_int32
    lib.kd_provider_probe.argtypes = [c.c_void_p, c.c_char_p, c.POINTER(KdProbeResult)]
    lib.kd_provider_probe.restype = c.c_int32
    lib.kd_provider_connect.argtypes = [
        c.c_void_p,
        c.POINTER(KdConnectRequest),
        c.POINTER(c.c_void_p),
    ]
    lib.kd_provider_connect.restype = c.c_int32
    lib.kd_provider_disconnect.argtypes = [c.c_void_p, c.c_void_p]
    lib.kd_provider_disconnect.restype = c.c_int32
    lib.kd_provider_free.argtypes = [c.c_void_p]
    lib.kd_provider_free.restype = None

    lib.kd_provider_oauth_start.argtypes = [
        c.c_void_p,
        c.c_char_p,
        c.c_char_p,
        c.c_uint32,
        c.POINTER(c.c_uint32),
    ]
    lib.kd_provider_oauth_start.restype = c.c_int32
    lib.kd_provider_oauth_complete.argtypes = [c.c_void_p, c.c_char_p]
    lib.kd_provider_oauth_complete.restype = c.c_int32

    lib.kd_put.argtypes = [
        c.c_void_p,
        c.c_void_p,
        c.c_char_p,
        c.POINTER(c.c_uint8),
        c.c_uint64,
    ]
    lib.kd_put.restype = c.c_int32
    lib.kd_get.argtypes = [
        c.c_void_p,
        c.c_void_p,
        c.c_char_p,
        c.POINTER(c.c_uint8),
        c.c_uint64,
        c.POINTER(c.c_uint64),
    ]
    lib.kd_get.restype = c.c_int32
    lib.kd_list.argtypes = [
        c.c_void_p,
        c.c_void_p,
        c.c_char_p,
        c.POINTER(KdListPage),
        c.c_char_p,
        c.c_uint32,
        c.POINTER(c.c_uint32),
    ]
    lib.kd_list.restype = c.c_int32
    lib.kd_delete.argtypes = [c.c_void_p, c.c_void_p, c.c_char_p]
    lib.kd_delete.restype = c.c_int32
    lib.kd_sync.argtypes = [c.c_void_p, c.c_void_p, c.POINTER(KdSyncOptions)]
    lib.kd_sync.restype = c.c_int32
    lib.kd_queue_stats.argtypes = [
        c.c_void_p,
        c.POINTER(c.c_uint32),
        c.POINTER(c.c_uint64),
    ]
    lib.kd_queue_stats.restype = c.c_int32

    lib.kd_vault_enable.argtypes = [c.c_void_p, c.c_void_p, c.c_char_p]
    lib.kd_vault_enable.restype = c.c_int32
    lib.kd_vault_disable.argtypes = [c.c_void_p, c.c_void_p, c.c_char_p]
    lib.kd_vault_disable.restype = c.c_int32
    lib.kd_vault_status.argtypes = [c.c_void_p, c.c_void_p, c.POINTER(c.c_bool)]
    lib.kd_vault_status.restype = c.c_int32

    lib.kd_status_subscribe.argtypes = [c.c_void_p, KdStatusCallback, c.c_void_p]
    lib.kd_status_subscribe.restype = c.c_int32
    lib.kd_status_unsubscribe.argtypes = [c.c_void_p]
    lib.kd_status_unsubscribe.restype = c.c_int32

    lib.kd_error_message.argtypes = [c.c_int32]
    lib.kd_error_message.restype = c.c_char_p
    lib.kd_version.argtypes = []
    lib.kd_version.restype = c.c_uint32
