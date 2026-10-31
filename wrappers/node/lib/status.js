// §3.10 status events mapped to §4.6 card states, published to a host.
//
// Node has no UI toolkit, so this is deliberately headless: it owns the state
// and the mapping, and any renderer (a CLI, a DOM page, a React component, an
// Electron shell) subscribes and paints. The mapping itself is the same table
// the Swift and Kotlin wrappers use, word for word, so one §4.6 review covers
// every language.
//
// There is no locking here on purpose. JavaScript runs one script at a time per
// isolate, and the shim delivers events through a threadsafe function, so every
// listener call happens on the event loop, in enqueue order, never inside a
// native call. A re-entrant listener (one that calls `attach` or `retry`) is
// therefore serialized by the language runtime rather than by a mutex.

'use strict';

const { KdCode, KylinDriverError } = require('./errors');
const { StatusKind } = require('./client');

/** The four UI states of the status card (ui_design §4.6). */
const StorageUiStatus = Object.freeze({
    IDLE: 'idle',
    SYNCING: 'syncing',
    PROBLEM: 'problem',
    SIGN_IN_NEEDED: 'sign_in_needed',
});

function snapshot(values) {
    return {
        status: values.status || StorageUiStatus.IDLE,
        targetName: values.targetName === undefined ? null : values.targetName,
        pending: values.pending === undefined ? 0 : values.pending,
        detail: values.detail === undefined ? null : values.detail,
        diagnostic: values.diagnostic === undefined ? null : values.diagnostic,
        /** Epoch milliseconds of the last event that ended a pass, or null. */
        lastSyncTimeMs: values.lastSyncTimeMs === undefined ? null : values.lastSyncTimeMs,
        /** The privacy lock glyph is on (§4.5 / §4.6). */
        vaultOn: values.vaultOn === true,
    };
}

/**
 * Plain §4.6 wording for a core failure. The core's own message (URLs, "access
 * token expired", …) is technical, so it never reaches the card's headline or
 * subtitle — only `snapshot.diagnostic`.
 *
 * `rawKind` and `code` are the wire values from `kd_status_event`, so a newer
 * core's codes still map to a sentence instead of a lookup failure.
 */
function plainStatusDetail(rawKind, code) {
    if (rawKind === StatusKind.AUTH_REQUIRED || code === KdCode.AUTH_REQUIRED) {
        return 'Please sign in again.';
    }
    switch (code) {
        case KdCode.NETWORK:
            return "Couldn't reach the drive.";
        case KdCode.STORAGE:
            return "Couldn't save on this device.";
        case KdCode.VAULT:
            return 'Your privacy passphrase is needed.';
        case KdCode.QUEUE_FULL:
            return "This device is busy. We'll retry shortly.";
        default:
            return "Something went wrong. We'll try again.";
    }
}

/**
 * Maps one event to a card state. An unknown future kind folds into PROBLEM
 * rather than silently disappearing.
 */
function uiStatusFor(event) {
    // An auth failure is a sign-in problem whichever kind carries it: the queue
    // flush reports it as `error` with KD_E_AUTH_REQUIRED.
    if (event.errorCode === KdCode.AUTH_REQUIRED) {
        return StorageUiStatus.SIGN_IN_NEEDED;
    }
    switch (event.rawKind) {
        case StatusKind.IDLE:
            return StorageUiStatus.IDLE;
        case StatusKind.SYNCING:
        case StatusKind.PROGRESS:
            return StorageUiStatus.SYNCING;
        case StatusKind.ERROR:
            return StorageUiStatus.PROBLEM;
        case StatusKind.AUTH_REQUIRED:
            return StorageUiStatus.SIGN_IN_NEEDED;
        default:
            return StorageUiStatus.PROBLEM;
    }
}

class StorageStatusController {
    constructor(options = {}) {
        this._snapshot = snapshot(options.initial || {});
        this._listeners = [];
        /** The app-supplied "Try again" action (typically a sync pass). */
        this.onRetry = options.onRetry || null;
        /**
         * The app-supplied "Sign in" action (OAuth start/complete). Kept separate
         * from `onRetry`: signing in and retrying are different actions, and a
         * sync pass can only fail again with `auth_required`.
         */
        this.onSignIn = options.onSignIn || null;
        this._client = null;
        this._subscribed = false;
    }

    /** The state to render. Always readable; snapshots are replaced, not mutated. */
    get snapshot() {
        return this._snapshot;
    }

    /** Receives every published snapshot, on the event loop. */
    addListener(listener) {
        if (typeof listener !== 'function') {
            throw new Error('addListener needs a function');
        }
        this._listeners.push(listener);
        return listener;
    }

    removeListener(listener) {
        const index = this._listeners.indexOf(listener);
        if (index >= 0) {
            this._listeners.splice(index, 1);
        }
    }

    /**
     * Subscribes to `client` and seeds from the event the hub retained.
     *
     * One controller holds at most one subscription: attaching to a second client
     * without releasing the first leaves the first delivering into this
     * controller until it is closed, and no later detach could undo that.
     */
    attach(client, options = {}) {
        this.releaseSubscription();
        this._client = client;
        if (options.onRetry !== undefined) {
            this.onRetry = options.onRetry || null;
        }
        if (options.onSignIn !== undefined) {
            this.onSignIn = options.onSignIn || null;
        }
        if (typeof options.targetName === 'string') {
            this.setTargetName(options.targetName);
        }
        client.onStatus((event) => this.applyEvent(event));
        this._subscribed = true;
        this.publishFor(client.lastStatus());
    }

    /**
     * Publishes the snapshot `client` is in right after an attach: the retained
     * event when there is one worth showing, otherwise a clean idle baseline.
     *
     * The baseline has to be published, not only written into the field. Every
     * other setter publishes, and the documented host pattern renders the last
     * snapshot its listener received, so a re-bind would otherwise keep showing
     * the previous client's headline and stale error line until this client fired
     * its first event — a whole periodic pass away, or never.
     */
    publishFor(retained) {
        if (retained !== null && retained !== undefined && retained.rawKind !== StatusKind.IDLE) {
            this.applyRetained(retained);
            return;
        }
        this._commit(
            snapshot({
                status: StorageUiStatus.IDLE,
                targetName: this._snapshot.targetName,
                pending: 0,
                // No lastSyncTimeMs either: whichever pass produced that stamp
                // belonged to the client this card was showing before.
                vaultOn: this._snapshot.vaultOn,
            }),
        );
    }

    /** Seeds from the hub's retained event. `null` and idle need no work. */
    applyRetained(event) {
        if (event === null || event === undefined) {
            return;
        }
        if (event.rawKind === StatusKind.IDLE) {
            return;
        }
        this.applyEvent(event);
    }

    /** Applies one decoded event and publishes the resulting snapshot. */
    applyEvent(event) {
        const ui = uiStatusFor(event);
        const errorish = ui === StorageUiStatus.PROBLEM || ui === StorageUiStatus.SIGN_IN_NEEDED;
        const current = this._snapshot;
        // A fresh snapshot rather than a field patch: a stale error detail must
        // not survive the card returning to idle or syncing.
        const next = snapshot({
            status: ui,
            targetName: current.targetName,
            pending: event.pending,
            detail: errorish ? plainStatusDetail(event.rawKind, event.errorCode) : null,
            diagnostic: errorish && event.message ? event.message : null,
            lastSyncTimeMs: ui === StorageUiStatus.IDLE ? Date.now() : current.lastSyncTimeMs,
            vaultOn: current.vaultOn,
        });
        this._commit(next);
    }

    /** Reflects the privacy-lock state in the card's lock glyph. */
    setVaultOn(enabled) {
        if (this._snapshot.vaultOn === enabled) {
            return;
        }
        const current = this._snapshot;
        this._commit(snapshot({ ...current, vaultOn: enabled }));
    }

    /** Sets the "Saved to <name>" label (the chooser or a commit updates this). */
    setTargetName(name) {
        if (this._snapshot.targetName === name) {
            return;
        }
        const current = this._snapshot;
        this._commit(snapshot({ ...current, targetName: name }));
    }

    /**
     * Runs the app-supplied retry. A failing retry reverts the card to the
     * problem state instead of wedging it on "Syncing…" forever, and the plain
     * wording is derived from the typed code.
     */
    retry() {
        const action = this.onRetry;
        if (typeof action !== 'function') {
            return;
        }
        const current = this._snapshot;
        // A retry must not keep showing the previous error text or count under a
        // "Syncing…" headline.
        this._commit(
            snapshot({
                status: StorageUiStatus.SYNCING,
                targetName: current.targetName,
                pending: current.pending,
                lastSyncTimeMs: current.lastSyncTimeMs,
                vaultOn: current.vaultOn,
            }),
        );
        try {
            action();
        } catch (error) {
            const failed = this._snapshot;
            if (error instanceof KylinDriverError) {
                this._commit(
                    snapshot({
                        status: StorageUiStatus.PROBLEM,
                        targetName: failed.targetName,
                        pending: failed.pending,
                        detail: plainStatusDetail(StatusKind.ERROR, error.rawCode),
                        diagnostic: error.coreMessage || error.message,
                        lastSyncTimeMs: failed.lastSyncTimeMs,
                        vaultOn: failed.vaultOn,
                    }),
                );
            } else {
                this._commit(
                    snapshot({
                        status: StorageUiStatus.PROBLEM,
                        targetName: failed.targetName,
                        pending: failed.pending,
                        detail: plainStatusDetail(StatusKind.ERROR, -1),
                        diagnostic: String(error && error.message ? error.message : error),
                        lastSyncTimeMs: failed.lastSyncTimeMs,
                        vaultOn: failed.vaultOn,
                    }),
                );
            }
        }
    }

    /**
     * Unsubscribes from the attached client, so no further event reaches a
     * listener. The stop is go-forward rather than a barrier: the core clones the
     * sink before calling it and does not wait for an in-flight callback, so an
     * event whose pass had already started can still be queued. The shim drops
     * those, and the native trampoline lives until the client is closed — the
     * only point at which the core can no longer call it.
     */
    detach() {
        this.releaseSubscription();
    }

    releaseSubscription() {
        if (this._client === null) {
            return;
        }
        const client = this._client;
        this._client = null;
        this._subscribed = false;
        if (!this._isClosed(client)) {
            client.offStatus();
        }
    }

    /**
     * The only way state leaves this controller: the field is assigned before
     * listeners run, so `controller.snapshot` inside a listener is the snapshot
     * being delivered — the ordering a SwiftUI or Compose binding also has.
     */
    _commit(next) {
        this._snapshot = next;
        publish(this, next);
    }

    _isClosed(client) {
        // A client that is already closed has joined its worker and released the
        // sink; asking it to unsubscribe would only throw.
        return client._closed === true;
    }
}

/**
 * Delivers one snapshot to every listener.
 *
 * Listeners are copied before the loop: a listener that removes itself (a common
 * "render once" host) would otherwise shift the array under the iteration.
 */
function publish(controller, next) {
    for (const listener of controller._listeners.slice()) {
        listener(next);
    }
}

module.exports = {
    StorageUiStatus,
    StorageStatusController,
    plainStatusDetail,
    uiStatusFor,
    snapshot,
};
