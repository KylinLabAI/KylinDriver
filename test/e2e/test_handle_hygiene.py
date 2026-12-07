"""RG-05 handle hygiene: 1,000 create/connect/free cycles must not leak.

Runs only when `KYLINDRIVER_RG05=1`, so the normal `scripts/build.py test`
suite stays fast. The CI `rg05-asan` job sets the flag, builds the core with
`-Zsanitizer=address`, preloads libasan and runs this file: a leak or a
use-after-free aborts the process, and the RSS ceiling catches growth that ASAN
is not asked to instrument (allocator arenas, thread stacks).

The library is the app-owned packaged slice resolved from the module contract,
never a repo build tree. Connection uses an unreachable loopback endpoint: `kd_provider_connect`
stores configuration without dialling, so the cycle stays offline.
"""

from __future__ import annotations

import ctypes
import os
import sys
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
for extra in (REPO / "scripts", Path(__file__).resolve().parent):
    if str(extra) not in sys.path:
        sys.path.insert(0, str(extra))

import module_contract  # noqa: E402
from fixtures import OutageThenProvider  # noqa: E402

CYCLES = int(os.environ.get("KYLINDRIVER_RG05_CYCLES", "1000"))
RSS_CEILING_BYTES = 32 * 1024 * 1024
KD_OK = 0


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


def resolve_library() -> Path:
    slug = os.environ.get("KYLINDRIVER_PLATFORM", module_contract.host_platform_slug())
    config = os.environ.get("KYLINDRIVER_CONFIG", "release") or "release"
    return module_contract.resolve_library(root=REPO, platform_slug=slug, config=config)


def declare(lib: ctypes.CDLL) -> None:
    lib.kd_client_new.argtypes = [ctypes.POINTER(KdClientConfig), ctypes.POINTER(ctypes.c_void_p)]
    lib.kd_client_new.restype = ctypes.c_int32
    lib.kd_client_free.argtypes = [ctypes.c_void_p]
    lib.kd_client_free.restype = None
    lib.kd_provider_connect.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(KdConnectRequest),
        ctypes.POINTER(ctypes.c_void_p),
    ]
    lib.kd_provider_connect.restype = ctypes.c_int32
    lib.kd_provider_disconnect.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
    lib.kd_provider_disconnect.restype = ctypes.c_int32


def rss_bytes() -> int:
    statm = Path("/proc/self/statm")
    if not statm.exists():
        return 0
    return int(statm.read_text().split()[1]) * os.sysconf("SC_PAGE_SIZE")


@unittest.skipUnless(os.environ.get("KYLINDRIVER_RG05") == "1",
                     "RG-05 is a dedicated CI lane (KYLINDRIVER_RG05=1)")
class HandleHygieneTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        # A live loopback DAV endpoint keeps each connect a real success instead
        # of a refused dial with transport backoff.
        cls.provider = OutageThenProvider()
        cls.endpoint = cls.provider.url.encode("utf-8")

    @classmethod
    def tearDownClass(cls) -> None:
        cls.provider.close()

    def test_thousand_cycles_do_not_grow(self) -> None:
        library = resolve_library()
        self.assertTrue(library.is_file(), f"missing library {library}")
        lib = ctypes.CDLL(str(library))
        declare(lib)

        data_dir = Path(os.environ.get("TMPDIR", os.environ.get("TEMP", "/tmp")))
        data_dir = data_dir / "KylinDriver" / "rg05"
        data_dir.mkdir(parents=True, exist_ok=True)
        config = KdClientConfig(
            data_dir=str(data_dir).encode("utf-8"),
            interval_ms=0,
            on_reconnect=True,
            metered_ok=True,
            log_level=1,
            logger=None,
            kv_user=None,
            kv_get=None,
            kv_set=None,
            kv_del=None,
            kv_list=None,
        )
        request = KdConnectRequest(
            kind=b"webdav",
            label=b"rg05",
            endpoint=self.endpoint,
            username=b"alice",
            password=b"app-password",
        )

        for cycle in range(min(50, CYCLES // 10 or 1)):
            self._cycle(lib, config, request, cycle)
        baseline = rss_bytes()

        for cycle in range(CYCLES):
            self._cycle(lib, config, request, cycle)

        growth = rss_bytes() - baseline
        self.assertLess(
            growth, RSS_CEILING_BYTES,
            f"RSS grew {growth} bytes over {CYCLES} cycles (ceiling {RSS_CEILING_BYTES})",
        )

    def _cycle(self, lib, config, request, cycle: int) -> None:
        client = ctypes.c_void_p()
        self.assertEqual(lib.kd_client_new(ctypes.byref(config), ctypes.byref(client)), KD_OK,
                         f"kd_client_new failed at cycle {cycle}")
        provider = ctypes.c_void_p()
        code = lib.kd_provider_connect(client, ctypes.byref(request), ctypes.byref(provider))
        self.assertEqual(code, KD_OK, f"kd_provider_connect returned {code} at cycle {cycle}")
        if provider.value:
            self.assertEqual(lib.kd_provider_disconnect(client, provider), KD_OK,
                             f"kd_provider_disconnect failed at cycle {cycle}")
        lib.kd_client_free(client)


if __name__ == "__main__":
    unittest.main()
