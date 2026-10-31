// The WebDAV stub, run as its own process.
//
// This is not decoration: the core's operations are blocking C calls, so a
// `put` occupies the JavaScript thread that would otherwise run an in-process
// `node:http` server. Started in-process, the connector's request could never be
// answered and the suite would hang — the same reason the JVM tests use a server
// thread rather than the test thread. A child process owns its own event loop and
// answers while the main thread is blocked inside the core.
//
// Protocol: `process.send` / `process.on('message')`, started with an `ipc`
// channel by `support.spawnStub()`.

'use strict';

const stub = require('./webdav-stub');

stub.start().then((server) => {
    process.send({ type: 'ready', url: server.url });

    process.on('message', (message) => {
        if (!message || typeof message.cmd !== 'string') {
            return;
        }
        switch (message.cmd) {
            case 'bytesOf': {
                const body = server.bytesOf(message.path);
                process.send({ id: message.id, bytes: body ? [...body] : null });
                return;
            }
            case 'bytesText': {
                const body = server.bytesOf(message.path);
                process.send({ id: message.id, text: body ? body.toString('utf8') : null });
                return;
            }
            case 'requests':
                process.send({ id: message.id, requests: server.requests() });
                return;
            case 'authHeaders':
                process.send({ id: message.id, headers: server.authHeaders() });
                return;
            case 'reset':
                server.reset();
                process.send({ id: message.id, ok: true });
                return;
            case 'stop':
                server.stop().then(() => process.exit(0));
                return;
            default:
                process.send({ id: message.id, error: `unknown cmd ${message.cmd}` });
        }
    });
});
