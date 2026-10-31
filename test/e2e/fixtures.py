"""QA-owned fake provider for the Stage J end-to-end suite.

The Stage I wrapper tests ship their own loopback fixture
(`wrappers/python/tests/webdav_server.py`) and accept any `Basic` header. QA
needs one more property for E2E-CONNECT-3 (wrong credentials must be refused),
so this module wraps that fixture instead of editing it: `DavHandler` is reused
as-is, and `_authorized()` is the only override.

Both server objects expose the same surface to the tests: `url`, `bytes_of()`,
`etag_of()`, and `close()`.
"""

from __future__ import annotations

import base64
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path

import sys

FIXTURES = Path(__file__).resolve().parents[2] / "wrappers" / "python" / "tests"
if str(FIXTURES) not in sys.path:
    sys.path.insert(0, str(FIXTURES))

import webdav_server as fixture  # noqa: E402
from webdav_server import DavHandler, DavServer  # noqa: E402

USER = "alice"
PASSWORD = "app-password"


class VerifiedDavHandler(DavHandler):
    """A fake provider that actually checks the app password."""

    def _authorized(self) -> bool:  # noqa: N802 - fixture override
        header = self.headers.get("Authorization", "")
        with fixture.STATE.lock:
            fixture.STATE.auth_headers.append(header)
        if not header.startswith("Basic "):
            self._send(401, headers={"WWW-Authenticate": 'Basic realm="test"'})
            return False
        try:
            decoded = base64.b64decode(header[len("Basic "):]).decode("utf-8", "replace")
        except Exception:
            decoded = ""
        expected = f"{USER}:{PASSWORD}"
        if decoded != expected:
            self._send(401, headers={"WWW-Authenticate": 'Basic realm="test"'})
            return False
        return True


def reset_state() -> None:
    """Clear the in-memory provider state between tests."""
    with fixture.STATE.lock:
        fixture.STATE.files.clear()
        fixture.STATE.requests.clear()
        fixture.STATE.auth_headers.clear()
        fixture.STATE.etag_seq = 0


class FakeProvider:
    """A loopback fake provider on an ephemeral port."""

    def __init__(self, verify_credentials: bool = False) -> None:
        handler = VerifiedDavHandler if verify_credentials else DavHandler
        reset_state()
        self._server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self._server.daemon_threads = True
        # Keep the handle so `close()` can join it: the shared STATE is module
        # level, so an in-flight request from THIS case that lands after the next
        # case's `reset_state()` corrupts that case's remote state. Unjoined, that
        # made E2E-CONFLICT-1 time out on slower hosts (deterministic on
        # windows-x64, green on macOS and green in isolation).
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    @property
    def url(self) -> str:
        host, port = self._server.server_address
        return f"http://{host}:{port}{fixture.PREFIX}/"

    def bytes_of(self, path: str) -> bytes | None:
        with fixture.STATE.lock:
            entry = fixture.STATE.files.get(path)
        return entry[0] if entry else None

    def etag_of(self, path: str) -> str | None:
        with fixture.STATE.lock:
            entry = fixture.STATE.files.get(path)
        return entry[1] if entry else None

    def write_as_other_client(self, path: str, content: bytes) -> str:
        """A second writer touching the provider (the LWW counterpart)."""
        with fixture.STATE.lock:
            etag = fixture.STATE.next_etag()
            fixture.STATE.files[path] = (content, etag)
        return etag

    def close(self) -> None:
        self._server.shutdown()
        self._server.server_close()
        # Drain the serve thread before the next case resets the shared state.
        self._thread.join(timeout=5)


class OutageThenProvider:
    """One fixed port the test can take down and bring back.

    A WebDAV `connect` runs an inline connection test, so the provider must be
    reachable when the host connects; the outage that matters for E2E-OFFLINE
    is the one that happens *after* connecting. This fixture rebinds the same
    port, so the client sees a real connection refusal and recovers on the same
    address when the network returns.
    """

    def __init__(self, verify_credentials: bool = False) -> None:
        self._handler = VerifiedDavHandler if verify_credentials else DavHandler
        reserved = DavServer()
        self.port = reserved.httpd.server_address[1]
        reserved.close()
        self._server: ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self.start()

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.port}{fixture.PREFIX}/"

    def start(self) -> None:
        if self._server is not None:
            return
        self._server = ThreadingHTTPServer(("127.0.0.1", self.port), self._handler)
        self._server.daemon_threads = True
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        if self._server is None:
            return
        self._server.shutdown()
        self._server.server_close()
        # Same drain as FakeProvider.close(): the shared STATE must not be
        # written by this server after the next case resets it.
        if self._thread is not None:
            self._thread.join(timeout=5)
            self._thread = None
        self._server = None

    def bytes_of(self, path: str) -> bytes | None:
        with fixture.STATE.lock:
            entry = fixture.STATE.files.get(path)
        return entry[0] if entry else None

    def etag_of(self, path: str) -> str | None:
        with fixture.STATE.lock:
            entry = fixture.STATE.files.get(path)
        return entry[1] if entry else None

    def close(self) -> None:
        self.stop()
