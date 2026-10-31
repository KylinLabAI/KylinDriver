// Handle-protocol and lifecycle tests: what a wrapper can get wrong without the
// core noticing.
//
// The Kotlin wrapper guards its concurrency invariants with structural source
// assertions, because a JVM data race has no observable behaviour to test. Node
// needs no such guards: one isolate runs one script at a time, so the hazards that
// remain are the ones a single thread can still create — a handle used after it
// was released, a close that re-enters itself from a status callback, and a
// subscription that outlives the sink it was swapped for. All of those are
// behavioural here, so they are tested behaviourally.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

const support = require('./support');

process.env.KYLINDRIVER_CRED_STORE = process.env.KYLINDRIVER_CRED_STORE || 'memory';

const skip = support.nativeSkip();
const kd = require('../index.js');

const STUB = { handle: null };

function connect(client, label) {
    return client.connect({
        kind: 'webdav',
        label: label || 'protocol',
        endpoint: STUB.handle.url,
        username: 'alice',
        password: 'app-password',
    });
}

function openClient() {
    const dir = support.tempDataDir('kd-node-hp-');
    return { client: new kd.StorageClient({ dataDir: dir, intervalMs: 0 }), dir };
}

function tracked(t, opened) {
    t.after(() => {
        opened.client.close();
        support.removeDir(opened.dir);
    });
    return opened.client;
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

test('a closed client refuses its own calls before they reach the core', { skip }, (t) => {
    const client = tracked(t, openClient());
    const provider = connect(client);
    provider.put('before.txt', Buffer.from('x'));

    const staleId = client._id;
    client.close();
    client.close(); // idempotent: a second close must not free the handle twice

    for (const call of [
        () => client.providers(),
        () => client.queueStats(),
        () => client.lastStatus(),
        () => client.onStatus(() => {}),
        () => client.offStatus(),
        () => provider.put('after.txt', Buffer.from('x')),
        () => provider.get('after.txt'),
        () => provider.list(''),
        () => provider.delete('after.txt'),
        () => provider.sync(),
    ]) {
        assert.throws(call, /is closed/);
    }

    // The list above only proves the JS guard. The id must also stop resolving
    // in the shim, so a caller that bypasses the wrapper reaches nothing at all.
    assert.equal(client._addon.queueStats(staleId).code, kd.KdCode.INVALID_ARG);
});

test('closing a provider handle keeps the configuration and credentials', { skip }, async (t) => {
    const client = tracked(t, openClient());
    const provider = connect(client, 'persist');
    provider.put('keep.txt', Buffer.from('keep'));
    assert.ok(
        await support.waitFor(async () => (await STUB.handle.bytesOf('keep.txt')) !== null),
        'the first provider never uploaded',
    );

    provider.close();
    provider.close(); // idempotent
    assert.throws(() => provider.get('keep.txt'), /provider is closed/);

    // Reconnecting with the same endpoint and label reuses the stored credential
    // rather than asking the host again, so the data is still where it was.
    const replacement = connect(client, 'persist');
    replacement.put('other.txt', Buffer.from('other'));
    assert.ok(
        await support.waitFor(async () => (await STUB.handle.bytesOf('other.txt')) !== null),
        'the replacement provider never uploaded',
    );
    assert.equal(replacement.get('keep.txt').toString('utf8'), 'keep');
});

test('disconnect is the destructive call, and it drops the handle either way', { skip }, async (t) => {
    const client = tracked(t, openClient());
    const provider = connect(client, 'remove-me');
    provider.put('gone.txt', Buffer.from('x'));
    assert.ok(await support.waitFor(async () => (await STUB.handle.bytesOf('gone.txt')) !== null));

    provider.disconnect();
    // The core frees the native handle on success *and* on failure, so the wrapper
    // must not keep an id that could be handed back.
    assert.throws(() => provider.put('after.txt', Buffer.from('x')), /provider is closed/);
    assert.throws(() => provider.disconnect(), /provider is closed/);
    assert.throws(() => provider.close(), /provider is closed/);

    // The configuration is gone, so a reconnect needs the credentials again.
    const rebuilt = client.connect({
        kind: 'webdav',
        label: 'remove-me',
        endpoint: STUB.handle.url,
        username: 'alice',
        password: 'app-password',
    });
    t.after(() => rebuilt.close());
    rebuilt.put('again.txt', Buffer.from('y'));
    assert.ok(
        await support.waitFor(async () => (await STUB.handle.bytesOf('again.txt')) !== null),
        'the reconnected provider could not write',
    );
});

test('a client close releases the providers it still owns', { skip }, async (t) => {
    const client = tracked(t, openClient());
    const one = connect(client, 'one');
    const two = connect(client, 'two');
    const owned = [one._id, two._id];
    one.put('one.txt', Buffer.from('1'));
    two.put('two.txt', Buffer.from('2'));
    assert.ok(
        await support.waitFor(
            async () =>
                (await STUB.handle.bytesOf('one.txt')) !== null &&
                (await STUB.handle.bytesOf('two.txt')) !== null,
        ),
    );

    // The client's own list is emptied first, so `close()` cannot free these two
    // itself: what is under test is the sweep the shim runs inside `clientFree`,
    // and a wrapper-level free would hide a sweep that was left out.
    client._providers.length = 0;
    client.close();
    for (const id of owned) {
        // A provider the sweep forgot is still in the shim's table, where freeing
        // it would report KD_OK instead of refusing an id nobody owns.
        assert.equal(client._addon.providerFree(id).code, kd.KdCode.INVALID_ARG);
    }
    assert.throws(() => one.get('one.txt'), /is closed/);
    assert.throws(() => two.get('two.txt'), /is closed/);
    await STUB.handle.reset();
});

test('a provider id belongs to its own client, not to the process table', { skip }, (t) => {
    const first = tracked(t, openClient());
    const second = tracked(t, openClient());
    const provider = connect(first, 'mine');

    // The shim's id table is process-wide, but the core resolves the id against
    // the client it is given, so a foreign client must refuse rather than read.
    // Rebuilding the handle under the other client is the only way to prove it.
    const foreign = new kd.Provider(second, provider._id, { kind: 'webdav', label: 'mine' });
    const err = support.throwsError(() => foreign.get('mine.txt'), 'a foreign client reading a handle');
    assert.ok(err instanceof kd.KylinDriverError, `expected a core error, got ${err}`);
    assert.ok(
        err.rawCode === kd.KdCode.INVALID_ARG || err.rawCode === kd.KdCode.NOT_FOUND,
        `unexpected code ${err.codeName}`,
    );
    assert.throws(() => foreign.list(''), kd.KylinDriverError);
    provider.close();
    // The id is gone from the shim's table, and ids are never recycled, so the
    // aliased handle is refused rather than pointed at somebody else's provider.
    const recycled = support.throwsError(() => foreign.close(), 'freeing an id twice');
    assert.equal(recycled.rawCode, kd.KdCode.INVALID_ARG);
});

test('a freed provider handle is never reissued to the next occupant', { skip }, (t) => {
    const client = tracked(t, openClient());
    const first = connect(client, 'first');
    const staleId = first._id;
    first.close();

    // The slot `first` vacated is free, and the next provider takes it. Were a
    // handle the slot index, the stale value below would name the newcomer and
    // read its documents instead of being refused.
    const second = connect(client, 'second');
    t.after(() => second.close());
    assert.notEqual(second._id, staleId, 'the freed provider handle was reissued');

    const stale = new kd.Provider(client, staleId, { kind: 'webdav', label: 'first' });
    const err = support.throwsError(() => stale.get('first.txt'), 'using a freed provider handle');
    assert.equal(err.rawCode, kd.KdCode.INVALID_ARG);
});

test('a freed client handle is never reissued either', { skip }, (t) => {
    const opened = openClient();
    const staleId = opened.client._id;
    opened.client.close();
    support.removeDir(opened.dir);

    const second = tracked(t, openClient());
    assert.notEqual(second._id, staleId, 'the freed client handle was reissued');
    // The stale value no longer resolves, so the call is refused rather than
    // reaching the client that took the slot.
    assert.equal(second._addon.queueStats(staleId).code, kd.KdCode.INVALID_ARG);
});

test('several workers can open the module at the same time', { skip }, async () => {
    // `open()` publishes a process-wide symbol table, but every worker reaches it
    // on its own first call. Without one lock around the body, two workers would
    // both `dlopen` and each write the table the other is already dispatching
    // through, which is a crash rather than a wrong answer — hence the probe.
    const { Worker } = require('node:worker_threads');
    const entry = require('node:path').join(__dirname, '..', 'index.js');
    const source = `
        const { parentPort } = require('node:worker_threads');
        const fs = require('node:fs');
        const os = require('node:os');
        const path = require('node:path');
        const kd = require(${JSON.stringify(entry)});
        const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'kd-node-worker-'));
        const client = new kd.StorageClient({ dataDir: dir, intervalMs: 0 });
        const rows = client.providers().length;
        parentPort.postMessage({ version: kd.coreVersion(), rows });
        client.close();
        fs.rmSync(dir, { recursive: true, force: true });
    `;
    const spawn = () =>
        new Promise((resolve, reject) => {
            const worker = new Worker(source, { eval: true });
            const timer = setTimeout(() => {
                worker.terminate();
                reject(new Error('a worker never finished opening the module'));
            }, 60000);
            worker.once('message', (message) => {
                clearTimeout(timer);
                worker.terminate();
                resolve(message);
            });
            worker.once('error', (err) => {
                clearTimeout(timer);
                reject(err);
            });
        });

    const results = await Promise.all([spawn(), spawn(), spawn()]);
    for (const result of results) {
        assert.ok(result.version > 0, `a worker saw core version ${result.version}`);
        assert.equal(result.rows, 5, 'a worker saw a different chooser');
    }
});

test('onStatus needs a function and offStatus is safe without one', { skip }, (t) => {
    const client = tracked(t, openClient());
    assert.throws(() => client.onStatus('not a function'), /needs a callback function/);
    client.offStatus(); // no subscription was ever made; this must not throw
});

test('a re-subscribe replaces the sink, so only the newest listener is called', { skip }, async (t) => {
    const client = tracked(t, openClient());
    const provider = connect(client);

    const first = [];
    const second = [];
    // The first listener is attached through the shim rather than through
    // `onStatus`, so the assertion below pins the shim's swap: a listener that is
    // still wired receives the raw positional arguments and pushes here. Through
    // the wrapper the replaced bridge would return early whatever the shim did.
    assert.equal(
        client._addon.statusSubscribe(client._id, (kind) => first.push(kind)).code,
        kd.KdCode.OK,
    );
    client.onStatus((event) => second.push(event));

    provider.put('swap.txt', Buffer.from('s'));
    provider.sync();
    assert.ok(
        await support.waitFor(() => second.length > 0),
        'the replacement listener never fired',
    );
    assert.equal(first.length, 0, 'the replaced listener is still being called');
    client.offStatus();
});

test('re-subscribing from inside a callback keeps the queue alive', { skip }, async (t) => {
    // The hazard the shim has to avoid: the listener is swapped while the queue
    // is running its callback. Releasing the queue here — the shape an earlier
    // revision used — would free the object still on the stack, so this pins the
    // swap instead: the pass that follows has to arrive at the new listener.
    const client = tracked(t, openClient());
    const provider = connect(client);

    const order = [];
    client.onStatus(() => {
        order.push('first');
        if (order.length === 1) {
            client.onStatus(() => order.push('second'));
        }
    });

    provider.put('rejoin.txt', Buffer.from('x'));
    provider.sync();
    assert.ok(await support.waitFor(() => order.length > 0, 10000), 'no event arrived at all');
    provider.sync();
    assert.ok(
        await support.waitFor(() => order.includes('second'), 10000),
        'the listener swapped in from the callback never fired',
    );
    client.offStatus();
});

test('closing from inside a status event does not unwind the delivery', { skip }, async (t) => {
    // The event is dispatched on the event loop by the shim's threadsafe
    // function, and `close()` releases that same function. Node tolerates a
    // release from inside the callback, but this is the one path where the two
    // lifetimes genuinely overlap, so it is pinned rather than assumed.
    const opened = openClient();
    t.after(() => support.removeDir(opened.dir));
    const client = opened.client;
    const provider = connect(client);

    let fired = 0;
    let closed = false;
    client.onStatus(() => {
        fired += 1;
        if (!closed) {
            closed = true;
            client.close();
        }
    });
    provider.put('reenter.txt', Buffer.from('x'));
    provider.sync();
    assert.ok(
        await support.waitFor(() => fired > 0, 10000),
        'no event arrived for the re-entrant close',
    );
    assert.equal(closed, true);
    await STUB.handle.reset();
});

test('events that arrive after offStatus are dropped, not delivered', { skip }, async (t) => {
    const client = tracked(t, openClient());
    const provider = connect(client);

    // Subscribed through the shim, not through `onStatus`: the wrapper's own
    // `_statusCallback` guard already swallows a late event, so only a bare
    // listener can show that the shim stopped delivering as well.
    const seen = [];
    assert.equal(
        client._addon.statusSubscribe(client._id, (kind, providerId) => seen.push({ kind, providerId })).code,
        kd.KdCode.OK,
    );
    provider.put('drop.txt', Buffer.from('x'));
    provider.sync();
    assert.ok(await support.waitFor(() => seen.length > 0, 10000), 'no event arrived before offStatus');
    const before = seen.length;

    assert.equal(client._addon.statusUnsubscribe(client._id).code, kd.KdCode.OK);
    // Anything still queued is discarded by the shim; the count cannot grow.
    await new Promise((resolve) => setTimeout(resolve, 200));
    assert.equal(seen.length, before);
});

test('a close drops the events still queued for a subscribed client', { skip }, async (t) => {
    // The teardown path a use-after-free would surface on: `clientFree` aborts
    // the queue and `kd_client_free` joins the core worker. Subscribed through
    // the shim for the same reason as the test above — the wrapper's own guard
    // hides a late delivery, so only a bare listener can show silence.
    const client = tracked(t, openClient());
    const provider = connect(client);

    const seen = [];
    assert.equal(
        client._addon.statusSubscribe(client._id, (kind) => seen.push(kind)).code,
        kd.KdCode.OK,
    );
    provider.put('queued.txt', Buffer.from('x'));
    provider.sync();
    assert.ok(await support.waitFor(() => seen.length > 0, 10000), 'no event arrived before close');

    client.close();
    const atClose = seen.length;
    // Nothing can reach the listener after this point: the worker has been
    // joined, so there is no producer left, and the ring was dropped with it.
    await new Promise((resolve) => setTimeout(resolve, 200));
    assert.equal(seen.length, atClose);
});

test('a shim entry point that needs an options object refuses a missing one', { skip }, (t) => {
    // Node pads an omitted argument with `undefined`, not with null, so a shim
    // that only null-checked the object would let `napi_get_named_property`
    // throw a JS TypeError out of the callback instead of answering `{ code }`.
    const client = tracked(t, openClient());
    assert.equal(client._addon.clientNew().code, kd.KdCode.INVALID_ARG);
    assert.equal(client._addon.clientNew(null).code, kd.KdCode.INVALID_ARG);
    assert.equal(client._addon.providerConnect(client._id).code, kd.KdCode.INVALID_ARG);
    assert.equal(client._addon.providerConnect(client._id, null).code, kd.KdCode.INVALID_ARG);
});

test('an empty document round-trips as zero bytes, not as a missing key', { skip }, (t) => {
    const client = tracked(t, openClient());
    const provider = connect(client);
    provider.put('empty.txt', Buffer.alloc(0));
    assert.equal(provider.get('empty.txt').length, 0);
    provider.put('absent.txt'); // an omitted payload is the same empty write
    assert.equal(provider.get('absent.txt').length, 0);
});

test('a payload that is not a string, Buffer or Uint8Array is refused locally', { skip }, (t) => {
    const client = tracked(t, openClient());
    const provider = connect(client);
    const err = support.throwsError(
        () => provider.put('bad.txt', { not: 'a payload' }),
        'putting a non-payload',
    );
    assert.ok(err instanceof kd.KylinDriverError, `expected a core error, got ${err}`);
    assert.equal(err.rawCode, kd.KdCode.INVALID_ARG);
    assert.equal(err.operation, 'put');
});

test('a typed array wider than one byte is refused, not half-written', { skip }, (t) => {
    // `napi_get_typedarray_info` reports an element count, not a byte count, so a
    // Uint16Array used to put half of itself on the wire and report success.
    const client = tracked(t, openClient());
    const provider = connect(client);
    const wide = new Uint16Array([0x0102, 0x0304]);
    const err = support.throwsError(() => provider.put('wide.bin', wide), 'putting a Uint16Array');
    assert.equal(err.rawCode, kd.KdCode.INVALID_ARG);
    // Nothing was written, so the document is still absent. (`list('')` would also
    // see the files other cases in this file left on the shared stub.)
    const missing = support.throwsError(() => provider.get('wide.bin'), 'reading the refused document');
    assert.equal(missing.rawCode, kd.KdCode.NOT_FOUND);
    // The one-byte view of the same bytes is the supported spelling.
    provider.put('narrow.bin', new Uint8Array(wide.buffer));
    assert.deepEqual(provider.get('narrow.bin'), Buffer.from([0x02, 0x01, 0x04, 0x03]));
});

test('a UTF-8 string and the same bytes as a Buffer write identically', { skip }, (t) => {
    const client = tracked(t, openClient());
    const provider = connect(client);
    provider.put('as-text.txt', 'héllo');
    provider.put('as-bytes.txt', Buffer.from('héllo', 'utf8'));
    assert.equal(provider.get('as-text.txt').toString('utf8'), 'héllo');
    assert.deepEqual(provider.get('as-bytes.txt'), provider.get('as-text.txt'));
});

test('connect insists on a kind, and a client needs a data directory', { skip }, (t) => {
    const client = tracked(t, openClient());
    assert.throws(() => client.connect({ label: 'no kind' }), /needs \{ kind/);
    assert.throws(() => new kd.StorageClient({}), /needs \{ dataDir: string \}/);
    assert.throws(() => new kd.StorageClient({ dataDir: '' }), /needs \{ dataDir: string \}/);
});

test('queueStats and lastStatus report a real client, and a stale id does not', { skip }, (t) => {
    const client = tracked(t, openClient());
    const stats = client.queueStats();
    assert.deepEqual(stats, { pending: 0, oldestMs: null });
    assert.equal(client.lastStatus(), null);

    // The wrapper keeps no way to reach the shim with a raw id, so a freed client
    // cannot be used at all: the guard is the only path, and it throws.
    const stale = client._id;
    client.close();
    assert.throws(() => client.queueStats(), /client is closed/);
    assert.ok(stale > 0);
});
