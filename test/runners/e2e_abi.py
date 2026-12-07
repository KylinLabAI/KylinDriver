"""Explicit-handle raw C-ABI adapter for the cross-language E2E corpus.

`abi.py` is the golden-corpus adapter for the five storage ops and keeps
auto-connecting in its constructor, which the shared case list relies on. The
E2E corpus needs the rest of the ABI (chooser, probe, lifecycle, queue, vault,
status) and must be able to observe failures instead of raising, so it gets its
own low-level adapter here. Both live in `test/runners` and both drive the
**packaged** artifact — never a build-tree binary.

Every method returns the raw `kd_result` code. Nothing is translated into a
language-binding error type: the report compares the code names across
languages, so the code itself is the evidence.
"""

from __future__ import annotations

import ctypes
from pathlib import Path

import env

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

# The 24 core symbols every platform exports (RG-01). XE-01 resolves these.
CORE_SYMBOLS = (
    "kd_client_new",
    "kd_client_free",
    "kd_provider_count",
    "kd_provider_info_get",
    "kd_provider_probe",
    "kd_provider_connect",
    "kd_provider_disconnect",
    "kd_provider_free",
    "kd_provider_oauth_start",
    "kd_provider_oauth_complete",
    "kd_put",
    "kd_get",
    "kd_list",
    "kd_delete",
    "kd_sync",
    "kd_queue_stats",
    "kd_vault_enable",
    "kd_vault_disable",
    "kd_vault_status",
    "kd_status_subscribe",
    "kd_status_unsubscribe",
    "kd_status_last",
    "kd_error_message",
    "kd_version",
)

# The Apple CloudKit bridge only exists in an `icloud-bridge` build. RG-01
# pins both sets; XE-01 only requires the 24 core symbols.
APPLE_SYMBOLS = ("kd_icloud_call", "kd_icloud_free")
SYMBOLS = CORE_SYMBOLS + APPLE_SYMBOLS


class LibraryMissing(RuntimeError):
    """The packaged artifact is absent or unloadable — a setup failure, not a case failure."""


def load_library(library: str | Path | None = None) -> ctypes.CDLL:
    """Load the bundled module, or a caller-supplied explicit path.

    An explicit path is exclusive and never falls back; this is what lets XE-20
    prove a wrong path fails closed without a module-location environment variable.
    """
    path = Path(library) if library is not None else env.packaged_library()
    if not path.is_file():
        raise LibraryMissing(f"packaged library not found at {path}")
    try:
        return ctypes.CDLL(str(path))
    except OSError as exc:  # pragma: no cover - depends on the host loader
        raise LibraryMissing(f"cannot load {path}: {exc}") from exc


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


class KdListPage(ctypes.Structure):
    _fields_ = [
        ("next", ctypes.c_char * 64),
        ("total", ctypes.c_uint32),
    ]


class KdSyncOptions(ctypes.Structure):
    _fields_ = [("restore_probe", ctypes.c_bool)]


class KdStatusEvent(ctypes.Structure):
    _fields_ = [
        ("kind", ctypes.c_int32),
        ("provider_id", ctypes.c_char * 64),
        ("pending", ctypes.c_uint32),
        ("total", ctypes.c_uint32),
        ("error_code", ctypes.c_int32),
        ("message", ctypes.c_char * 256),
    ]


STATUS_KINDS = {0: "idle", 1: "syncing", 2: "progress", 3: "error", 4: "auth_required"}

KD_STATUS_CB = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.POINTER(KdStatusEvent))


def error_name(code: int) -> str:
    return ERROR_NAMES.get(int(code), f"KD_UNKNOWN_{int(code)}")


class KdClientHandle:
    """A client handle plus the status subscription's callback reference."""

    def __init__(self, abi: "Abi", handle: ctypes.c_void_p) -> None:
        self.abi = abi
        self.handle = handle
        self.events: list[KdStatusEvent] = []
        self._callback = None

    def subscribe(self) -> int:
        def _on_event(_user, event_ptr) -> None:
            # The pointer is only valid inside the callback: copy it now.
            raw = ctypes.string_at(event_ptr, ctypes.sizeof(KdStatusEvent))
            self.events.append(KdStatusEvent.from_buffer_copy(raw))

        self._callback = KD_STATUS_CB(_on_event)
        return self.abi.status_subscribe(self, self._callback)

    def close(self) -> None:
        self.abi.client_free(self)


class Abi:
    """Low-level adapter over the packaged library; one instance per library."""

    def __init__(self, library: str | Path | None = None) -> None:
        self.lib = load_library(library)
        self._declare()

    # -- declarations -------------------------------------------------------

    def _declare(self) -> None:
        lib = self.lib
        lib.kd_version.argtypes = []
        lib.kd_version.restype = ctypes.c_uint32
        lib.kd_error_message.argtypes = [ctypes.c_int32]
        lib.kd_error_message.restype = ctypes.c_char_p

        lib.kd_client_new.argtypes = [
            ctypes.POINTER(KdClientConfig),
            ctypes.POINTER(ctypes.c_void_p),
        ]
        lib.kd_client_new.restype = ctypes.c_int32
        lib.kd_client_free.argtypes = [ctypes.c_void_p]
        lib.kd_client_free.restype = None

        lib.kd_provider_count.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint32)]
        lib.kd_provider_count.restype = ctypes.c_int32
        lib.kd_provider_info_get.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.POINTER(KdProviderInfo),
        ]
        lib.kd_provider_info_get.restype = ctypes.c_int32
        lib.kd_provider_probe.argtypes = [
            ctypes.c_void_p,
            ctypes.c_char_p,
            ctypes.POINTER(KdProbeResult),
        ]
        lib.kd_provider_probe.restype = ctypes.c_int32
        lib.kd_provider_connect.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(KdConnectRequest),
            ctypes.POINTER(ctypes.c_void_p),
        ]
        lib.kd_provider_connect.restype = ctypes.c_int32
        lib.kd_provider_disconnect.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
        lib.kd_provider_disconnect.restype = ctypes.c_int32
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

        lib.kd_sync.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.POINTER(KdSyncOptions),
        ]
        lib.kd_sync.restype = ctypes.c_int32
        lib.kd_queue_stats.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.POINTER(ctypes.c_uint64),
        ]
        lib.kd_queue_stats.restype = ctypes.c_int32

        lib.kd_vault_enable.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p]
        lib.kd_vault_enable.restype = ctypes.c_int32
        lib.kd_vault_disable.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p]
        lib.kd_vault_disable.restype = ctypes.c_int32
        lib.kd_vault_status.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_bool),
        ]
        lib.kd_vault_status.restype = ctypes.c_int32

        lib.kd_status_subscribe.argtypes = [ctypes.c_void_p, KD_STATUS_CB, ctypes.c_void_p]
        lib.kd_status_subscribe.restype = ctypes.c_int32
        lib.kd_status_unsubscribe.argtypes = [ctypes.c_void_p]
        lib.kd_status_unsubscribe.restype = ctypes.c_int32
        lib.kd_status_last.argtypes = [ctypes.c_void_p, ctypes.POINTER(KdStatusEvent)]
        lib.kd_status_last.restype = ctypes.c_int32

    # -- identity -----------------------------------------------------------

    def version(self) -> int:
        return int(self.lib.kd_version())

    def error_message(self, code: int) -> str | None:
        raw = self.lib.kd_error_message(int(code))
        return None if raw is None else raw.decode("utf-8", "replace")

    # -- lifecycle ----------------------------------------------------------

    def new_client(self, data_dir: str | Path) -> tuple[int, KdClientHandle]:
        raw = ctypes.c_void_p()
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
        code = int(self.lib.kd_client_new(ctypes.byref(config), ctypes.byref(raw)))
        return code, KdClientHandle(self, raw)

    def client_free(self, client: KdClientHandle) -> None:
        if client.handle:
            self.lib.kd_client_free(client.handle)
            client.handle = ctypes.c_void_p()

    def free_null_client(self) -> None:
        self.lib.kd_client_free(None)

    def new_client_null_config(self) -> int:
        raw = ctypes.c_void_p()
        return int(self.lib.kd_client_new(None, ctypes.byref(raw)))

    # -- provider registry --------------------------------------------------

    def provider_count(self, client: KdClientHandle) -> tuple[int, int]:
        out = ctypes.c_uint32()
        code = int(self.lib.kd_provider_count(client.handle, ctypes.byref(out)))
        return code, int(out.value)

    def provider_info(self, client: KdClientHandle, index: int) -> tuple[int, KdProviderInfo]:
        info = KdProviderInfo()
        code = int(self.lib.kd_provider_info_get(client.handle, index, ctypes.byref(info)))
        return code, info

    def probe(self, client: KdClientHandle, kind: str) -> tuple[int, KdProbeResult]:
        out = KdProbeResult()
        code = int(
            self.lib.kd_provider_probe(client.handle, kind.encode("utf-8"), ctypes.byref(out))
        )
        return code, out

    def connect(
        self,
        client: KdClientHandle,
        kind: str,
        endpoint: str,
        username: str = "",
        password: str = "",
        label: str = "E2E Provider",
    ) -> tuple[int, ctypes.c_void_p]:
        raw = ctypes.c_void_p()
        request = KdConnectRequest(
            kind=kind.encode("utf-8"),
            label=label.encode("utf-8"),
            endpoint=endpoint.encode("utf-8"),
            username=username.encode("utf-8"),
            password=password.encode("utf-8"),
        )
        code = int(
            self.lib.kd_provider_connect(
                client.handle, ctypes.byref(request), ctypes.byref(raw)
            )
        )
        return code, raw

    def disconnect(self, client: KdClientHandle, provider: ctypes.c_void_p) -> int:
        return int(self.lib.kd_provider_disconnect(client.handle, provider))

    def free_provider(self, provider: ctypes.c_void_p) -> None:
        self.lib.kd_provider_free(provider)

    # -- storage ------------------------------------------------------------

    def put(self, client: KdClientHandle, provider, path: str, data: bytes) -> int:
        return int(
            self.lib.kd_put(
                client.handle,
                provider,
                path.encode("utf-8"),
                data,
                len(data),
            )
        )

    def put_raw(self, client_handle, provider, path: str | None, data: bytes | None) -> int:
        """XD-12 uses this to feed null handles/paths without a Python wrapper in the way."""
        return int(
            self.lib.kd_put(
                client_handle,
                provider,
                None if path is None else path.encode("utf-8"),
                data,
                0 if data is None else len(data),
            )
        )

    def get_null_out(self, client: KdClientHandle, provider, path: str) -> tuple[int, int]:
        """Ask for bytes with a null buffer but a non-zero capacity."""
        needed = ctypes.c_uint64(0)
        code = int(
            self.lib.kd_get(
                client.handle,
                provider,
                path.encode("utf-8"),
                None,
                64,
                ctypes.byref(needed),
            )
        )
        return code, int(needed.value)

    def get(
        self, client: KdClientHandle, provider, path: str, cap: int | None = None
    ) -> tuple[int, bytes, int]:
        needed = ctypes.c_uint64(0)
        encoded = path.encode("utf-8")
        if cap is None:
            code = int(
                self.lib.kd_get(
                    client.handle, provider, encoded, None, 0, ctypes.byref(needed)
                )
            )
            if code != KD_E_BUFFER_TOO_SMALL:
                return code, b"", int(needed.value)
            cap = int(needed.value)
        if cap == 0:
            return int(
                self.lib.kd_get(
                    client.handle, provider, encoded, None, 0, ctypes.byref(needed)
                )
            ), b"", int(needed.value)
        buffer = ctypes.create_string_buffer(cap)
        code = int(
            self.lib.kd_get(
                client.handle, provider, encoded, buffer, cap, ctypes.byref(needed)
            )
        )
        if code != KD_OK:
            return code, b"", int(needed.value)
        return code, buffer.raw[: int(needed.value)], int(needed.value)

    def list(
        self, client: KdClientHandle, provider, prefix: str
    ) -> tuple[int, list[str], str]:
        import json as _json

        needed = ctypes.c_uint32(0)
        encoded = prefix.encode("utf-8")
        code = int(
            self.lib.kd_list(
                client.handle, provider, encoded, None, None, 0, ctypes.byref(needed)
            )
        )
        if code != KD_E_BUFFER_TOO_SMALL:
            return code, [], ""
        buffer = ctypes.create_string_buffer(int(needed.value))
        page = KdListPage()
        code = int(
            self.lib.kd_list(
                client.handle,
                provider,
                encoded,
                ctypes.byref(page),
                buffer,
                int(needed.value),
                ctypes.byref(needed),
            )
        )
        if code != KD_OK:
            return code, [], ""
        payload = _json.loads(buffer.raw[: int(needed.value)].decode("utf-8"))
        return code, [item["path"] for item in payload["items"]], page.next.decode(
            "utf-8", "replace"
        )

    def delete(self, client: KdClientHandle, provider, path: str) -> int:
        return int(
            self.lib.kd_delete(client.handle, provider, path.encode("utf-8"))
        )

    def sync(self, client: KdClientHandle, provider, restore_probe: bool = False) -> int:
        options = KdSyncOptions(restore_probe=restore_probe)
        return int(self.lib.kd_sync(client.handle, provider, ctypes.byref(options)))

    def queue_stats(self, client: KdClientHandle) -> tuple[int, int, int]:
        pending = ctypes.c_uint32(0)
        oldest = ctypes.c_uint64(0)
        code = int(
            self.lib.kd_queue_stats(client.handle, ctypes.byref(pending), ctypes.byref(oldest))
        )
        return code, int(pending.value), int(oldest.value)

    # -- vault --------------------------------------------------------------

    def vault_enable(self, client: KdClientHandle, provider, passphrase: str) -> int:
        return int(
            self.lib.kd_vault_enable(
                client.handle, provider, passphrase.encode("utf-8")
            )
        )

    def vault_disable(self, client: KdClientHandle, provider, passphrase: str) -> int:
        return int(
            self.lib.kd_vault_disable(
                client.handle, provider, passphrase.encode("utf-8")
            )
        )

    def vault_status(self, client: KdClientHandle, provider) -> tuple[int, bool]:
        out = ctypes.c_bool(False)
        code = int(
            self.lib.kd_vault_status(
                client.handle, provider, ctypes.byref(out)
            )
        )
        return code, bool(out.value)

    # -- status -------------------------------------------------------------

    def status_subscribe(self, client: KdClientHandle, callback) -> int:
        return int(self.lib.kd_status_subscribe(client.handle, callback, None))

    def status_unsubscribe(self, client: KdClientHandle) -> int:
        return int(self.lib.kd_status_unsubscribe(client.handle))

    def status_last(self, client: KdClientHandle) -> tuple[int, KdStatusEvent | None]:
        out = KdStatusEvent()
        code = int(self.lib.kd_status_last(client.handle, ctypes.byref(out)))
        if code != KD_OK:
            return code, None
        return code, out
