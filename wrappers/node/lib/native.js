// Resolves and loads the two native pieces this wrapper needs.
//
//   1. the N-API addon (native/kylindriver_napi.c, built by build.sh)
//   2. the core library `libkylindriver`, which the addon `dlopen`s at run time
//
// The split mirrors the Python, Dart, Swift and Kotlin wrappers: the addon is
// compiled for one Node ABI, the core is a prebuilt binary a host may swap
// without relinking anything, so no absolute build path is baked into either.
//
// Nothing here calls into the core: `open()` is the only entry point used at
// load time, and a failure is reported as an Error with the searched paths.

'use strict';

const fs = require('fs');
const os = require('os');
const path = require('path');

const PACKAGE_ROOT = path.resolve(__dirname, '..');
const REPO_ROOT = path.resolve(PACKAGE_ROOT, '..', '..');

function coreLibraryNames() {
    if (process.platform === 'win32') {
        return ['kylindriver.dll'];
    }
    if (process.platform === 'darwin') {
        return ['libkylindriver.dylib'];
    }
    return ['libkylindriver.so'];
}

function addonCandidates() {
    // Node uses the same extension on every platform.
    const name = 'kylindriver_napi.node';
    const list = [];
    if (process.env.KYLINDRIVER_NAPI_ADDON) {
        list.push(process.env.KYLINDRIVER_NAPI_ADDON);
    }
    list.push(path.join(PACKAGE_ROOT, 'build', 'napi', name));
    // An extra, unmanaged location: a packager may drop the addon here, and the
    // repo's build script deliberately does not — `test.sh` builds next to the
    // package so a checkout never depends on it.
    list.push(path.join(REPO_ROOT, 'build', 'node', name));
    return list;
}

function coreCandidates() {
    const list = [];
    if (process.env.KYLINDRIVER_LIBRARY) {
        list.push(process.env.KYLINDRIVER_LIBRARY);
    }
    const names = coreLibraryNames();
    for (const profile of ['release', 'debug']) {
        for (const name of names) {
            list.push(path.join(REPO_ROOT, 'target', profile, name));
        }
    }
    const buildRoot = path.join(REPO_ROOT, 'build');
    if (fs.existsSync(buildRoot)) {
        for (const entry of fs.readdirSync(buildRoot).sort()) {
            for (const profile of ['release', 'debug']) {
                for (const name of names) {
                    list.push(path.join(buildRoot, entry, profile, 'lib', name));
                }
            }
            for (const name of names) {
                list.push(path.join(buildRoot, entry, name));
            }
        }
    }
    for (const name of names) {
        list.push(path.join(PACKAGE_ROOT, name));
    }
    return list;
}

function loadAddon() {
    const candidates = addonCandidates();
    for (const candidate of candidates) {
        if (fs.existsSync(candidate)) {
            return { addon: require(candidate), candidate };
        }
    }
    const searched = candidates.map((c) => '  ' + c).join('\n');
    throw new Error(
        'the KylinDriver N-API addon was not found. Build it with ' +
            "'sh wrappers/node/build.sh'.\nsearched:\n" +
            searched,
    );
}

let state = null;

/**
 * Loads the addon and the core once per process and returns
 * `{ addon, addonPath, corePath, version }`.
 *
 * `open()` is idempotent in the shim, but the search runs only once so a second
 * call cannot quietly bind a different core binary than the first one did.
 */
function load() {
    if (state !== null) {
        return state;
    }
    const { addon, candidate: addonPath } = loadAddon();
    const cores = coreCandidates();
    const errors = [];
    for (const corePath of cores) {
        if (!fs.existsSync(corePath)) {
            continue;
        }
        const result = addon.open(corePath);
        if (result.code === 0) {
            state = {
                addon,
                addonPath,
                corePath,
                version: result.version,
            };
            return state;
        }
        errors.push(corePath + ': ' + (result.error || 'code ' + result.code));
    }
    if (errors.length > 0) {
        // A candidate file existed but could not be opened (wrong arch, missing
        // symbol). Report the attempts rather than the empty search list.
        throw new Error(
            'libkylindriver could not be opened:\n' + errors.join('\n'),
        );
    }
    const searched = cores.map((c) => '  ' + c).join('\n');
    throw new Error(
        'libkylindriver was not found. Build it with ' +
            "'python3 scripts/build.py build' or set KYLINDRIVER_LIBRARY.\nsearched:\n" +
            searched,
    );
}

/** True once the core is loaded; cheap enough to call on every entry point. */
function isReady() {
    return state !== null && state.addon.isOpen();
}

/** Where the temp data directory lands when a test does not pass one. */
function tempDataDir(prefix) {
    return fs.mkdtempSync(path.join(os.tmpdir(), prefix || 'kylindriver-'));
}

module.exports = { load, isReady, loadAddon, coreCandidates, addonCandidates, tempDataDir };
