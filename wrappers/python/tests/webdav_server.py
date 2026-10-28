"""Minimal loopback WebDAV server for the Python wrapper tests.

Implements only what the connector uses: Basic auth, PROPFIND Depth 0/1, GET,
HEAD, PUT/DELETE with If-Match, and MKCOL. State is in memory.
"""

from __future__ import annotations

import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import unquote, urlsplit
from xml.sax.saxutils import escape

PREFIX = "/dav"


class DavState:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.files: dict[str, tuple[bytes, str]] = {}
        self.etag_seq = 0
        self.requests: list[str] = []
        self.auth_headers: list[str] = []

    def next_etag(self) -> str:
        self.etag_seq += 1
        return f'"v{self.etag_seq}"'


STATE = DavState()


class DavHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    # -- plumbing ----------------------------------------------------------

    def log_message(self, *_args: object) -> None:
        pass

    def _logical(self) -> str:
        raw = unquote(urlsplit(self.path).path)
        relative = raw[len(PREFIX) :] if raw.startswith(PREFIX) else raw
        return relative.strip("/")

    def _body(self) -> bytes:
        length = int(self.headers.get("Content-Length", "0") or 0)
        return self.rfile.read(length) if length else b""

    def _send(self, status: int, body: bytes = b"", headers: dict[str, str] | None = None) -> None:
        headers = dict(headers or {})
        self.send_response(status)
        for name, value in headers.items():
            self.send_header(name, value)
        if "Content-Length" not in headers:
            self.send_header("Content-Length", str(len(body)))
        # The mock serves one request per connection: connection reuse is a
        # client/server framing concern that belongs to real-server tests, and
        # a desynced keep-alive socket here only produces false negatives.
        self.send_header("Connection", "close")
        self.close_connection = True
        self.end_headers()
        if self.command != "HEAD" and body:
            self.wfile.write(body)

    def _authorized(self) -> bool:
        header = self.headers.get("Authorization", "")
        with STATE.lock:
            STATE.auth_headers.append(header)
        if header.startswith("Basic "):
            return True
        self._send(401, headers={"WWW-Authenticate": 'Basic realm="test"'})
        return False

    def _record(self, method: str) -> None:
        with STATE.lock:
            STATE.requests.append(f"{method} {self._logical()}")

    # -- verbs -------------------------------------------------------------

    def do_PROPFIND(self) -> None:  # noqa: N802 - HTTP verb name
        self._record("PROPFIND")
        if not self._authorized():
            return
        prefix = self._logical()
        depth = self.headers.get("Depth", "1")
        with STATE.lock:
            snapshot = dict(STATE.files)
        dirs, files = _children(sorted(snapshot), prefix)
        parts = [
            '<?xml version="1.0" encoding="utf-8"?>',
            '<D:multistatus xmlns:D="DAV:">',
            _response_xml(prefix, True, None),
        ]
        if depth != "0":
            for directory in dirs:
                parts.append(_response_xml(_join(prefix, directory), True, None))
            for path in files:
                parts.append(_response_xml(path, False, snapshot[path]))
        parts.append("</D:multistatus>")
        self._send(
            207,
            "".join(parts).encode("utf-8"),
            {"Content-Type": "application/xml; charset=utf-8"},
        )

    def do_GET(self) -> None:  # noqa: N802
        self._record("GET")
        if not self._authorized():
            return
        path = self._logical()
        with STATE.lock:
            entry = STATE.files.get(path)
        if entry is None:
            self._send(404)
            return
        body, etag = entry
        self._send(200, body, {"ETag": etag})

    def do_HEAD(self) -> None:  # noqa: N802
        self._record("HEAD")
        if not self._authorized():
            return
        path = self._logical()
        with STATE.lock:
            entry = STATE.files.get(path)
        if entry is None:
            self._send(404)
            return
        body, etag = entry
        self._send(200, b"", {"ETag": etag, "Content-Length": str(len(body))})

    def do_PUT(self) -> None:  # noqa: N802
        self._record("PUT")
        if not self._authorized():
            return
        path = self._logical()
        body = self._body()
        with STATE.lock:
            current = STATE.files.get(path)
            if_match = self.headers.get("If-Match")
            if if_match is not None and (current is None or current[1] != if_match):
                self._send(412)
                return
            etag = STATE.next_etag()
            STATE.files[path] = (body, etag)
        self._send(201, headers={"ETag": etag})

    def do_DELETE(self) -> None:  # noqa: N802
        self._record("DELETE")
        if not self._authorized():
            return
        path = self._logical()
        with STATE.lock:
            current = STATE.files.get(path)
            if_match = self.headers.get("If-Match")
            if if_match is not None and (current is None or current[1] != if_match):
                self._send(412)
                return
            removed = STATE.files.pop(path, None)
        self._send(204 if removed is not None else 404)

    def do_MKCOL(self) -> None:  # noqa: N802
        self._record("MKCOL")
        if not self._authorized():
            return
        self._send(201)


def _join(prefix: str, name: str) -> str:
    return f"{prefix}/{name}" if prefix else name


def _children(paths: list[str], prefix: str) -> tuple[list[str], list[str]]:
    dirs: set[str] = set()
    files: list[str] = []
    for path in paths:
        if prefix:
            if not path.startswith(prefix + "/"):
                continue
            rest = path[len(prefix) + 1 :]
        else:
            rest = path
        if "/" in rest:
            dirs.add(rest.split("/", 1)[0])
        else:
            files.append(path)
    return sorted(dirs), files


def _response_xml(path: str, is_dir: bool, entry: tuple[bytes, str] | None) -> str:
    href = f"{PREFIX}/"
    if path:
        href += escape(path) + ("/" if is_dir else "")
    parts = [f"<D:response><D:href>{href}</D:href><D:propstat><D:prop>"]
    if is_dir:
        parts.append("<D:resourcetype><D:collection/></D:resourcetype>")
    else:
        parts.append("<D:resourcetype/>")
        if entry is not None:
            body, etag = entry
            parts.append(
                "<D:getetag>{}</D:getetag>"
                "<D:getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</D:getlastmodified>"
                "<D:getcontentlength>{}</D:getcontentlength>".format(
                    escape(etag), len(body)
                )
            )
    parts.append("</D:prop></D:propstat></D:response>")
    return "".join(parts)


class DavServer:
    def __init__(self) -> None:
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), DavHandler)
        self.httpd.daemon_threads = True
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()

    @property
    def url(self) -> str:
        host, port = self.httpd.server_address
        return f"http://{host}:{port}{PREFIX}/"

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=5)

    def reset(self) -> None:
        with STATE.lock:
            STATE.files.clear()
            STATE.requests.clear()
            STATE.auth_headers.clear()
            STATE.etag_seq = 0

    def bytes_of(self, path: str) -> bytes | None:
        with STATE.lock:
            entry = STATE.files.get(path)
        return entry[0] if entry else None

    def auth_headers(self) -> list[str]:
        with STATE.lock:
            return list(STATE.auth_headers)
