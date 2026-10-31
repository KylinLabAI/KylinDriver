// `kd_result` (tech_design §3.8) and the typed error a Node host catches.
//
// The wrapper adds no policy: it turns a non-zero result code into a thrown
// error and keeps the core's static message verbatim. The shim never throws by
// itself, so this is the only place a code becomes a JS value.

'use strict';

const native = require('./native');

/** The documented result codes. Values are the ABI values from `kylindriver.h`. */
const KdCode = Object.freeze({
    OK: 0,
    INVALID_ARG: 1,
    BUFFER_TOO_SMALL: 2,
    NOT_FOUND: 3,
    PROVIDER_UNAVAILABLE: 4,
    AUTH_REQUIRED: 5,
    NETWORK: 6,
    STALE: 7,
    VAULT: 8,
    QUEUE_FULL: 9,
    STORAGE: 10,
    UNSUPPORTED: 11,
    INTERNAL: 12,
});

/** Stable identifiers matching the C macros (`KD_E_NETWORK`, …). */
const KdName = Object.freeze({
    0: 'KD_OK',
    1: 'KD_E_INVALID_ARG',
    2: 'KD_E_BUFFER_TOO_SMALL',
    3: 'KD_E_NOT_FOUND',
    4: 'KD_E_PROVIDER_UNAVAILABLE',
    5: 'KD_E_AUTH_REQUIRED',
    6: 'KD_E_NETWORK',
    7: 'KD_E_STALE',
    8: 'KD_E_VAULT',
    9: 'KD_E_QUEUE_FULL',
    10: 'KD_E_STORAGE',
    11: 'KD_E_UNSUPPORTED',
    12: 'KD_E_INTERNAL',
});

/**
 * A core failure, or a wrapper-level failure to reach the core.
 *
 * `rawCode` always holds the value that came back, so a newer core's unknown
 * code still round-trips; `codeName` is `KD_E_UNKNOWN_<n>` in that case rather
 * than a lookup failure.
 */
class KylinDriverError extends Error {
    constructor(rawCode, message, operation) {
        super();
        this.name = 'KylinDriverError';
        this.rawCode = rawCode;
        this.codeName = KdName[rawCode] || `KD_E_UNKNOWN_${rawCode}`;
        this.coreMessage = message || '';
        this.operation = operation || null;
        this.message = this.format();
    }

    format() {
        const where = this.operation ? ` during ${this.operation}` : '';
        return `${this.codeName}${where}: ${this.coreMessage}`;
    }
}

/** The core's own static message for a code, from the loaded library. */
function errorMessage(code) {
    const { addon } = native.load();
    const result = addon.errorMessage(code);
    if (result.code !== KdCode.OK) {
        throw new KylinDriverError(result.code, 'kd_error_message is unavailable', 'error_message');
    }
    return result.message;
}

/**
 * Turns a `{ code, … }` shim result into its payload, or throws.
 *
 * Every call site goes through here, which is what keeps the mapping single:
 * the message comes from the core table, not from a wrapper-side string.
 */
function check(result, operation) {
    if (result === null || result === undefined) {
        throw new KylinDriverError(KdCode.INTERNAL, 'the native shim returned no result', operation);
    }
    if (result.code !== KdCode.OK) {
        let message;
        try {
            message = errorMessage(result.code);
        } catch (err) {
            // The core is unreachable (a failed open, or a shim that predates the
            // code); the shim's own detail line is still worth surfacing.
            message = result.error || err.message;
        }
        throw new KylinDriverError(result.code, result.error || message, operation);
    }
    return result;
}

module.exports = { KdCode, KdName, KylinDriverError, errorMessage, check };
