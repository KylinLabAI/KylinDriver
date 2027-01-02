// End-to-end tests: the real core, the real shim, and a loopback WebDAV server.
//
// Everything here goes through the public `index.js` surface, with one exception:
// the handle-identity assertion in the two-client case reads `_id`, because that
// is the only place a client handle is visible at all. A test failure therefore
// means a host would hit the same thing. The cases are the Node mirror of
// the Python suite, and the golden corpus is the same shared file every wrapper
// runs (test/case_lists/core.json), which is what makes the languages comparable.
//
// The stub runs in a child process (`support.spawnStub`), so every read of it is
// awaited: a core call blocks this thread, and an in-process server would have no
// thread left to answer with.

'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const assert = require('node:assert/strict');

const support = require('./support');

// Headless CI has no OS secure store; keep credentials in process memory.
process.env.KYLINDRIVER_CRED_STORE = process.env.KYLINDRIVER_CRED_STORE || 'memory';

const skip = support.nativeSkip();
const kd = require('../index.js');

const STUB = { handle: null };
const CASE_LIST = path.resolve(__dirname, '..', '..', '..', 'test', 'case_lists', 'core.json');
const REPORT_SCHEMA = 1; // frozen by sdk-wrapper-e2e-plan.md Phase 0

/** The bytes a corpus put carries; error cases still need a non-empty body. */
function payloadOf(testCase) {
    if (typeof testCase.payload_utf8 === 'string') {
        return Buffer.from(testCase.payload_utf8, 'utf8');
    }
    if (typeof testCase.payload_base64 === 'string') {
        return Buffer.from(testCase.payload_base64, 'base64');
    }
    return Buffer.from('x');
}

function sha256(buffer) {
    return crypto.createHash('sha256').update(buffer).digest('hex');
}

/** Write the cross-language report when the build engine asks for one. */
function emitReport(cases, hashes, listOrder) {
    const target = process.env.KYLINDRIVER_REPORT_PATH;
    if (!target) {
        return;
    }
    const digest = {};
    for (const key of Object.keys(hashes).sort()) {
        digest[key] = hashes[key];
    }
    const document = {
        schema: REPORT_SCHEMA,
        platform: process.env.KYLINDRIVER_PLATFORM || '',
        language: 'node',
        wrapper_version: process.env.KYLINDRIVER_WRAPPER_VERSION || '0.1.2',
        core_version: process.env.KYLINDRIVER_CORE_VERSION || 'unknown',
        cases,
        hashes: digest,
        list_order: listOrder,
    };
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, `${JSON.stringify(document, null, 2)}\n`);
}

/** A client + provider against the stub, each with its own data directory. */
function makeSession(label) {
    const dir = support.tempDataDir('kd-node-it-');
    const client = new kd.StorageClient({ dataDir: dir, intervalMs: 0 });
    const provider = client.connect({
        kind: 'webdav',
        label: label || 'Test DAV',
        endpoint: STUB.handle.url,
        username: 'alice',
        password: 'app-password',
    });
    return { client, provider, dir };
}

/** Teardown that always runs, even when the body threw. */
function session(t) {
    const built = makeSession();
    t.after(async () => {
        built.client.close();
        support.removeDir(built.dir);
        await STUB.handle.reset();
    });
    return built;
}

test.before(async () => {
    if (skip === false) {
        STUB.handle = await support.spawnStub();
    }
});

test.after(async () => {
    if (STUB.handle) {
        await STUB.handle.stop();
    }
});

test('a put round-trips, appears in the list, and a delete reaches the server', { skip }, async (t) => {
    const { client, provider } = session(t);

    provider.put('a.txt', Buffer.from('hello'));
    assert.equal(provider.get('a.txt').toString('utf8'), 'hello');

    assert.ok(
        await support.waitFor(async () => (await STUB.handle.bytesText('a.txt')) === 'hello'),
        'the write queue never flushed to the server',
    );

    const page = provider.list('');
    const item = page.items.find((entry) => entry.path === 'a.txt');
    assert.ok(item, 'the listing has no row for the document');
    assert.equal(item.size, 5);
    assert.equal(item.local, true);
    assert.ok(['clean', 'local_dirty'].includes(item.state));

    provider.delete('a.txt');
    assert.ok(await support.waitFor(async () => (await STUB.handle.bytesOf('a.txt')) === null));

    // The core answers with its own not-found code, translated once, in errors.js.
    const err = support.throwsError(() => provider.get('a.txt'), 'reading a deleted key');
    assert.ok(err instanceof kd.KylinDriverError, `expected a core error, got ${err}`);
    assert.equal(err.rawCode, kd.KdCode.NOT_FOUND);
    assert.equal(err.codeName, 'KD_E_NOT_FOUND');
    assert.equal(err.operation, 'get');
});

test('unicode paths and nested folders keep their bytes', { skip }, async (t) => {
    const { provider } = session(t);

    const filePath = '文档/笔记.txt';
    const text = '你好，KylinDriver\n';
    provider.put(filePath, text);
    assert.equal(provider.get(filePath).toString('utf8'), text);
    assert.ok(
        await support.waitFor(async () => (await STUB.handle.bytesOf(filePath)) !== null),
        'the nested path never reached the server',
    );
});

test('the shared golden corpus produces the same hashes and ordering here', { skip }, async (t) => {
    const { provider } = session(t);

    const corpus = JSON.parse(fs.readFileSync(CASE_LIST, 'utf8'));
    // Schema 2 adds the behavioural `e2e` block; the `cases` loop is unchanged.
    assert.ok([1, 2].includes(corpus.schema));

    const cases = [];
    const hashes = {};
    let listOrder = [];

    for (const testCase of corpus.cases) {
        const id = testCase.id;
        let result;
        try {
            result = runCase(provider, testCase);
        } catch (err) {
            assert.ok(testCase.expect_error, `${id}: unexpected ${err.codeName}: ${err.message}`);
            assert.equal(err.codeName, testCase.expect_error, id);
            cases.push({
                id,
                status: 'pass',
                detail: 'typed error matched',
                code: err.codeName,
            });
            continue;
        }
        assert.ok(!testCase.expect_error, `${id}: expected ${testCase.expect_error}, it succeeded`);

        if (testCase.op === 'get' && testCase.sha256) {
            assert.equal(sha256(result), testCase.sha256, id);
        }
        if (testCase.expected_paths) {
            assert.deepEqual(
                result.items.map((item) => item.path),
                testCase.expected_paths,
                id,
            );
        }
        if (testCase.op === 'put') {
            hashes[testCase.path] = sha256(payloadOf(testCase));
        } else if (testCase.op === 'get') {
            hashes[testCase.path] = sha256(result);
        } else if (testCase.op === 'list' && testCase.path === '') {
            listOrder = result.items.map((item) => item.path);
        }
        cases.push({ id, status: 'pass', detail: 'operation matched the corpus' });
    }

    assert.ok(
        await support.waitFor(async () => (await STUB.handle.bytesOf('bin/blob.bin')) === null),
    );
    emitReport(cases, hashes, listOrder);
});

/** Runs one corpus case, with no expectations of its own. */
function runCase(provider, testCase) {
    const target = testCase.path;
    switch (testCase.op) {
        case 'put': {
            let payload;
            if (typeof testCase.payload_utf8 === 'string') {
                payload = Buffer.from(testCase.payload_utf8, 'utf8');
            } else if (typeof testCase.payload_base64 === 'string') {
                payload = Buffer.from(testCase.payload_base64, 'base64');
            } else {
                // An error case still needs a non-empty body to be a real write.
                payload = Buffer.from('x');
            }
            provider.put(target, payload);
            return null;
        }
        case 'get':
            return provider.get(target);
        case 'list':
            return provider.list(target);
        case 'delete':
            provider.delete(target);
            return null;
        default:
            throw new Error(`${testCase.id}: unknown op ${JSON.stringify(testCase.op)}`);
    }
}

test('an invalid path is the core error, not a wrapper guess', { skip }, async (t) => {
    const { provider } = session(t);

    const escape = support.throwsError(
        () => provider.put('../escape', Buffer.from('x')),
        'writing outside the root',
    );
    assert.ok(escape instanceof kd.KylinDriverError, `expected a core error, got ${escape}`);
    assert.equal(escape.codeName, 'KD_E_INVALID_ARG');
    assert.equal(escape.operation, 'put');

    const empty = support.throwsError(() => provider.get(''), 'reading the empty path');
    assert.ok(empty instanceof kd.KylinDriverError, `expected a core error, got ${empty}`);
    assert.equal(empty.rawCode, kd.KdCode.INVALID_ARG);
});

test('the chooser rows, the core version, and Basic auth on the wire', { skip }, async (t) => {
    const { client, provider } = session(t);

    const rows = client.providers();
    assert.equal(rows.length, 5);
    assert.ok(rows.some((row) => row.kind === 'webdav'));
    // iCloud is listed on every build; only its `available` flag follows the
    // runtime probe, so the row is pinned here without assuming the bridge is
    // missing (an entitled Apple build legitimately reports true).
    const icloud = rows.find((row) => row.kind === 'icloud');
    assert.ok(icloud, 'the iCloud chooser row is missing');
    assert.equal(icloud.available, client.probe('icloud').available);
    assert.equal(kd.coreVersion(), 0x00000102);
    assert.equal(client.version, 0x00000102);

    provider.put('auth.txt', Buffer.from('x'));
    assert.ok(await support.waitFor(async () => (await STUB.handle.bytesOf('auth.txt')) !== null));
    const headers = await STUB.handle.authHeaders();
    assert.ok(
        headers.some((header) => header.startsWith('Basic ')),
        'the connector never sent credentials',
    );
});

test('status events reach the callback on the event loop', { skip }, async (t) => {
    const { client, provider } = session(t);

    const events = [];
    client.onStatus((event) => events.push(event));
    try {
        provider.put('status.txt', Buffer.from('s'));
        provider.sync();
        assert.ok(await support.waitFor(() => events.length > 0), 'no status event arrived');
        assert.ok(
            events.some((event) => ['syncing', 'idle', 'progress'].includes(event.kind)),
            `unexpected kinds: ${events.map((event) => event.kind).join(',')}`,
        );
        // Flush-level events are global (empty provider id); a sync pass reports
        // the provider it is aligning.
        assert.ok(
            await support.waitFor(() => events.some((event) => event.providerId !== '')),
            'no provider-scoped status event arrived',
        );
        // The payload is the decoded event, not the raw C struct.
        assert.equal(typeof events[0].rawKind, 'number');
        assert.equal(typeof events[0].message, 'string');
        assert.ok(Number.isInteger(events[0].pending));
    } finally {
        client.offStatus();
    }
});

test('the vault seals what the server sees, and the passphrase guards it', { skip }, async (t) => {
    const { provider } = session(t);

    provider.vaultEnable('correct horse');
    assert.equal(provider.vaultStatus(), true);

    const secret = Buffer.from('top secret');
    provider.put('secret.txt', secret);
    assert.ok(
        await support.waitFor(async () => (await STUB.handle.bytesOf('secret.txt')) !== null),
        'the sealed write never arrived',
    );
    const remote = await STUB.handle.bytesOf('secret.txt');
    assert.equal(remote[0], 0x01, 'the envelope header byte is missing');
    assert.equal(remote.includes('top secret'), false, 'plaintext reached the server');

    assert.equal(provider.get('secret.txt').toString('utf8'), 'top secret');

    const wrong = support.throwsError(() => provider.vaultDisable('wrong'), 'unsealing with a wrong passphrase');
    assert.ok(wrong instanceof kd.KylinDriverError, `expected a core error, got ${wrong}`);
    assert.equal(wrong.rawCode, kd.KdCode.VAULT);
    assert.equal(provider.vaultStatus(), true);

    provider.vaultDisable('correct horse');
    assert.ok(
        await support.waitFor(
            async () => (await STUB.handle.bytesText('secret.txt')) === 'top secret',
        ),
        'the unsealed re-upload never happened',
    );
    assert.equal(provider.vaultStatus(), false);
});

test('a payload larger than the shim\'s first read buffer still round-trips', { skip }, async (t) => {
    // The shim reads into 64 KiB first and grows on `KD_E_BUFFER_TOO_SMALL`, so a
    // document past that is what exercises the growth loop rather than the
    // one-call path every other case takes.
    const { provider } = session(t);
    const payload = Buffer.alloc(200 * 1024, 7);
    provider.put('big.bin', payload);
    provider.sync();
    assert.deepEqual(provider.get('big.bin'), payload);
});

test('two clients in one process keep separate caches and handles', { skip }, async (t) => {
    const first = session(t);
    const second = session(t);
    assert.notEqual(first.client._id, second.client._id);

    first.provider.put('mine.txt', Buffer.from('from-one'));
    assert.ok(await support.waitFor(async () => (await STUB.handle.bytesOf('mine.txt')) !== null));

    // The core's local-first cache belongs to the client, so the other one must
    // not list it as local.
    const page = second.provider.list('');
    assert.equal(page.items.filter((item) => item.local).length, 0);
});

test('queue stats report a pending write and clear when it flushes', { skip }, async (t) => {
    const { provider, client } = session(t);

    provider.put('queued.txt', Buffer.from('q'));
    const stats = client.queueStats();
    assert.ok(stats.pending >= 0);
    assert.ok(stats.pending >= 1, 'the fresh write is not in the queue');
    assert.ok(await support.waitFor(async () => (await STUB.handle.bytesOf('queued.txt')) !== null));
    assert.ok(
        await support.waitFor(() => client.queueStats().pending === 0),
        'the queue never drained',
    );
});
