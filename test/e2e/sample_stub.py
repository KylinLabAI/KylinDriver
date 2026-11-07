"""Host the fake WebDAV provider for native samples that cannot import Python.

`test/e2e/fixtures.py` owns the fixture logic (credential-checking DAV handler,
etags, outage-then-recovery). This process only exposes it to a language runtime
that has no Python: the sample gets one DAV endpoint and one loopback control
endpoint, and never embeds a server of its own.

    python test/e2e/sample_stub.py --json

prints one JSON line with `dav_url` and `control_url`, then serves until killed.

Control surface (loopback only, no auth; request body is a UTF-8 path):

    POST /reset      clear the remote state
    POST /offline    close the DAV listener (a real connection refusal)
    POST /online     rebind the same port
    POST /bytes      reply with the stored object bytes (404 when absent)
    POST /etag       reply with the stored etag (404 when absent)
    POST /shutdown   stop this process

The samples read these endpoints from `KYLINDRIVER_E2E_STUB` and
`KYLINDRIVER_E2E_CONTROL`; credentials are always `alice` / `app-password`.
"""

from __future__ import annotations

import argparse
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
for extra in (REPO / "test" / "e2e",):
    if str(extra) not in sys.path:
        sys.path.insert(0, str(extra))

from fixtures import OutageThenProvider, reset_state  # noqa: E402


class ControlHandler(BaseHTTPRequestHandler):
    """The loopback control channel a sample drives between cases."""

    provider: OutageThenProvider

    def do_POST(self) -> None:  # noqa: N802 - http.server contract
        body = self.rfile.read(int(self.headers.get("Content-Length", "0"))).decode(
            "utf-8", "replace"
        )
        route = self.path.split("?", 1)[0]
        if route == "/online":
            self.provider.start()
            self._reply(200, b"online")
        elif route == "/offline":
            self.provider.stop()
            self._reply(200, b"offline")
        elif route == "/reset":
            reset_state()
            self._reply(200, b"reset")
        elif route == "/bytes":
            data = self.provider.bytes_of(body)
            self._reply(404, b"") if data is None else self._reply(200, data)
        elif route == "/etag":
            etag = self.provider.etag_of(body)
            self._reply(404, b"") if etag is None else self._reply(200, etag.encode("utf-8"))
        elif route == "/shutdown":
            self._reply(200, b"bye")
            threading.Thread(target=self.server.shutdown, daemon=True).start()
        else:
            self._reply(404, b"unknown control route")

    def _reply(self, status: int, body: bytes) -> None:
        self.send_response(status)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args) -> None:  # keep the sample output readable
        pass


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="print the endpoints and keep serving")
    args = parser.parse_args(argv)

    reset_state()
    provider = OutageThenProvider(verify_credentials=True)
    control = ThreadingHTTPServer(("127.0.0.1", 0), ControlHandler)
    control.daemon_threads = True
    ControlHandler.provider = provider
    thread = threading.Thread(target=control.serve_forever, daemon=True)
    thread.start()
    host, port = control.server_address
    payload = {
        "dav_url": provider.url,
        "control_url": f"http://{host}:{port}",
    }
    print(json.dumps(payload), flush=True)
    if not args.json:
        print("control endpoints above; kill this process to stop", file=sys.stderr, flush=True)
    try:
        thread.join()
    except KeyboardInterrupt:
        pass
    finally:
        control.server_close()
        provider.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
