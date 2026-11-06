"""Raw C-ABI adapter for the shared golden corpus — no language binding involved.

Signatures mirror the generated `kylindriver.h` (cbindgen output), so `test/core`
exercises exactly the surface a consumer's own binding would call. A failed call
is translated into `case_list.CaseFailure` carrying the `KD_E_*` name, which is
what the corpus compares.
"""

from __future__ import annotations

import ctypes
import json
from pathlib import Path

import case_list
import env

KD_OK = 0
KD_E_BUFFER_TOO_SMALL = 2

ERROR_NAMES = {
    0: "KD_OK",
    1: "KD_E_INVALID_ARG",
    2: "KD_E_BUFFER_TOO_SMALL",
    3: "KD_E_NOT_FOUND",
    4: "KD_E_PROVIDER_UNAVAILABLE",
    5: "KD_E_AUTH_REQUIRED",
    6: "KD_E_NETWORK",
    7: "KD_E_STALE",
    8: "KD_E_VAULT",
    9: "KD_E_QUEUE_FULL",
    10: "KD_E_STORAGE",
    11: "KD_E_UNSUPPORTED",
    12: "KD_E_INTERNAL",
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


class KdConnectRequest(ctypes.Structure):
    _fields_ = [
        ("kind", ctypes.c_char_p),
        ("label", ctypes.c_char_p),
        ("endpoint", ctypes.c_char_p),
        ("username", ctypes.c_char_p),
        ("password", ctypes.c_char_p),
    ]


class KdListPage(ctypes.Structure):
    _fields_ = [
        ("next", ctypes.c_char * 64),
        ("total", ctypes.c_uint32),
    ]


class AbiClient:
    """Minimal corpus adapter over the packaged library."""

    def __init__(
        self,
        data_dir: str | Path,
        endpoint: str,
        library: str | Path | None = None,
        label: str = "Conformance NAS",
        username: str = "alice",
        password: str = "app-password",
    ) -> None:
        self.lib = ctypes.CDLL(str(library or env.packaged_library()))
        self._declare()
        self._client = ctypes.c_void_p()
        config = KdClientConfig(
            data_dir=str(data_dir).encode("utf-8"),
            interval_ms=0,
            on_reconnect=True,
            metered_ok=True,
            log_level=2,
            logger=None,
            kv_user=None,
            kv_get=None,
            kv_set=None,
            kv_del=None,
            kv_list=None,
        )
        self._check(
            self.lib.kd_client_new(ctypes.byref(config), ctypes.byref(self._client)),
            "kd_client_new",
        )
        self._provider = ctypes.c_void_p()
        request = KdConnectRequest(
            kind=b"webdav",
            label=label.encode("utf-8"),
            endpoint=endpoint.encode("utf-8"),
            username=username.encode("utf-8"),
            password=password.encode("utf-8"),
        )
        self._check(
            self.lib.kd_provider_connect(
                self._client, ctypes.byref(request), ctypes.byref(self._provider)
            ),
            "kd_provider_connect",
        )

    def _declare(self) -> None:
        lib = self.lib
        lib.kd_client_new.argtypes = [
            ctypes.POINTER(KdClientConfig),
            ctypes.POINTER(ctypes.c_void_p),
        ]
        lib.kd_client_new.restype = ctypes.c_int32
        lib.kd_client_free.argtypes = [ctypes.c_void_p]
        lib.kd_client_free.restype = None
        lib.kd_provider_connect.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(KdConnectRequest),
            ctypes.POINTER(ctypes.c_void_p),
        ]
        lib.kd_provider_connect.restype = ctypes.c_int32
        lib.kd_provider_free.argtypes = [ctypes.c_void_p]
        lib.kd_provider_free.restype = None
        lib.kd_put.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_char_p,
            ctypes.c_char_p,
            ctypes.c_uint64,
        ]
        lib.kd_put.restype = ctypes.c_int32
        lib.kd_get.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_char_p,
            ctypes.c_char_p,
            ctypes.c_uint64,
            ctypes.POINTER(ctypes.c_uint64),
        ]
        lib.kd_get.restype = ctypes.c_int32
        lib.kd_list.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_char_p,
            ctypes.POINTER(KdListPage),
            ctypes.c_char_p,
            ctypes.c_uint32,
            ctypes.POINTER(ctypes.c_uint32),
        ]
        lib.kd_list.restype = ctypes.c_int32
        lib.kd_delete.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p]
        lib.kd_delete.restype = ctypes.c_int32

    def _check(self, code: int, what: str) -> None:
        if code != KD_OK:
            raise case_list.CaseFailure(ERROR_NAMES.get(code, f"KD_UNKNOWN_{code}"), what)

    def put(self, path: str, payload: bytes) -> None:
        code = self.lib.kd_put(
            self._client,
            self._provider,
            path.encode("utf-8"),
            payload,
            len(payload),
        )
        self._check(code, f"put {path}")

    def get(self, path: str) -> bytes:
        needed = ctypes.c_uint64()
        code = self.lib.kd_get(
            self._client,
            self._provider,
            path.encode("utf-8"),
            None,
            0,
            ctypes.byref(needed),
        )
        if code == KD_E_BUFFER_TOO_SMALL:
            if needed.value == 0:
                return b""
            buffer = ctypes.create_string_buffer(needed.value)
            code = self.lib.kd_get(
                self._client,
                self._provider,
                path.encode("utf-8"),
                buffer,
                needed.value,
                ctypes.byref(needed),
            )
            self._check(code, f"get {path}")
            return buffer.raw[: needed.value]
        self._check(code, f"get {path}")
        return b""

    def list(self, prefix: str) -> list[str]:
        needed = ctypes.c_uint32()
        code = self.lib.kd_list(
            self._client,
            self._provider,
            prefix.encode("utf-8"),
            None,
            None,
            0,
            ctypes.byref(needed),
        )
        if code == KD_E_BUFFER_TOO_SMALL:
            buffer = ctypes.create_string_buffer(needed.value)
            page = KdListPage()
            code = self.lib.kd_list(
                self._client,
                self._provider,
                prefix.encode("utf-8"),
                ctypes.byref(page),
                buffer,
                needed.value,
                ctypes.byref(needed),
            )
            self._check(code, f"list {prefix!r}")
            payload = json.loads(buffer.raw[: needed.value].decode("utf-8"))
            return [item["path"] for item in payload["items"]]
        self._check(code, f"list {prefix!r}")
        return []

    def delete(self, path: str) -> None:
        code = self.lib.kd_delete(
            self._client, self._provider, path.encode("utf-8")
        )
        self._check(code, f"delete {path}")

    def close(self) -> None:
        if getattr(self, "_provider", None):
            self.lib.kd_provider_free(self._provider)
            self._provider = ctypes.c_void_p()
        if getattr(self, "_client", None):
            self.lib.kd_client_free(self._client)
            self._client = ctypes.c_void_p()
