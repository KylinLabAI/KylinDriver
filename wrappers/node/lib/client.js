// The Node surface over the C ABI: `StorageClient` and `Provider`.
//
// Zero compute: every method is a call across the shim plus a translation of
// the result. No retry policy, no path rules, no caching, no async wrapper —
// the core owns all of that (tech_design §3.8, solution.md §2.3).
//
// Calls are synchronous and run on the thread that makes them. A Node host that
// needs them off the event loop runs this module inside a `worker_threads`
// worker (see README): the ABI is blocking by design, and doing the same blocking
// work on the main thread would stall it.

'use strict';

const native = require('./native');
const { KdCode, KylinDriverError, errorMessage, check } = require('./errors');

/** `kd_status_event.kind` and `kd_result` as readable names (wire values only). */
const StatusKind = Object.freeze({
    IDLE: 0,
    SYNCING: 1,
    PROGRESS: 2,
    ERROR: 3,
    AUTH_REQUIRED: 4,
});

const STATUS_KIND_NAMES = Object.freeze({
    [StatusKind.IDLE]: 'idle',
    [StatusKind.SYNCING]: 'syncing',
    [StatusKind.PROGRESS]: 'progress',
    [StatusKind.ERROR]: 'error',
    [StatusKind.AUTH_REQUIRED]: 'auth_required',
});

/**
 * Turns the shim's flat event fields into the shape every wrapper documents.
 * `rawKind` stays numeric so an unknown kind from a newer core survives.
 */
function toStatusEvent(event) {
    if (event === null || event === undefined) {
        return null;
    }
    return {
        rawKind: event.kind,
        kind: STATUS_KIND_NAMES[event.kind] || `unknown_${event.kind}`,
        providerId: event.providerId,
        pending: event.pending,
        total: event.total,
        errorCode: event.errorCode,
        message: event.message,
    };
}

class Provider {
    constructor(client, id, info) {
        this._client = client;
        this._id = id;
        this._closed = false;
        this._disconnected = false;
        /** `{ kind, label }`, as the host passed them to `client.connect`. */
        this.info = info || null;
    }

    /** The kind this provider was connected as. The core's id string is not part
     * of the ABI, so the wrapper exposes only what the host passed in — exactly
     * as the Python, Swift and Kotlin wrappers do. */
    get kind() {
        return this.info ? this.info.kind : null;
    }

    get label() {
        return this.info ? this.info.label : null;
    }

    /** Throws while closed, rather than letting a stale id reach the core. */
    get _handle() {
        if (this._closed) {
            throw new Error('provider is closed');
        }
        return this._id;
    }
    /**
     * Writes a document. `data` is a string (sent as UTF-8), a Buffer or a
     * Uint8Array; an omitted payload writes zero bytes.
     */
    put(path, data) {
        const addon = this._client._addon;
        check(addon.put(this._client._handle, this._handle, path, data), 'put');
    }

    /** Reads a document as a Buffer. */
    get(path) {
        const addon = this._client._addon;
        return check(addon.get(this._client._handle, this._handle, path), 'get').data;
    }

    /**
     * Lists a prefix. Returns the core's JSON page (`items`, `next`) parsed as
     * is — the wrapper does not reshape a listing.
     */
    list(prefix = '') {
        const addon = this._client._addon;
        const result = check(addon.list(this._client._handle, this._handle, prefix), 'list');
        try {
            // The core's page JSON is returned as it is: no reshaping, no
            // re-paging (`next` is always empty today, and inventing a cursor
            // here would be compute).
            return JSON.parse(result.json);
        } catch (err) {
            // A core that returns non-JSON is a contract break, not a host error.
            throw new KylinDriverError(
                KdCode.INTERNAL,
                `list returned undecodable JSON: ${err.message}`,
                'list',
            );
        }
    }

    /** Deletes a document. */
    delete(path) {
        const addon = this._client._addon;
        check(addon.remove(this._client._handle, this._handle, path), 'delete');
    }

    /** Requests a sync pass now (the periodic schedule also runs one). */
    sync(options = {}) {
        const addon = this._client._addon;
        check(
            addon.sync(this._client._handle, this._handle, options.restoreProbe === true),
            'sync',
        );
    }

    vaultEnable(passphrase) {
        const addon = this._client._addon;
        check(
            addon.vaultEnable(this._client._handle, this._handle, passphrase),
            'vault_enable',
        );
    }

    vaultDisable(passphrase) {
        const addon = this._client._addon;
        check(
            addon.vaultDisable(this._client._handle, this._handle, passphrase),
            'vault_disable',
        );
    }

    vaultStatus() {
        const addon = this._client._addon;
        return check(
            addon.vaultStatus(this._client._handle, this._handle),
            'vault_status',
        ).enabled;
    }

    /**
     * Deletes this provider's configuration and stored credentials.
     *
     * Destructive, and the core frees the native handle on success *and* on
     * failure, so the id is dropped before the result is checked: a raise must
     * not leave a handle that a later call could use.
     */
    disconnect() {
        const clientHandle = this._client._handle;
        const id = this._handle;
        this._id = 0;
        this._closed = true;
        this._disconnected = true;
        // The client must stop owning a provider whose handle no longer exists,
        // otherwise its `close()` would try to free an id the core already dropped.
        const owned = this._client._providers.indexOf(this);
        if (owned >= 0) {
            this._client._providers.splice(owned, 1);
        }
        check(this._client._addon.providerDisconnect(clientHandle, id), 'provider_disconnect');
    }

    /**
     * Releases the handle only; configuration and credentials stay.
     *
     * Calling it twice is harmless, but calling it after `disconnect()` is not:
     * the handle the core owns is already gone, so a silent return would hide a
     * use-after-free in the host's own code.
     */
    close() {
        if (this._disconnected) {
            throw new Error('provider is closed');
        }
        if (this._closed) {
            return;
        }
        this._closed = true;
        const id = this._id;
        this._id = 0;
        check(this._client._addon.providerFree(id), 'provider_free');
    }
}

class StorageClient {
    /**
     * `config` is the ABI client config, named the same as in `kylindriver.h`:
     * `{ dataDir, intervalMs, onReconnect, meteredOk, logLevel }`.
     *
     * `intervalMs` is applied by the core only when it is greater than zero, so
     * `0` means "use the core default", not "never run a pass" — documented in
     * the README because it is the one field a host would guess wrong.
     */
    constructor(config = {}) {
        const { addon } = native.load();
        this._addon = addon;
        if (typeof config.dataDir !== 'string' || config.dataDir.length === 0) {
            throw new Error('StorageClient needs { dataDir: string }');
        }
        const result = addon.clientNew({
            dataDir: config.dataDir,
            intervalMs: Number.isFinite(config.intervalMs) ? Math.trunc(config.intervalMs) : 0,
            // The defaults are the core's own (`ClientConfig::new`: `on_reconnect`
            // and `metered_ok` true, `log_level` Info = 2), which is also what the
            // Python, Swift and Kotlin wrappers pass. Sending `false`/`0` here
            // would make Node the only host that silently narrows the file log to
            // errors and opts out of a metered connection.
            onReconnect: config.onReconnect !== false,
            meteredOk: config.meteredOk !== false,
            logLevel: Number.isFinite(config.logLevel) ? Math.trunc(config.logLevel) : 2,
        });
        check(result, 'client_new');
        this._id = result.client;
        this._closed = false;
        this._providers = [];
        this._statusCallback = null;
    }

    get _handle() {
        if (this._closed) {
            throw new Error('client is closed');
        }
        return this._id;
    }

    /** The loaded core's `kd_version`, as the packed number it returns. */
    get version() {
        return native.load().version;
    }

    /** The path of the core library this process resolved. */
    get corePath() {
        return native.load().corePath;
    }

    /** The core's static message table, read from this client's own library. */
    errorMessage(code) {
        return errorMessage(code);
    }

    // -- provider chooser --------------------------------------------------

    /** The compiled-in provider rows for the chooser, in core order. */
    providers() {
        const addon = this._addon;
        const count = check(addon.providerCount(this._handle), 'provider_count').n;
        const rows = [];
        for (let index = 0; index < count; index++) {
            const row = check(addon.providerInfoGet(this._handle, index), 'provider_info');
            rows.push({
                kind: row.kind,
                label: row.label,
                displayName: row.displayName,
                available: row.available,
            });
        }
        return rows;
    }

    probe(kind) {
        const result = check(this._addon.providerProbe(this._handle, kind), 'provider_probe');
        return { available: result.available, detail: result.detail };
    }

    // -- connect -----------------------------------------------------------

    connect(request) {
        if (!request || typeof request.kind !== 'string') {
            throw new Error('connect needs { kind, … }');
        }
        const result = check(
            this._addon.providerConnect(this._handle, {
                kind: request.kind,
                label: request.label,
                endpoint: request.endpoint,
                username: request.username,
                password: request.password,
            }),
            'provider_connect',
        );
        // The ABI hands back a handle, not the core's id string, and
        // `providerInfoGet` is indexed by chooser row rather than by handle, so
        // the wrapper remembers only what the host asked for. A host that wants
        // the row's display name reads it from `providers()`.
        const provider = new Provider(this, result.provider, {
            kind: request.kind,
            label: request.label === undefined ? null : request.label,
        });
        this._providers.push(provider);
        return provider;
    }

    /** Builds the PKCE authorize URL an OAuth provider needs. */
    oauthStart(kind) {
        return check(this._addon.oauthStart(this._handle, kind), 'oauth_start').url;
    }

    /** Hands the redirect URL back; the core extracts and stores the tokens. */
    oauthComplete(redirectUrl) {
        check(this._addon.oauthComplete(this._handle, redirectUrl), 'oauth_complete');
    }

    // -- queue / status ----------------------------------------------------

    queueStats() {
        const result = check(this._addon.queueStats(this._handle), 'queue_stats');
        return { pending: result.pending, oldestMs: result.oldestMs > 0 ? result.oldestMs : null };
    }

    /** The event the core retained, or null when nothing has been emitted. */
    lastStatus() {
        const result = check(this._addon.statusLast(this._handle), 'status_last');
        return toStatusEvent(result.event);
    }

    /**
     * Subscribes to status events. The callback runs on the event loop, never
     * inside a native call: the core emits from its sync worker, and the shim
     * hands the event over a threadsafe function.
     */
    onStatus(callback) {
        if (typeof callback !== 'function') {
            throw new Error('onStatus needs a callback function');
        }
        const self = this;
        const bridge = function onEvent(kind, providerId, pending, total, errorCode, message) {
            // A late event after `offStatus` cannot be delivered, so the payload
            // is assembled only while this client still owns the subscription.
            if (self._statusCallback !== bridge) {
                return;
            }
            callback(
                toStatusEvent({ kind, providerId, pending, total, errorCode, message }),
            );
        };
        check(this._addon.statusSubscribe(this._handle, bridge), 'status_subscribe');
        this._statusCallback = bridge;
    }

    /**
     * Unsubscribes. The stop is go-forward, not a barrier: the core clones the
     * sink before calling it, so an event whose pass had already started may
     * still be in the shim's queue. Those events are dropped here rather than
     * delivered to a host that asked to stop.
     */
    offStatus() {
        check(this._addon.statusUnsubscribe(this._handle), 'status_unsubscribe');
        this._statusCallback = null;
    }

    /**
     * Releases everything this client created: providers first, then the client
     * (which is where the core joins its sync worker).
     *
     * The order matters twice over. A provider handle must be freed while its
     * client is still alive, and after `clientFree` returns no event can be
     * delivered, so a host that closes the client in `process.on('exit')` still
     * gets a clean shutdown.
     */
    close() {
        if (this._closed) {
            return;
        }
        let firstError = null;
        for (const provider of this._providers) {
            try {
                provider.close();
            } catch (err) {
                firstError = firstError || err;
            }
        }
        this._providers.length = 0;
        if (!this._closed) {
            this._closed = true;
            try {
                check(this._addon.clientFree(this._id), 'client_free');
            } catch (err) {
                firstError = firstError || err;
            }
        }
        this._id = 0;
        this._statusCallback = null;
        if (firstError !== null) {
            throw firstError;
        }
    }
}

module.exports = { StorageClient, Provider, StatusKind, toStatusEvent };
