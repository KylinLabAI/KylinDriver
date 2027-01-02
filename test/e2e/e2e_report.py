"""Run `XE-01` … `XE-20` through the raw C ABI and emit the frozen report.

This is the Phase 0 reference adapter from `sdk-wrapper-e2e-plan.md` §4.1/§4.2:
every later language binding and sample implements the same case ids and writes
the same report document, so `test/runners/report.py diff` can prove the
languages agree (`XL-01` … `XL-04`).

Fixture rules inherited from `test/e2e/common.py`: the packaged artifact only,
scratch space in the system temp folder, in-memory credential store.

Run it directly (after `python scripts/build.py test --lang rust`):

    python test/e2e/e2e_report.py

The build gate runs it through `python -m unittest test/e2e/test_e2e_report.py`
and writes the report under `build/reports/`.
"""

from __future__ import annotations

import argparse
import base64
import ctypes
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from uuid import uuid4

REPO = Path(__file__).resolve().parents[2]
for extra in (REPO / "scripts", REPO / "test" / "runners", REPO / "test" / "e2e"):
    if str(extra) not in sys.path:
        sys.path.insert(0, str(extra))

import case_list  # noqa: E402
import env  # noqa: E402
import e2e_abi  # noqa: E402
import module_contract  # noqa: E402
import report as report_mod  # noqa: E402
from fixtures import (  # noqa: E402
    FakeProvider,
    OutageThenProvider,
    PASSWORD,
    USER,
)

CORPUS = json.loads((REPO / "test" / "case_lists" / "core.json").read_text(encoding="utf-8"))
OP_CASES = {case["id"]: case for case in CORPUS["cases"]}
E2E_CASES = {case["id"]: case for case in CORPUS["e2e"]["cases"]}
CASE_ORDER = [case["id"] for case in CORPUS["cases"]] + [
    case["id"] for case in CORPUS["e2e"]["cases"]
]

KD_OK = e2e_abi.KD_OK
KD_E_INVALID_ARG = e2e_abi.KD_E_INVALID_ARG
KD_E_BUFFER_TOO_SMALL = e2e_abi.KD_E_BUFFER_TOO_SMALL
KD_E_NOT_FOUND = e2e_abi.KD_E_NOT_FOUND
KD_E_PROVIDER_UNAVAILABLE = e2e_abi.KD_E_PROVIDER_UNAVAILABLE
KD_E_AUTH_REQUIRED = e2e_abi.KD_E_AUTH_REQUIRED

ROOT_LISTING = next(
    case["expected_paths"] for case in CORPUS["cases"] if case["id"] == "XLANG-LIST-1"
)

PAYLOADS = {
    case_id: (
        base64.b64decode(case["payload_base64"])
        if "payload_base64" in case
        else case["payload_utf8"].encode("utf-8")
    )
    for case_id, case in OP_CASES.items()
    if case["op"] == "put" and "expect_error" not in case
}


class CaseFailure(AssertionError):
    """A corpus expectation was violated; carries the typed code when there is one."""

    def __init__(self, message: str, code: str = "") -> None:
        super().__init__(message)
        self.code = code


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def scratch(name: str) -> Path:
    base = (
        Path(tempfile.gettempdir())
        / "KylinDriver"
        / "e2e-report"
        / f"{name}-{os.getpid()}-{uuid4().hex[:8]}"
    )
    base.mkdir(parents=True, exist_ok=True)
    return base


# Reconnect contract (TODO-015/TODO-016): an explicit sync is a reconnect
# signal. It releases the provider's live and restored queue rows immediately
# (no retry-backoff wait), so the engine bound for the queue drain is one local
# flush plus connector write, asserted within two seconds on every platform.
RECONNECT_DRAIN_TIMEOUT = 2.0


def wait_for(what: str, predicate, timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.05)
    raise CaseFailure(f"timed out waiting for {what}")


def expect(code: int, wanted: int, what: str) -> None:
    if code != wanted:
        raise CaseFailure(
            f"{what}: expected {e2e_abi.error_name(wanted)}, got {e2e_abi.error_name(code)}"
        )


def sync_until(abi, client, provider, what: str, predicate, timeout: float = 30.0) -> None:
    """Request sync passes until `predicate` holds (native sync is queued to a worker)."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        expect(abi.sync(client, provider), KD_OK, f"kd_sync ({what})")
        if predicate():
            return
        time.sleep(0.2)
    raise CaseFailure(f"timed out waiting for {what}")


class Ctx:
    """One report run: the adapter plus the evidence pulled out of the cases."""

    def __init__(self, abi: e2e_abi.Abi) -> None:
        self.abi = abi
        self.hashes: dict[str, str] = {}
        self.list_order: list[str] = []
        self.error_codes: dict[str, str] = {}

    def new_client(self, name: str) -> e2e_abi.KdClientHandle:
        directory = scratch(name)
        code, client = self.abi.new_client(directory)
        expect(code, KD_OK, f"kd_client_new ({name})")
        if not client.handle:
            raise CaseFailure("kd_client_new returned a null handle")
        return client

    def connect(
        self, client: e2e_abi.KdClientHandle, url: str, password: str = PASSWORD
    ):
        code, provider = self.abi.connect(client, "webdav", url, USER, password)
        expect(code, KD_OK, "kd_provider_connect")
        if not provider:
            raise CaseFailure("kd_provider_connect returned a null handle")
        return provider


def payload(case_id: str) -> bytes:
    return PAYLOADS[case_id]


def put_and_hash(ctx: Ctx, client, provider, server, case_id: str) -> str:
    entry = OP_CASES[case_id]
    data = payload(case_id)
    expect(ctx.abi.put(client, provider, entry["path"], data), KD_OK, f"put {entry['path']}")
    wait_for(f"remote {entry['path']}", lambda: server.bytes_of(entry["path"]) == data)
    ctx.hashes[entry["path"]] = sha256(data)
    return entry["path"]


# ---------------------------------------------------------------------------
# XE-01 … XE-20
# ---------------------------------------------------------------------------


def case_xe_01(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    version = abi.version()
    wanted = meta["expect"]["abi_version"]
    if version != wanted:
        raise CaseFailure(f"kd_version is 0x{version:08x}, expected 0x{wanted:08x}")
    missing = [name for name in e2e_abi.CORE_SYMBOLS if not hasattr(abi.lib, name)]
    if missing:
        raise CaseFailure(f"exported symbols do not resolve: {missing}")

    messages: dict[str, str] = {}
    for code in range(13):
        message = abi.error_message(code)
        if not message:
            raise CaseFailure(f"kd_error_message({code}) is empty")
        messages[e2e_abi.error_name(code)] = message
    ctx.error_codes.update(messages)
    return (
        f"abi 0x{version:08x}, {len(e2e_abi.CORE_SYMBOLS)} symbols, 13 error texts",
        "KD_OK",
    )


def case_xe_02(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    directory = scratch("xe02")
    code, client = abi.new_client(directory)
    expect(code, KD_OK, "kd_client_new")
    if not client.handle or not directory.is_dir():
        raise CaseFailure("kd_client_new did not create a usable client/data dir")
    abi.client_free(client)
    abi.free_null_client()
    expect(abi.new_client_null_config(), KD_E_INVALID_ARG, "kd_client_new(null config)")
    return ("create/free ok; null config typed; null free safe", "KD_OK")


def case_xe_03(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    client = ctx.new_client("xe03")
    try:
        code, count = abi.provider_count(client)
        expect(code, KD_OK, "kd_provider_count")
        wanted = meta["expect"]["provider_count"]
        if count != wanted:
            raise CaseFailure(f"kd_provider_count is {count}, expected {wanted}")

        infos = []
        for index in range(count):
            code, info = abi.provider_info(client, index)
            expect(code, KD_OK, f"kd_provider_info_get({index})")
            if not info.kind or not info.label or not info.display_name:
                raise CaseFailure(f"provider {index} has an empty kind/label/display name")
            infos.append(
                {
                    "kind": info.kind.decode("utf-8"),
                    "available": bool(info.available),
                }
            )
        kinds = {info["kind"] for info in infos}
        for required in meta["expect"]["available"]:
            if required not in kinds:
                raise CaseFailure(f"required provider '{required}' is missing from {sorted(kinds)}")
        webdav = next(info for info in infos if info["kind"] == "webdav")
        if not webdav["available"]:
            raise CaseFailure("webdav is compiled in but reported unavailable")
        return (f"{count} providers: {sorted(kinds)}", "KD_OK")
    finally:
        abi.client_free(client)


def case_xe_04(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    client = ctx.new_client("xe04")
    try:
        code, probe = abi.probe(client, "webdav")
        expect(code, KD_OK, "kd_provider_probe('webdav')")
        if not probe.available:
            raise CaseFailure(f"webdav probe reported unavailable: {probe.detail!r}")

        code, _unknown = abi.probe(client, "not-a-provider")
        if e2e_abi.error_name(code) not in meta["expect"]["typed_errors"]:
            raise CaseFailure(
                f"unknown provider returned {e2e_abi.error_name(code)}, "
                f"expected one of {meta['expect']['typed_errors']}"
            )
        return (f"webdav available; unknown kind -> {e2e_abi.error_name(code)}", "KD_OK")
    finally:
        abi.client_free(client)


def case_xe_05(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    server = FakeProvider(verify_credentials=True)
    client = ctx.new_client("xe05")
    provider = None
    try:
        provider = ctx.connect(client, server.url, PASSWORD)
        expect(abi.disconnect(client, provider), KD_OK, "kd_provider_disconnect")
        provider = None

        code, _ = abi.connect(client, "webdav", server.url, USER, "wrong-password")
        if e2e_abi.error_name(code) != meta["expect"]["error"]:
            raise CaseFailure(
                f"wrong credentials returned {e2e_abi.error_name(code)}, "
                f"expected {meta['expect']['error']}"
            )
        if server.bytes_of("notes/hello.txt") is not None:
            raise CaseFailure("wrong credentials still wrote to the provider")

        provider = ctx.connect(client, server.url, PASSWORD)
        return (
            "verified connect/disconnect ok; wrong password typed; nothing persisted",
            "KD_OK",
        )
    finally:
        if provider:
            abi.free_provider(provider)
        abi.client_free(client)
        server.close()


def _storage_case(ctx: Ctx, put_ref: str, sha_ref: str) -> tuple[str, str]:
    abi = ctx.abi
    server = FakeProvider()
    client = ctx.new_client(f"storage-{put_ref.lower()}")
    provider = None
    try:
        provider = ctx.connect(client, server.url)
        entry = OP_CASES[sha_ref]
        path = put_and_hash(ctx, client, provider, server, put_ref)
        code, data, needed = abi.get(client, provider, path)
        expect(code, KD_OK, f"get {path}")
        if data != payload(put_ref):
            raise CaseFailure(f"roundtrip bytes differ for {path}")
        if needed != OP_CASES[put_ref]["size"]:
            raise CaseFailure(f"get reported {needed} bytes, expected {OP_CASES[put_ref]['size']}")
        if sha256(data) != entry["sha256"]:
            raise CaseFailure(f"sha256 mismatch for {path}")
        if server.bytes_of(path) != payload(put_ref):
            raise CaseFailure(f"provider did not store {path} byte-identically")
        return (f"{path}: {needed} bytes, sha256 ok", "KD_OK")
    finally:
        if provider:
            abi.free_provider(provider)
        abi.client_free(client)
        server.close()


def case_xe_06(ctx: Ctx, meta: dict) -> tuple[str, str]:
    return _storage_case(ctx, "XLANG-PUT-1", "XLANG-GET-1")


def case_xe_07(ctx: Ctx, meta: dict) -> tuple[str, str]:
    return _storage_case(ctx, "XLANG-PUT-2", "XLANG-GET-2")


def case_xe_08(ctx: Ctx, meta: dict) -> tuple[str, str]:
    return _storage_case(ctx, "XLANG-PUT-3", "XLANG-PUT-3")


def case_xe_09(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    entry = OP_CASES["XLANG-PUT-1"]
    size = entry["size"]
    server = FakeProvider()
    client = ctx.new_client("xe09")
    provider = None
    try:
        provider = ctx.connect(client, server.url)
        put_and_hash(ctx, client, provider, server, "XLANG-PUT-1")

        code, data, needed = abi.get(client, provider, entry["path"], cap=0)
        if code != KD_E_BUFFER_TOO_SMALL or needed != size or data:
            raise CaseFailure(
                f"cap 0 returned {e2e_abi.error_name(code)}/{needed} bytes, expected "
                f"BUFFER_TOO_SMALL/{size} and no payload"
            )
        code, data, needed = abi.get(client, provider, entry["path"], cap=size)
        if code != KD_OK or len(data) != size:
            raise CaseFailure("exact-capacity read failed")
        code, data, needed = abi.get(client, provider, entry["path"], cap=size + 8)
        if code != KD_OK or data != payload("XLANG-PUT-1"):
            raise CaseFailure("padded-capacity read was not byte-identical")
        code, data, needed = abi.get(client, provider, entry["path"], cap=size - 1)
        if code != KD_E_BUFFER_TOO_SMALL or data or needed != size:
            raise CaseFailure("a short buffer truncated silently instead of returning BUFFER_TOO_SMALL")
        return (f"cap 0/{size}/{size + 8}/{size - 1} all behaved", "KD_OK")
    finally:
        if provider:
            abi.free_provider(provider)
        abi.client_free(client)
        server.close()


def case_xe_10(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    server = FakeProvider()
    client = ctx.new_client("xe10")
    provider = None
    try:
        provider = ctx.connect(client, server.url)
        for case_id in ("XLANG-PUT-1", "XLANG-PUT-2", "XLANG-PUT-3"):
            put_and_hash(ctx, client, provider, server, case_id)

        code, paths, _next = abi.list(client, provider, "")
        expect(code, KD_OK, "kd_list('')")
        if paths != ROOT_LISTING:
            raise CaseFailure(f"root listing is {paths}, expected {ROOT_LISTING}")
        code, paths, _next = abi.list(client, provider, "notes")
        expect(code, KD_OK, "kd_list('notes')")
        expected_notes = next(
            case["expected_paths"] for case in CORPUS["cases"] if case["id"] == "XLANG-LIST-2"
        )
        if paths != expected_notes:
            raise CaseFailure(f"notes listing is {paths}, expected {expected_notes}")
        ctx.list_order = list(ROOT_LISTING)
        return (f"root {ROOT_LISTING}; notes {expected_notes}", "KD_OK")
    finally:
        if provider:
            abi.free_provider(provider)
        abi.client_free(client)
        server.close()


def case_xe_11(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    blob = OP_CASES["XLANG-DELETE-1"]["path"]
    missing = OP_CASES["XLANG-ERR-1"]["path"]
    server = FakeProvider()
    client = ctx.new_client("xe11")
    provider = None
    try:
        provider = ctx.connect(client, server.url)
        for case_id in ("XLANG-PUT-1", "XLANG-PUT-2", "XLANG-PUT-3"):
            put_and_hash(ctx, client, provider, server, case_id)
        expect(abi.delete(client, provider, blob), KD_OK, f"delete {blob}")
        wait_for(f"remote delete {blob}", lambda: server.bytes_of(blob) is None)

        code, _data, _needed = abi.get(client, provider, blob)
        if code != KD_E_NOT_FOUND:
            raise CaseFailure(
                f"get after delete returned {e2e_abi.error_name(code)}, expected KD_E_NOT_FOUND"
            )
        code, _data, _needed = abi.get(client, provider, missing)
        if code != KD_E_NOT_FOUND:
            raise CaseFailure(
                f"get missing returned {e2e_abi.error_name(code)}, expected KD_E_NOT_FOUND"
            )
        code, paths, _next = abi.list(client, provider, "")
        expect(code, KD_OK, "kd_list('')")
        if blob in paths:
            raise CaseFailure("deleted object is still listed")
        return ("delete ok; post-delete and missing reads NOT_FOUND; list clean", "KD_E_NOT_FOUND")
    finally:
        if provider:
            abi.free_provider(provider)
        abi.client_free(client)
        server.close()


def case_xe_12(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    server = FakeProvider()
    client = ctx.new_client("xe12")
    provider = None
    try:
        provider = ctx.connect(client, server.url)
        traversal = OP_CASES["XLANG-ERR-2"]["path"]
        empty_path = OP_CASES["XLANG-ERR-3"]["path"]

        expect(abi.put(client, provider, traversal, b"x"), KD_E_INVALID_ARG, "put traversal")
        code, _data, _needed = abi.get(client, provider, empty_path)
        expect(code, KD_E_INVALID_ARG, "get empty path")
        code, _needed = abi.get_null_out(client, provider, "notes/hello.txt")
        expect(code, KD_E_INVALID_ARG, "get with a null out buffer")
        expect(
            abi.put_raw(None, provider, "notes/hello.txt", b"x"),
            KD_E_INVALID_ARG,
            "put with a null client",
        )

        path = put_and_hash(ctx, client, provider, server, "XLANG-PUT-1")
        code, data, _needed = abi.get(client, provider, path)
        expect(code, KD_OK, "client reuse after typed errors")
        if data != payload("XLANG-PUT-1"):
            raise CaseFailure("client reuse returned the wrong bytes")
        return ("traversal/empty/null out/null client typed; client still usable", "KD_E_INVALID_ARG")
    finally:
        if provider:
            abi.free_provider(provider)
        abi.client_free(client)
        server.close()


def case_xe_13(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    entry = OP_CASES["XLANG-PUT-1"]
    data = payload("XLANG-PUT-1")
    server = OutageThenProvider()
    client = ctx.new_client("xe13")
    provider = None
    try:
        provider = ctx.connect(client, server.url)
        expect(client.subscribe(), KD_OK, "kd_status_subscribe")
        server.stop()
        expect(abi.put(client, provider, entry["path"], data), KD_OK, "offline put (queued)")
        code, pending, _oldest = abi.queue_stats(client)
        expect(code, KD_OK, "kd_queue_stats after offline put")
        if pending < meta["expect"]["min_pending"]:
            raise CaseFailure(f"offline put queued {pending} writes, expected >= 1")
        # Deterministic ordering (TODO-015): wait until the worker has actually
        # attempted the offline flush and failed, so the queue row is armed with
        # a retry timestamp before the provider comes back.
        wait_for(
            "offline flush attempt (Error)",
            lambda: any(
                e2e_abi.STATUS_KINDS.get(int(event.kind)) == "error"
                for event in client.events
            ),
        )

        server.start()
        expect(abi.sync(client, provider, restore_probe=True), KD_OK, "kd_sync after reconnect")
        wait_for(
            "queue drain",
            lambda: abi.queue_stats(client)[1] == 0,
            timeout=RECONNECT_DRAIN_TIMEOUT,
        )
        if server.bytes_of(entry["path"]) != data:
            raise CaseFailure("queued write never reached the provider")
        ctx.hashes[entry["path"]] = sha256(data)
        return (f"queued {pending} while offline; flushed after reconnect", "KD_OK")
    finally:
        if provider:
            abi.free_provider(provider)
        abi.client_free(client)
        server.close()


def case_xe_14(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    entry = OP_CASES["XLANG-PUT-1"]
    data = payload("XLANG-PUT-1")
    server = FakeProvider()
    client = ctx.new_client("xe14")
    provider = None
    try:
        provider = ctx.connect(client, server.url)
        code, _event = abi.status_last(client)
        if code != KD_E_NOT_FOUND:
            raise CaseFailure(
                f"status_last before events returned {e2e_abi.error_name(code)}, expected NOT_FOUND"
            )
        expect(client.subscribe(), KD_OK, "kd_status_subscribe")
        expect(abi.put(client, provider, entry["path"], data), KD_OK, "put")
        expect(abi.sync(client, provider), KD_OK, "kd_sync")
        wait_for("status events", lambda: len(client.events) > 0)

        kinds = {e2e_abi.STATUS_KINDS.get(int(event.kind), "unknown") for event in client.events}
        expected_kinds = set(meta["expect"]["event_kinds"])
        if not kinds & expected_kinds:
            raise CaseFailure(f"sync emitted {sorted(kinds)}, expected at least one of {sorted(expected_kinds)}")

        code, event = abi.status_last(client)
        expect(code, KD_OK, "kd_status_last after events")
        if event is None or e2e_abi.STATUS_KINDS.get(int(event.kind)) not in meta["expect"]["event_kinds"]:
            raise CaseFailure("kd_status_last did not retain a sync lifecycle event")

        expect(abi.status_unsubscribe(client), KD_OK, "kd_status_unsubscribe")
        delivered = len(client.events)
        expect(abi.sync(client, provider), KD_OK, "kd_sync after unsubscribe")
        time.sleep(0.5)
        if len(client.events) != delivered:
            raise CaseFailure("events were delivered after unsubscribe")
        return (
            f"events {sorted(kinds)}; unsubscribe stopped delivery at {delivered}",
            "KD_OK",
        )
    finally:
        if provider:
            abi.free_provider(provider)
        abi.client_free(client)
        server.close()


def case_xe_15(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    entry = OP_CASES["XLANG-PUT-1"]
    data = payload("XLANG-PUT-1")
    server = FakeProvider()
    client = ctx.new_client("xe15")
    provider = None
    try:
        provider = ctx.connect(client, server.url)
        code, enabled = abi.vault_status(client, provider)
        expect(code, KD_OK, "kd_vault_status before enable")
        if enabled:
            raise CaseFailure("vault reported enabled before enable")
        expect(abi.vault_enable(client, provider, PASSWORD), KD_OK, "kd_vault_enable")
        code, enabled = abi.vault_status(client, provider)
        expect(code, KD_OK, "kd_vault_status after enable")
        if not enabled:
            raise CaseFailure("vault did not report enabled")

        expect(abi.put(client, provider, entry["path"], data), KD_OK, "put under vault")
        expect(abi.sync(client, provider), KD_OK, "kd_sync under vault")
        wait_for("sealed upload", lambda: server.bytes_of(entry["path"]) is not None)
        remote = server.bytes_of(entry["path"]) or b""
        if b"KylinDriver" in remote or remote == data:
            raise CaseFailure("remote bytes are plaintext while the vault is enabled")

        code, got, _needed = abi.get(client, provider, entry["path"])
        expect(code, KD_OK, "get under vault")
        if got != data:
            raise CaseFailure("vault roundtrip bytes differ")
        ctx.hashes[entry["path"]] = sha256(got)

        expect(abi.vault_disable(client, provider, PASSWORD), KD_OK, "kd_vault_disable")
        code, enabled = abi.vault_status(client, provider)
        expect(code, KD_OK, "kd_vault_status after disable")
        if enabled:
            raise CaseFailure("vault still reports enabled after disable")
        # Disabling requeues the records, so the next pass must rewrite the
        # remote object in plaintext (plaintext-at-rest behaviour restored).
        sync_until(
            abi,
            client,
            provider,
            "plaintext upload after disable",
            lambda: server.bytes_of(entry["path"]) == data,
        )
        return (f"ciphertext {len(remote)} bytes, roundtrip exact, disable restored plaintext", "KD_OK")
    finally:
        if provider:
            abi.free_provider(provider)
        abi.client_free(client)
        server.close()


def case_xe_16(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    path = "shared/notes.md"
    server = FakeProvider()
    first = ctx.new_client("xe16-a")
    second = ctx.new_client("xe16-b")
    provider_a = provider_b = None
    try:
        provider_a = ctx.connect(first, server.url)
        provider_b = ctx.connect(second, server.url)

        first_data = b"alpha"
        second_data = b"beta"
        expect(abi.put(first, provider_a, path, first_data), KD_OK, "A put")
        sync_until(abi, first, provider_a, "A's upload", lambda: server.bytes_of(path) == first_data)

        expect(abi.put(second, provider_b, path, second_data), KD_OK, "B put")
        sync_until(abi, second, provider_b, "B's upload", lambda: server.bytes_of(path) == second_data)

        sync_until(
            abi,
            first,
            provider_a,
            "A pull",
            lambda: abi.get(first, provider_a, path)[1] == second_data,
        )

        third_data = b"gamma"
        expect(abi.put(first, provider_a, path, third_data), KD_OK, "A put 2")
        sync_until(
            abi, first, provider_a, "A's second upload", lambda: server.bytes_of(path) == third_data
        )
        sync_until(
            abi,
            second,
            provider_b,
            "B pull",
            lambda: abi.get(second, provider_b, path)[1] == third_data,
        )

        ctx.hashes[path] = sha256(third_data)
        return ("newer marker won in both directions (tie: see test_e2e_core LWW)", "KD_OK")
    finally:
        if provider_a:
            abi.free_provider(provider_a)
        if provider_b:
            abi.free_provider(provider_b)
        abi.client_free(first)
        abi.client_free(second)
        server.close()


def case_xe_17(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    entry = OP_CASES["XLANG-PUT-1"]
    queued_path = "notes/queued.txt"
    data = payload("XLANG-PUT-1")
    queued = b"queued after restart\n"
    directory = scratch("xe17")
    server = OutageThenProvider()
    clients = []
    providers = []

    def open_client(name: str) -> e2e_abi.KdClientHandle:
        code, client = abi.new_client(directory)
        expect(code, KD_OK, f"kd_client_new ({name})")
        if not client.handle:
            raise CaseFailure(f"kd_client_new ({name}) returned a null handle")
        clients.append(client)
        return client

    try:
        first = open_client("xe17-first")
        provider = ctx.connect(first, server.url)
        providers.append(provider)
        expect(abi.put(first, provider, entry["path"], data), KD_OK, "initial put")
        sync_until(
            abi, first, provider, "initial sync", lambda: server.bytes_of(entry["path"]) == data
        )
        abi.client_free(first)
        clients.remove(first)

        # Restart while the provider is unreachable: reopening the same
        # `data_dir` must reconnect to the persisted provider and read locally.
        server.stop()
        second = open_client("xe17-second")
        provider = ctx.connect(second, server.url)
        providers.append(provider)
        code, got, _needed = abi.get(second, provider, entry["path"])
        expect(code, KD_OK, "offline read after restart")
        if got != data:
            raise CaseFailure("offline read after restart did not return the synced bytes")

        expect(second.subscribe(), KD_OK, "kd_status_subscribe (xe17)")
        expect(abi.put(second, provider, queued_path, queued), KD_OK, "offline put after restart")
        code, pending, _oldest = abi.queue_stats(second)
        expect(code, KD_OK, "kd_queue_stats after restart")
        if pending < 1:
            raise CaseFailure("offline put after restart did not queue")
        # Deterministic ordering (TODO-015): wait until the worker has actually
        # attempted the offline flush and failed, so the persisted queue row is
        # armed with a retry timestamp before the provider comes back.
        wait_for(
            "offline flush attempt (Error)",
            lambda: any(
                e2e_abi.STATUS_KINDS.get(int(event.kind)) == "error"
                for event in second.events
            ),
        )
        abi.client_free(second)
        clients.remove(second)

        server.start()
        third = open_client("xe17-third")
        provider = ctx.connect(third, server.url)
        providers.append(provider)
        # The reconnect sync is a reconnect signal: one request must release and
        # drain the restored queue row regardless of any worker retry/connect
        # activity. Observe pending and remote state separately so a parked row
        # reports which condition failed instead of hiding it in one predicate.
        expect(abi.sync(third, provider), KD_OK, "kd_sync after restart")
        deadline = time.monotonic() + RECONNECT_DRAIN_TIMEOUT
        # Check remote bytes first: a parked row is excluded from queue_stats, so
        # pending == 0 alone cannot distinguish a drained row from a stuck one.
        wait_for(
            "queued upload after restart",
            lambda: server.bytes_of(queued_path) == queued,
            timeout=max(0.0, deadline - time.monotonic()),
        )
        wait_for(
            "queue drain after restart",
            lambda: abi.queue_stats(third)[1] == 0,
            timeout=max(0.0, deadline - time.monotonic()),
        )

        ctx.hashes[queued_path] = sha256(queued)
        return ("offline read exact; queued write survived restart and flushed", "KD_OK")
    finally:
        for provider in providers:
            abi.free_provider(provider)
        for client in clients:
            abi.client_free(client)
        server.close()


def case_xe_18(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    server = FakeProvider()
    client = ctx.new_client("xe18")
    try:
        handle = ctx.connect(client, server.url)
        expect(abi.disconnect(client, handle), KD_OK, "kd_provider_disconnect")
        # `kd_provider_disconnect` releases the box; freeing it again would be
        # a double free, so the handle is not tracked for cleanup.

        fresh = ctx.connect(client, server.url)
        abi.free_provider(fresh)
        abi.free_provider(None)

        code, count = abi.provider_count(client)
        expect(code, KD_OK, "client survives provider handle lifecycle")
        wanted = E2E_CASES["XE-03"]["expect"]["provider_count"]
        if count != wanted:
            raise CaseFailure("provider registry count changed after handle free")
        return ("disconnect + fresh-free + free(null) safe; client alive", "KD_OK")
    finally:
        abi.client_free(client)
        server.close()


def case_xe_19(ctx: Ctx, meta: dict) -> tuple[str, str]:
    abi = ctx.abi
    messages = {}
    for code in meta["expect"]["codes"]:
        first = abi.error_message(code)
        second = abi.error_message(code)
        if not first:
            raise CaseFailure(f"kd_error_message({code}) is empty")
        if first != second:
            raise CaseFailure(f"kd_error_message({code}) is not stable")
        messages[e2e_abi.error_name(code)] = first

    unknown = abi.error_message(99)
    if unknown is not None and not isinstance(unknown, str):
        raise CaseFailure("kd_error_message(unknown) returned a non-text value")
    ctx.error_codes.update(messages)
    return (f"{len(messages)} stable texts; unknown code survived", "KD_OK")


def case_xe_20(ctx: Ctx, meta: dict) -> tuple[str, str]:
    hidden = scratch("xe20") / "libkylindriver-not-there"
    environment = module_contract.clean_environment()
    script = Path(__file__).resolve()
    completed = subprocess.run(
        [sys.executable, str(script), "--probe-missing-library", "--probe-library", str(hidden)],
        env=environment,
        capture_output=True,
        text=True,
        timeout=120,
    )
    wanted = meta["expect"]["exit_code"]
    if completed.returncode != wanted:
        raise CaseFailure(
            f"hiding the library exited {completed.returncode}, expected {wanted}: "
            f"{completed.stderr.strip()[:200]}"
        )
    if str(hidden) not in completed.stderr:
        raise CaseFailure("the failure message did not name the library it looked for")
    if hidden.parent.exists() and any(hidden.parent.iterdir()):
        raise CaseFailure("a missing-library process still wrote content")
    return (f"exit {wanted}; message names the hidden path", "KD_OK")


HANDLERS = {
    "XE-01": case_xe_01,
    "XE-02": case_xe_02,
    "XE-03": case_xe_03,
    "XE-04": case_xe_04,
    "XE-05": case_xe_05,
    "XE-06": case_xe_06,
    "XE-07": case_xe_07,
    "XE-08": case_xe_08,
    "XE-09": case_xe_09,
    "XE-10": case_xe_10,
    "XE-11": case_xe_11,
    "XE-12": case_xe_12,
    "XE-13": case_xe_13,
    "XE-14": case_xe_14,
    "XE-15": case_xe_15,
    "XE-16": case_xe_16,
    "XE-17": case_xe_17,
    "XE-18": case_xe_18,
    "XE-19": case_xe_19,
    "XE-20": case_xe_20,
}


class CorpusAdapter:
    """`case_list` adapter over the raw ABI: the reference observation engine."""

    def __init__(self, abi: e2e_abi.Abi, client: int, provider: int) -> None:
        self.abi = abi
        self.client = client
        self.provider = provider

    def _check(self, code: int, what: str) -> None:
        if code != KD_OK:
            raise case_list.CaseFailure(e2e_abi.error_name(code), f"{what} failed")

    def put(self, path: str, payload: bytes) -> None:
        self._check(self.abi.put(self.client, self.provider, path, payload), "put")

    def get(self, path: str) -> bytes:
        code, data, _needed = self.abi.get(self.client, self.provider, path)
        self._check(code, "get")
        return data

    def list(self, prefix: str) -> list[str]:
        code, items, _next = self.abi.list(self.client, self.provider, prefix)
        self._check(code, "list")
        return items

    def delete(self, path: str) -> None:
        self._check(self.abi.delete(self.client, self.provider, path), "delete")


def lane_platform() -> str:
    """The platform the run belongs to: the build lane's slug, else the host's.

    `scripts/build.py` sets `KYLINDRIVER_PLATFORM` for its lanes; a bare
    `python test/e2e/e2e_report.py` falls back to the host default.
    """
    return os.environ.get("KYLINDRIVER_PLATFORM") or env.host_platform()


def staged_manifest() -> dict:
    slug = lane_platform()
    path = env.BUILD / slug / env.build_config() / "stage" / "core" / "kylindriver.json"
    if path.is_file():
        return json.loads(path.read_text(encoding="utf-8"))
    return {}


def build_report(abi: e2e_abi.Abi, language: str = "python") -> dict:
    ctx = Ctx(abi)
    results = []

    # The op corpus is the subset every wrapper executes; the behavioural XE
    # cases below are what the Phase 1+ samples will add on top of it.
    op_server = FakeProvider()
    op_client = ctx.new_client("op-corpus")
    op_provider = ctx.connect(op_client, op_server.url)
    try:
        observations = case_list.run(
            case_list.load(), CorpusAdapter(abi, op_client, op_provider)
        )
    finally:
        abi.free_provider(op_provider)
        abi.client_free(op_client)
        op_server.close()
    fragment = report_mod.corpus_fragment(observations)
    results.extend(fragment["cases"])

    manifest = staged_manifest()
    for case_id in E2E_CASES:
        meta = E2E_CASES[case_id]
        handler = HANDLERS[case_id]
        try:
            detail, code = handler(ctx, meta)
            status = "pass"
        except CaseFailure as exc:
            detail, code, status = str(exc) or "case failed", exc.code, "fail"
        except Exception as exc:  # noqa: BLE001 - a case panic is a report entry, not a crash
            detail, code, status = f"{type(exc).__name__}: {exc}", "", "fail"
        entry = {"id": case_id, "status": status, "detail": detail}
        if code:
            entry["code"] = code
        results.append(entry)

    return {
        "schema": report_mod.SCHEMA_VERSION,
        "platform": lane_platform(),
        "language": language,
        "wrapper_version": "n/a",
        "core_version": str(manifest.get("version", "unknown")),
        "abi_version": int(manifest.get("abi_version", abi.version())),
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "cases": results,
        "hashes": dict(sorted({**fragment["hashes"], **ctx.hashes}.items())),
        "list_order": fragment["list_order"] or ctx.list_order or list(ROOT_LISTING),
        "error_codes": dict(sorted(ctx.error_codes.items())),
    }


def report_dir() -> Path:
    override = os.environ.get("KYLINDRIVER_REPORT_DIR")
    return Path(override) if override else env.BUILD / "reports"


def run(language: str = "python") -> Path:
    abi = e2e_abi.Abi()
    report = build_report(abi, language=language)
    target = report_dir() / f"report-{report['platform']}-{language}.json"
    return report_mod.write(target, report)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="KylinDriver E2E report runner")
    parser.add_argument("--language", default="python")
    parser.add_argument("--probe-missing-library", action="store_true")
    parser.add_argument("--probe-library", default=None)
    args = parser.parse_args(argv)

    if args.probe_missing_library:
        # XE-20's child process: an exclusive explicit path fails closed with no
        # fallback to the bundle or a pure-language implementation.
        try:
            e2e_abi.load_library(args.probe_library)
        except e2e_abi.LibraryMissing as exc:
            print(f"KylinDriver native library is required: {exc}", file=sys.stderr)
            return 2
        return 0

    os.environ.setdefault("KYLINDRIVER_CRED_STORE", "memory")
    target = run(language=args.language)
    payload = json.loads(target.read_text(encoding="utf-8"))
    failures = [case for case in payload["cases"] if case["status"] != "pass"]
    print(f"report written to {target}")
    for case in failures:
        print(f"  {case['status']:4} {case['id']}: {case['detail']}")
    return 0 if not failures else 1


if __name__ == "__main__":
    sys.exit(main())
