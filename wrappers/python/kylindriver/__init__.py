"""Thin Python binding over the ``libkylindriver`` C ABI.

The wrapper marshals arguments and maps result codes to
:class:`KylinDriverError`. All storage, sync, conflict, and crypto behaviour
lives in the Rust core.

This binding is **headless** on purpose: it exposes the chooser rows
(:meth:`Client.providers`) and the status stream (:meth:`Client.on_status`) but
ships no picker dialog or status-card widget — render those in the host
application.

Quick start::

    from kylindriver import Client

    with Client("./data") as client:
        provider = client.connect(
            "webdav",
            label="Home NAS",
            endpoint="https://nas.example/dav/",
            username="alice",
            password="app-password",
        )
        provider.put("notes/today.md", b"hello")
        print(provider.get("notes/today.md"))
"""

from __future__ import annotations

import ctypes
import json
from ctypes import byref, c_bool, c_uint8, c_uint32, c_uint64, create_string_buffer
from typing import Any, Callable, Optional

from . import _ffi
from ._ffi import (
    ERROR_NAMES,
    KD_E_AUTH_REQUIRED,
    KD_E_BUFFER_TOO_SMALL,
    KD_E_INTERNAL,
    KD_E_INVALID_ARG,
    KD_E_NETWORK,
    KD_E_NOT_FOUND,
    KD_E_PROVIDER_UNAVAILABLE,
    KD_E_QUEUE_FULL,
    KD_E_STALE,
    KD_E_STORAGE,
    KD_E_UNSUPPORTED,
    KD_E_VAULT,
    KD_OK,
    STATUS_NAMES,
    KdClientConfig,
    KdConnectRequest,
    KdListPage,
    KdProbeResult,
    KdProviderInfo,
    KdStatusCallback,
    KdSyncOptions,
)

__all__ = [
    "Client",
    "KylinDriverError",
    "Provider",
    "STATUS_NAMES",
    "ERROR_NAMES",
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
    "error_message",
    "version",
]

__version__ = "0.1.2"


def _text(value: bytes) -> str:
    return value.split(b"\x00", 1)[0].decode("utf-8", "replace")


def _as_bytes(data: Any) -> bytes:
    if isinstance(data, bytes):
        return data
    if isinstance(data, bytearray):
        return bytes(data)
    if isinstance(data, memoryview):
        return data.tobytes()
    if isinstance(data, str):
        return data.encode("utf-8")
    raise TypeError(f"data must be bytes or str, not {type(data).__name__}")


class KylinDriverError(Exception):
    """A typed core failure. ``code`` matches ``kd_result``."""

    def __init__(self, code: int, message: str, operation: Optional[str] = None):
        self.code = code
        self.name = ERROR_NAMES.get(code, f"KD_UNKNOWN_{code}")
        self.message = message
        self.operation = operation
        where = f" during {operation}" if operation else ""
        super().__init__(f"{self.name}{where}: {message}")


_library: Optional[ctypes.CDLL] = None


def _lib() -> ctypes.CDLL:
    global _library
    if _library is None:
        _library = _ffi.load_library()
    return _library


def error_message(code: int) -> str:
    """Return the static core message for a ``kd_result`` code."""
    return _text(_lib().kd_error_message(code))


def version() -> int:
    """Packed core version (``0x00MMmmpp``)."""
    return int(_lib().kd_version())


class Client:
    """One local-first storage client. Use as a context manager."""

    def __init__(
        self,
        data_dir: str,
        *,
        interval_ms: int = 60_000,
        on_reconnect: bool = True,
        metered_ok: bool = True,
        log_level: int = 2,
    ) -> None:
        self._lib = _lib()
        self._handle = ctypes.c_void_p()
        self._providers: list[Provider] = []
        self._status_cb: Optional[KdStatusCallback] = None
        self._closed = False

        data = str(data_dir).encode("utf-8")
        config = KdClientConfig(
            data_dir=data,
            interval_ms=interval_ms,
            on_reconnect=on_reconnect,
            metered_ok=metered_ok,
            log_level=log_level,
            logger=None,
            kv_user=None,
            kv_get=None,
            kv_set=None,
            kv_del=None,
            kv_list=None,
        )
        self._check(
            self._lib.kd_client_new(byref(config), byref(self._handle)),
            "client_new",
        )

    # -- lifecycle ---------------------------------------------------------

    def close(self) -> None:
        if self._closed:
            return
        first_error: Optional[Exception] = None
        for provider in list(self._providers):
            try:
                provider.close()
            except Exception as err:  # keep freeing the client
                first_error = first_error or err
        self._providers.clear()
        if self._handle:
            self._lib.kd_client_free(self._handle)
            self._handle = ctypes.c_void_p()
        self._closed = True
        if first_error is not None:
            raise first_error

    def __enter__(self) -> "Client":
        return self

    def __exit__(self, *exc_info: object) -> None:
        self.close()

    def __del__(self) -> None:  # pragma: no cover - best effort
        try:
            self.close()
        except Exception:
            pass

    def _check(self, code: int, operation: str) -> None:
        if code != KD_OK:
            raise KylinDriverError(code, error_message(code), operation)

    @property
    def handle(self) -> ctypes.c_void_p:
        if self._closed or not self._handle:
            raise RuntimeError("client is closed")
        return self._handle

    # -- provider chooser --------------------------------------------------

    def providers(self) -> list[dict[str, Any]]:
        """Return the compiled-in provider rows for the chooser."""
        count = c_uint32()
        self._check(
            self._lib.kd_provider_count(self.handle, byref(count)),
            "provider_count",
        )
        rows: list[dict[str, Any]] = []
        for index in range(count.value):
            info = KdProviderInfo()
            self._check(
                self._lib.kd_provider_info_get(self.handle, index, byref(info)),
                "provider_info",
            )
            rows.append(
                {
                    "kind": _text(info.kind),
                    "label": _text(info.label),
                    "display_name": _text(info.display_name),
                    "available": bool(info.available),
                }
            )
        return rows

    def probe(self, kind: str) -> dict[str, Any]:
        result = KdProbeResult()
        self._check(
            self._lib.kd_provider_probe(self.handle, kind.encode("utf-8"), byref(result)),
            "provider_probe",
        )
        return {"available": bool(result.available), "detail": _text(result.detail)}

    # -- connect -----------------------------------------------------------

    def connect(
        self,
        kind: str,
        *,
        label: Optional[str] = None,
        endpoint: Optional[str] = None,
        username: Optional[str] = None,
        password: Optional[str] = None,
    ) -> "Provider":
        request = KdConnectRequest(
            kind=kind.encode("utf-8"),
            label=label.encode("utf-8") if label else None,
            endpoint=endpoint.encode("utf-8") if endpoint else None,
            username=username.encode("utf-8") if username else None,
            password=password.encode("utf-8") if password else None,
        )
        handle = ctypes.c_void_p()
        self._check(
            self._lib.kd_provider_connect(self.handle, byref(request), byref(handle)),
            "provider_connect",
        )
        provider = Provider(self, handle)
        self._providers.append(provider)
        return provider

    def oauth_start(self, kind: str) -> str:
        """Build the PKCE authorize URL for an OAuth provider."""
        needed = c_uint32()
        code = self._lib.kd_provider_oauth_start(
            self.handle, kind.encode("utf-8"), None, 0, byref(needed)
        )
        if code != KD_E_BUFFER_TOO_SMALL:
            self._check(code, "oauth_start")
        buffer = create_string_buffer(needed.value)
        self._check(
            self._lib.kd_provider_oauth_start(
                self.handle, kind.encode("utf-8"), buffer, needed.value, byref(needed)
            ),
            "oauth_start",
        )
        return buffer.raw[: needed.value].decode("utf-8", "replace")

    def oauth_complete(self, redirect_url: str) -> None:
        self._check(
            self._lib.kd_provider_oauth_complete(
                self.handle, redirect_url.encode("utf-8")
            ),
            "oauth_complete",
        )

    # -- queue / status ----------------------------------------------------

    def queue_stats(self) -> tuple[int, Optional[int]]:
        pending = c_uint32()
        oldest = c_uint64()
        self._check(
            self._lib.kd_queue_stats(self.handle, byref(pending), byref(oldest)),
            "queue_stats",
        )
        return pending.value, (oldest.value if pending.value else None)

    def on_status(self, callback: Callable[[dict[str, Any]], None]) -> None:
        """Subscribe to status events. The callback may run on a worker thread."""

        def trampoline(_user: Any, event_ptr: Any) -> None:
            try:
                event = event_ptr.contents
                callback(
                    {
                        "kind": event.kind,
                        "state": STATUS_NAMES.get(event.kind, f"unknown_{event.kind}"),
                        "provider_id": _text(event.provider_id),
                        "pending": int(event.pending),
                        "total": int(event.total),
                        "error_code": int(event.error_code),
                        "message": _text(event.message),
                    }
                )
            except Exception:
                # A host callback must never unwind through the C ABI.
                pass

        self._status_cb = KdStatusCallback(trampoline)
        self._check(
            self._lib.kd_status_subscribe(self.handle, self._status_cb, None),
            "status_subscribe",
        )

    def off_status(self) -> None:
        self._check(self._lib.kd_status_unsubscribe(self.handle), "status_unsubscribe")
        self._status_cb = None


class Provider:
    """A connected provider handle. Use as a context manager."""

    def __init__(self, client: Client, handle: ctypes.c_void_p) -> None:
        self._client = client
        self._handle = handle
        self._closed = False

    def close(self) -> None:
        """Release the handle without deleting the provider or its credentials."""
        if self._closed:
            return
        self._client._lib.kd_provider_free(self._handle)
        self._handle = ctypes.c_void_p()
        self._closed = True

    def remove(self) -> None:
        """Delete this provider's configuration and stored credentials."""
        if self._closed:
            raise RuntimeError("provider is closed")
        # kd_provider_disconnect frees the native handle on success *and* on
        # failure, so drop our pointer before checking the result: otherwise a
        # raise leaves a dangling handle for later calls and for close().
        client_handle = self._client.handle  # raises before anything mutates
        handle = self._handle
        self._handle = ctypes.c_void_p()
        self._closed = True
        self._client._check(
            self._client._lib.kd_provider_disconnect(client_handle, handle),
            "provider_disconnect",
        )

    def __enter__(self) -> "Provider":
        return self

    def __exit__(self, *exc_info: object) -> None:
        self.close()

    def __del__(self) -> None:  # pragma: no cover - best effort
        try:
            self.close()
        except Exception:
            pass

    def _check(self, code: int, operation: str) -> None:
        self._client._check(code, operation)

    @property
    def _ptr(self) -> ctypes.c_void_p:
        if self._closed:
            raise RuntimeError("provider is closed")
        return self._handle

    def put(self, path: str, data: Any) -> None:
        """Write bytes locally; the sync worker uploads them."""
        payload = _as_bytes(data)
        buffer = (c_uint8 * len(payload)).from_buffer_copy(payload) if payload else None
        self._check(
            self._client._lib.kd_put(
                self._client.handle,
                self._ptr,
                path.encode("utf-8"),
                buffer,
                len(payload),
            ),
            "put",
        )

    def get(self, path: str) -> bytes:
        """Read bytes locally, downloading from the provider on a cache miss."""
        needed = c_uint64()
        code = self._client._lib.kd_get(
            self._client.handle, self._ptr, path.encode("utf-8"), None, 0, byref(needed)
        )
        if code != KD_E_BUFFER_TOO_SMALL:
            self._check(code, "get")
        buffer = (c_uint8 * needed.value)()
        self._check(
            self._client._lib.kd_get(
                self._client.handle,
                self._ptr,
                path.encode("utf-8"),
                buffer,
                needed.value,
                byref(needed),
            ),
            "get",
        )
        return bytes(buffer[: needed.value])

    def list(self, prefix: str = "") -> dict[str, Any]:
        """Return the core listing JSON as a dict (``items`` / ``next``)."""
        page = KdListPage()
        needed = c_uint32()
        code = self._client._lib.kd_list(
            self._client.handle,
            self._ptr,
            prefix.encode("utf-8"),
            byref(page),
            None,
            0,
            byref(needed),
        )
        if code != KD_E_BUFFER_TOO_SMALL:
            self._check(code, "list")
        buffer = create_string_buffer(needed.value)
        self._check(
            self._client._lib.kd_list(
                self._client.handle,
                self._ptr,
                prefix.encode("utf-8"),
                byref(page),
                buffer,
                needed.value,
                byref(needed),
            ),
            "list",
        )
        return json.loads(buffer.raw[: needed.value].decode("utf-8"))

    def delete(self, path: str) -> None:
        self._check(
            self._client._lib.kd_delete(
                self._client.handle, self._ptr, path.encode("utf-8")
            ),
            "delete",
        )

    def sync(self, *, restore_probe: bool = False) -> None:
        """Request a sync pass now (also runs on the periodic schedule)."""
        options = KdSyncOptions(restore_probe=restore_probe)
        self._check(
            self._client._lib.kd_sync(
                self._client.handle, self._ptr, byref(options)
            ),
            "sync",
        )

    def vault_enable(self, passphrase: str) -> None:
        self._check(
            self._client._lib.kd_vault_enable(
                self._client.handle, self._ptr, passphrase.encode("utf-8")
            ),
            "vault_enable",
        )

    def vault_disable(self, passphrase: str) -> None:
        self._check(
            self._client._lib.kd_vault_disable(
                self._client.handle, self._ptr, passphrase.encode("utf-8")
            ),
            "vault_disable",
        )

    def vault_status(self) -> bool:
        enabled = c_bool()
        self._check(
            self._client._lib.kd_vault_status(
                self._client.handle, self._ptr, byref(enabled)
            ),
            "vault_status",
        )
        return bool(enabled.value)
