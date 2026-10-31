// KylinDriver for Node: a thin wrapper over one C ABI.
//
// The public surface mirrors the other wrappers (Python, Dart, Swift, Kotlin) so
// the same five operations, the same chooser rules and the same status wording
// read the same way in every language. Nothing here decides policy: sync,
// conflict resolution, encryption and the queue all live in the Rust core.

'use strict';

const native = require('./lib/native');
const { StorageClient, Provider, StatusKind, toStatusEvent } = require('./lib/client');
const { KdCode, KdName, KylinDriverError, errorMessage } = require('./lib/errors');
const {
    StorageUiStatus,
    StorageStatusController,
    plainStatusDetail,
    uiStatusFor,
} = require('./lib/status');
const {
    PickProviderModel,
    providerDescriptor,
    providerTitle,
    providerRowText,
} = require('./lib/pick-provider');
const { statusCardText, statusDetailLines, formatSyncTime, lockGlyph } = require('./lib/status-card');

/** The loaded core's `kd_version`, or null before the first client is created. */
function coreVersion() {
    if (!native.isReady()) {
        return null;
    }
    return native.load().version;
}

/** The core library this process resolved, or null before load. */
function corePath() {
    return native.isReady() ? native.load().corePath : null;
}

module.exports = {
    // client + providers
    StorageClient,
    Provider,
    StatusKind,
    toStatusEvent,
    // errors
    KdCode,
    KdName,
    KylinDriverError,
    errorMessage,
    // status binding (headless, ui_design §4.6)
    StorageUiStatus,
    StorageStatusController,
    plainStatusDetail,
    uiStatusFor,
    statusCardText,
    statusDetailLines,
    formatSyncTime,
    lockGlyph,
    // chooser binding (headless, ui_design §4.1)
    PickProviderModel,
    providerDescriptor,
    providerTitle,
    providerRowText,
    // introspection
    coreVersion,
    corePath,
};
