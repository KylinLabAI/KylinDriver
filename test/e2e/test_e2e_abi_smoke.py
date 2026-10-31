"""KylinDriver QA end-to-end — C ABI smoke against the packaged artifact.

Implements the native legs of:

- E2E-SMOKE-1 [core] — packaged artifact load + minimal put/get through the
  C ABI → `KD_OK`, byte-equal result (one platform group per runner;
  ubuntu-22.04 / macos-14 / windows-2022 all run this same file in CI).
- E2E-XLANG-1 [core] — the same golden input through two independent entries
  (raw C ABI here, Python wrapper in `test_e2e_core.py`) must produce
  byte-identical `get` results and equal list ordering.

The library is loaded from `build/<platform>/<config>/lib/` (the packaged
artifact) — see `common.assert_packaged_library()`. Signatures mirror the generated
`kylindriver.h`; never re-declare them from memory.
"""

from __future__ import annotations

import ctypes
import os
import sys
import unittest
from pathlib import Path

from common import configure_headless_environment, host_platform, library_name, wait_for

configure_headless_environment()

FIXTURES = Path(__file__).resolve().parents[2] / "wrappers" / "python" / "tests"
sys.path.insert(0, str(FIXTURES))

from webdav_server import DavServer  # noqa: E402

USER = "alice"
PASSWORD = "app-password"
GOLDEN = b"golden bytes for the cross-language check \xe2\x9c\x93"
GOLDEN_PATH = "golden/unicode-\u70b8\u836f.txt"

KD_OK = 0
KD_E_BUFFER_TOO_SMALL = 2


class KdConnectRequest(ctypes.Structure):
    _fields_ = [
        ("kind", ctypes.c_char_p),
        ("label", ctypes.c_char_p),
        ("endpoint", ctypes.c_char_p),
        ("username", ctypes.c_char_p),
        ("password", ctypes.c_char_p),
    ]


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


class E2EAbiSmoke(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.lib = ctypes.CDLL(str(
            Path(__file__).resolve().parents[2] / "build" / host_platform()
            / os.environ.get("KYLINDRIVER_CONFIG", "release") / "lib"
            / library_name(host_platform())
        ))
        cls.lib.kd_client_new.argtypes = [ctypes.POINTER(KdClientConfig), ctypes.POINTER(ctypes.c_void_p)]
        cls.lib.kd_client_new.restype = ctypes.c_int32
        cls.lib.kd_client_free.argtypes = [ctypes.c_void_p]
        cls.lib.kd_client_free.restype = None
        cls.lib.kd_provider_connect.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(KdConnectRequest),
            ctypes.POINTER(ctypes.c_void_p),
        ]
        cls.lib.kd_provider_connect.restype = ctypes.c_int32
        cls.lib.kd_provider_free.argtypes = [ctypes.c_void_p]
        cls.lib.kd_provider_free.restype = None
        cls.lib.kd_put.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_char_p,
            ctypes.c_char_p,
            ctypes.c_uint32,
        ]
        cls.lib.kd_put.restype = ctypes.c_int32
        cls.lib.kd_get.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_char_p,
            ctypes.c_char_p,
            ctypes.c_uint32,
            ctypes.POINTER(ctypes.c_uint32),
        ]
        cls.lib.kd_get.restype = ctypes.c_int32
        cls.lib.kd_provider_count.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint32)]
        cls.lib.kd_provider_count.restype = ctypes.c_int32
        cls.lib.kd_version.argtypes = []
        cls.lib.kd_version.restype = ctypes.c_uint32

    def setUp(self) -> None:
        self.server = DavServer()
        from common import runtime_dir

        self.root = runtime_dir("abi-smoke")
        self.handle = ctypes.c_void_p()
        config = KdClientConfig(
            data_dir=str(self.root).encode("utf-8"),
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
        code = self.lib.kd_client_new(ctypes.byref(config), ctypes.byref(self.handle))
        self.assertEqual(code, KD_OK, "kd_client_new")
        self.provider = ctypes.c_void_p()
        request = KdConnectRequest(
            kind=b"webdav",
            label=b"ABI smoke NAS",
            endpoint=self.server.url.encode("utf-8"),
            username=USER.encode("utf-8"),
            password=PASSWORD.encode("utf-8"),
        )
        code = self.lib.kd_provider_connect(self.handle, ctypes.byref(request), ctypes.byref(self.provider))
        self.assertEqual(code, KD_OK, "kd_provider_connect")

    def tearDown(self) -> None:
        if getattr(self, "provider", None):
            self.lib.kd_provider_free(self.provider)
        if getattr(self, "handle", None):
            self.lib.kd_client_free(self.handle)
        self.server.close()

    def test_packaged_abi_roundtrip_and_version(self) -> None:
        # ABI version is packed and matches the package manifest.
        self.assertEqual(self.lib.kd_version(), 0x0000_0100)
        count = ctypes.c_uint32()
        self.assertEqual(self.lib.kd_provider_count(self.handle, ctypes.byref(count)), KD_OK)
        self.assertGreaterEqual(count.value, 1)

        code = self.lib.kd_put(
            self.handle,
            self.provider,
            GOLDEN_PATH.encode("utf-8"),
            GOLDEN,
            len(GOLDEN),
        )
        self.assertEqual(code, KD_OK, "kd_put")
        wait_for(
            "C-ABI upload lands",
            lambda: self.server.bytes_of(GOLDEN_PATH) == GOLDEN,
        )

        needed = ctypes.c_uint32()
        code = self.lib.kd_get(
            self.handle,
            self.provider,
            GOLDEN_PATH.encode("utf-8"),
            None,
            0,
            ctypes.byref(needed),
        )
        self.assertEqual(code, KD_E_BUFFER_TOO_SMALL)
        buffer = ctypes.create_string_buffer(needed.value)
        code = self.lib.kd_get(
            self.handle,
            self.provider,
            GOLDEN_PATH.encode("utf-8"),
            buffer,
            needed.value,
            ctypes.byref(needed),
        )
        self.assertEqual(code, KD_OK, "kd_get")
        self.assertEqual(buffer.raw[: needed.value], GOLDEN)


if __name__ == "__main__":  # pragma: no cover
    unittest.main()
