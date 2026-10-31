// A loopback WebDAV server for the Node wrapper tests, on `node:http` only.
//
// Implements exactly what the core's WebDAV connector uses: Basic auth,
// PROPFIND Depth 0/1, GET, HEAD, PUT/DELETE with If-Match, and MKCOL. State is
// in memory. It is a test fixture, not a server worth shipping — the same scope
// as the Python wrapper's `webdav_server.py`, ported rather than shared, because
// the two suites must stay runnable on their own.

'use strict';

const http = require('http');

const PREFIX = '/dav';

class DavState {
    constructor() {
        this.files = new Map(); // logical path -> { body, etag }
        this.etagSeq = 0;
        this.requests = [];
        this.authHeaders = [];
    }

    nextEtag() {
        this.etagSeq += 1;
        return `"v${this.etagSeq}"`;
    }
}

function escapeXml(value) {
    return value
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;');
}

function joinPath(prefix, name) {
    return prefix ? `${prefix}/${name}` : name;
}

/** The one-level children of `prefix`, as `{ dirs, files }` in sorted order. */
function children(paths, prefix) {
    const dirs = new Set();
    const files = [];
    for (const path of paths) {
        let rest;
        if (prefix) {
            if (!path.startsWith(`${prefix}/`)) {
                continue;
            }
            rest = path.slice(prefix.length + 1);
        } else {
            rest = path;
        }
        if (rest.includes('/')) {
            dirs.add(rest.split('/', 1)[0]);
        } else {
            files.push(path);
        }
    }
    return { dirs: [...dirs].sort(), files };
}

function responseXml(path, isDir, entry) {
    let href = `${PREFIX}/`;
    if (path) {
        href += escapeXml(path) + (isDir ? '/' : '');
    }
    const prop = isDir
        ? '<D:resourcetype><D:collection/></D:resourcetype>'
        : '<D:resourcetype/>' +
          (entry
              ? `<D:getetag>${escapeXml(entry.etag)}</D:getetag>` +
                '<D:getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</D:getlastmodified>' +
                `<D:getcontentlength>${entry.body.length}</D:getcontentlength>`
              : '');
    return (
        '<D:response><D:href>' +
        href +
        '</D:href><D:propstat><D:prop>' +
        prop +
        '</D:prop></D:propstat></D:response>'
    );
}

function logicalPath(rawUrl) {
    const raw = decodeURIComponent((rawUrl || '/').split('?')[0]);
    const relative = raw.startsWith(PREFIX) ? raw.slice(PREFIX.length) : raw;
    return relative.replace(/^\/+|\/+$/g, '');
}

function handle(state, req, res) {
    const method = req.method;
    const path = logicalPath(req.url);
    state.requests.push(`${method} ${path}`);

    const send = (status, body, headers) => {
        const payload = body === undefined ? Buffer.alloc(0) : Buffer.from(body);
        const out = Object.assign({}, headers || {});
        // A HEAD reply still advertises the length the GET would return.
        out['Content-Length'] = String(payload.length);
        // One request per connection: connection reuse is a framing concern that
        // belongs to real-server tests, and a desynced keep-alive socket only
        // produces false negatives here.
        out.Connection = 'close';
        res.writeHead(status, out);
        res.end(method === 'HEAD' ? undefined : payload);
    };

    const authorized = () => {
        const header = req.headers.authorization || '';
        state.authHeaders.push(header);
        if (header.startsWith('Basic ')) {
            return true;
        }
        send(401, '', { 'WWW-Authenticate': 'Basic realm="test"' });
        return false;
    };

    const readBody = () =>
        new Promise((resolve) => {
            const chunks = [];
            req.on('data', (chunk) => chunks.push(chunk));
            req.on('end', () => resolve(Buffer.concat(chunks)));
        });

    if (method === 'PROPFIND') {
        if (!authorized()) {
            return;
        }
        const depth = req.headers.depth || '1';
        const sorted = [...state.files.keys()].sort();
        const { dirs, files } = children(sorted, path);
        const parts = [
            '<?xml version="1.0" encoding="utf-8"?>',
            '<D:multistatus xmlns:D="DAV:">',
            responseXml(path, true, null),
        ];
        if (depth !== '0') {
            for (const dir of dirs) {
                parts.push(responseXml(joinPath(path, dir), true, null));
            }
            for (const file of files) {
                parts.push(responseXml(file, false, state.files.get(file)));
            }
        }
        parts.push('</D:multistatus>');
        send(207, parts.join(''), { 'Content-Type': 'application/xml; charset=utf-8' });
        return;
    }

    if (!authorized()) {
        return;
    }

    if (method === 'GET' || method === 'HEAD') {
        const entry = state.files.get(path);
        if (!entry) {
            send(404, '');
            return;
        }
        send(200, entry.body, { ETag: entry.etag });
        return;
    }

    if (method === 'PUT') {
        readBody().then((body) => {
            const current = state.files.get(path);
            const ifMatch = req.headers['if-match'];
            if (ifMatch !== undefined && (!current || current.etag !== ifMatch)) {
                send(412, '');
                return;
            }
            const etag = state.nextEtag();
            state.files.set(path, { body, etag });
            send(201, '', { ETag: etag });
        });
        return;
    }

    if (method === 'DELETE') {
        const current = state.files.get(path);
        const ifMatch = req.headers['if-match'];
        if (ifMatch !== undefined && (!current || current.etag !== ifMatch)) {
            send(412, '');
            return;
        }
        const removed = state.files.delete(path);
        send(removed ? 204 : 404, '');
        return;
    }

    if (method === 'MKCOL') {
        send(201, '');
        return;
    }

    send(405, '');
}

/** Starts the stub on an ephemeral port and returns a handle to stop it. */
function start() {
    const state = new DavState();
    const server = http.createServer((req, res) => handle(state, req, res));
    // Node's parser accepts the WebDAV verbs; an unknown method would otherwise
    // be rejected before the handler runs.
    server.headersTimeout = 60000;
    server.requestTimeout = 0;
    return new Promise((resolve) => {
        server.listen(0, '127.0.0.1', () => {
            const { port } = server.address();
            resolve({
                url: `http://127.0.0.1:${port}${PREFIX}/`,
                state,
                requests: () => state.requests.slice(),
                authHeaders: () => state.authHeaders.slice(),
                bytesOf: (path) => {
                    const entry = state.files.get(path);
                    return entry ? entry.body : null;
                },
                reset: () => {
                    state.files.clear();
                    state.requests.length = 0;
                    state.authHeaders.length = 0;
                    state.etagSeq = 0;
                },
                stop: () =>
                    new Promise((done) => {
                        server.closeAllConnections();
                        server.close(() => done());
                    }),
            });
        });
    });
}

module.exports = { start, PREFIX };
