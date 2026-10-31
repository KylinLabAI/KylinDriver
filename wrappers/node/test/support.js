// Shared fixtures for the Node wrapper tests.
//
// Two kinds of test live in this directory and they are deliberately separated:
//
//   * `test-wrapper-unit.js` needs no native library at all — it pins the pure
//     mapping and copy tables, so it runs on a machine that has only Node.
//   * `test-integration.js` and `test-handle-protocol.js` call the real core.
//     They skip when the library cannot be loaded, unless the host asks for the
//     opposite with `KYLINDRIVER_REQUIRE_LIBRARY=1` (what CI uses), so a missing
//     binary can never be mistaken for a passing suite.
//
// The skip is a real skip, reported by the runner as skipped rather than passed.

'use strict';

const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const native = require('../lib/native');

/** Loads the core, or reports why it could not be loaded. */
function core() {
    try {
        return { ok: true, state: native.load(), reason: null };
    } catch (err) {
        return { ok: false, state: null, reason: err.message };
    }
}

/**
 * The `skip` option `node:test` wants for a native case.
 *
 * With `KYLINDRIVER_REQUIRE_LIBRARY=1` a missing library throws instead of
 * skipping, which is what turns the suite into a gate rather than a report.
 */
function nativeSkip() {
    const loaded = core();
    if (loaded.ok) {
        return false;
    }
    if (process.env.KYLINDRIVER_REQUIRE_LIBRARY === '1') {
        throw new Error(`libkylindriver is required but did not load: ${loaded.reason}`);
    }
    return `libkylindriver not available: ${loaded.reason}`;
}

let nextRpcId = 1;

/**
 * Starts the WebDAV stub in a child process and returns a handle whose reads are
 * async (they cross a process boundary).
 *
 * The stub cannot run in this process: every core call blocks the calling thread,
 * and the thread that would serve the request is the one sitting inside `put`.
 */
async function spawnStub() {
    const child = spawn(process.execPath, [path.join(__dirname, 'webdav-server-process.js')], {
        stdio: ['ignore', 'inherit', 'inherit', 'ipc'],
    });
    const pending = new Map();
    child.on('message', (message) => {
        if (message && message.id !== undefined && pending.has(message.id)) {
            pending.get(message.id)(message);
            pending.delete(message.id);
        }
    });
    const rpc = (request) =>
        new Promise((resolve, reject) => {
            const id = nextRpcId++;
            const timer = setTimeout(() => {
                pending.delete(id);
                reject(new Error(`${request.cmd} timed out`));
            }, 10000);
            pending.set(id, (reply) => {
                clearTimeout(timer);
                if (reply.error) {
                    reject(new Error(reply.error));
                } else {
                    resolve(reply);
                }
            });
            child.send({ ...request, id });
        });

    // `ready` is the first thing the stub sends, so one listener is enough and it
    // does not stay attached for the rest of the run.
    const url = await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error('the WebDAV stub never came up')), 10000);
        child.once('message', (message) => {
            clearTimeout(timer);
            if (!message || message.type !== 'ready') {
                reject(new Error(`unexpected first message from the stub: ${JSON.stringify(message)}`));
            } else {
                resolve(message.url);
            }
        });
        child.once('exit', (code) => {
            clearTimeout(timer);
            reject(new Error(`the WebDAV stub exited with ${code}`));
        });
    });

    return {
        url,
        bytesOf: async (name) => {
            const reply = await rpc({ cmd: 'bytesOf', path: name });
            return reply.bytes === null ? null : Buffer.from(reply.bytes);
        },
        bytesText: async (name) => (await rpc({ cmd: 'bytesText', path: name })).text,
        requests: async () => (await rpc({ cmd: 'requests' })).requests,
        authHeaders: async () => (await rpc({ cmd: 'authHeaders' })).headers,
        reset: async () => {
            await rpc({ cmd: 'reset' });
        },
        stop: async () => {
            try {
                await rpc({ cmd: 'stop' });
            } catch (err) {
                // A stub that died before answering still has to be reaped.
            }
            if (child.exitCode === null && child.signalCode === null) {
                child.kill();
            }
        },
    };
}

function tempDataDir(prefix) {
    return fs.mkdtempSync(path.join(os.tmpdir(), `${prefix || 'kylindriver-node'}-`));
}

function removeDir(dir) {
    if (dir) {
        fs.rmSync(dir, { recursive: true, force: true });
    }
}

/**
 * Waits until `predicate` holds or the deadline passes; returns whether it did.
 *
 * The predicate may be async, because reading the stub crosses a process
 * boundary while the main thread is otherwise idle.
 */
async function waitFor(predicate, timeoutMs) {
    const deadline = Date.now() + (timeoutMs || 15000);
    for (;;) {
        if (await predicate()) {
            return true;
        }
        if (Date.now() > deadline) {
            return false;
        }
        await new Promise((resolve) => setTimeout(resolve, 25));
    }
}

/**
 * Runs `body` and returns the error it raised.
 *
 * `assert.throws` reports a raise but hands back nothing, so a case that has to
 * inspect the code has to catch it itself. Doing that here keeps one assertion
 * style across the suite and fails the same way when the call does not raise.
 */
function throwsError(body, label) {
    let caught = null;
    try {
        body();
    } catch (err) {
        caught = err;
    }
    if (caught === null) {
        throw new assert.AssertionError({
            message: `${label || 'the call'} did not throw`,
            operator: 'throws',
        });
    }
    return caught;
}

module.exports = { core, nativeSkip, spawnStub, tempDataDir, removeDir, waitFor, throwsError };
