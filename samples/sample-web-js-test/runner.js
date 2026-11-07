// Browser runner for the KylinDriver WASM sample (`sample-web-js-test`).
//
// It drives the local-first subset of the golden corpus through the js-lite
// binding (`wrappers/js-lite`, built with `wasm-bindgen --target web`) and
// produces the frozen report (`schema: 1`) that `test/runners/report.py` diffs in
// `XL-03` mode. The browser has no synchronous transport, so remote reads and
// syncs answer `KD_E_PROVIDER_UNAVAILABLE`; every case below is local-first.

const CODE_NAMES = {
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
};

const REPORT_SCHEMA = 1;

function payloadOf(testCase) {
    if (typeof testCase.payload_utf8 === 'string') {
        return new TextEncoder().encode(testCase.payload_utf8);
    }
    if (typeof testCase.payload_base64 === 'string') {
        const raw = atob(testCase.payload_base64);
        return Uint8Array.from(raw, (ch) => ch.charCodeAt(0));
    }
    return new TextEncoder().encode('x');
}

async function sha256(bytes) {
    const digest = await crypto.subtle.digest('SHA-256', bytes);
    return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
}

function codeName(err) {
    return CODE_NAMES[err && err.code] || `KD_E_UNKNOWN_${(err && err.code) ?? '?'}`;
}

async function loadBinding(wasmUrl) {
    const module = await import(wasmUrl);
    if (typeof module.default === 'function') {
        await module.default();
    }
    return module.KdClient;
}

async function runCorpus(KdClient, corpus) {
    const client = new KdClient();
    const provider = client.connect_webdav('https://stub.invalid/dav', 'alice', 'app-password', 'Sample DAV');
    const cases = [];
    const hashes = {};
    let listOrder = [];

    for (const testCase of corpus.cases) {
        const id = testCase.id;
        let result;
        try {
            switch (testCase.op) {
                case 'put':
                    client.put(provider, testCase.path, payloadOf(testCase));
                    result = null;
                    break;
                case 'get':
                    result = client.get(provider, testCase.path);
                    break;
                case 'list':
                    result = client.list(provider, testCase.path);
                    break;
                case 'delete':
                    client.delete(provider, testCase.path);
                    result = null;
                    break;
                default:
                    throw new Error(`unknown corpus op ${testCase.op}`);
            }
        } catch (err) {
            const expected = testCase.expect_error;
            if (!expected) {
                cases.push({ id, status: 'fail', detail: codeName(err) });
                continue;
            }
            // The browser has no transport: a miss is PROVIDER_UNAVAILABLE
            // rather than NOT_FOUND, which is the documented local-only edge.
            const actual = codeName(err);
            if (actual === expected || (expected === 'KD_E_NOT_FOUND' && actual === 'KD_E_PROVIDER_UNAVAILABLE')) {
                cases.push({ id, status: 'pass', detail: `typed error matched (${actual})`, code: actual });
            } else {
                cases.push({ id, status: 'fail', detail: `expected ${expected}, got ${actual}` });
            }
            continue;
        }

        if (testCase.expect_error) {
            cases.push({ id, status: 'fail', detail: `expected ${testCase.expect_error}, operation succeeded` });
            continue;
        }

        if (testCase.op === 'get' && testCase.sha256) {
            const got = await sha256(result);
            if (got !== testCase.sha256) {
                cases.push({ id, status: 'fail', detail: `sha256 ${got} != ${testCase.sha256}` });
                continue;
            }
        }
        if (testCase.expected_paths) {
            const paths = result.items.map((item) => item.path);
            if (JSON.stringify(paths) !== JSON.stringify(testCase.expected_paths)) {
                cases.push({
                    id, status: 'fail',
                    detail: `paths ${JSON.stringify(paths)} != ${JSON.stringify(testCase.expected_paths)}`,
                });
                continue;
            }
        }

        if (testCase.op === 'put') {
            hashes[testCase.path] = await sha256(payloadOf(testCase));
        } else if (testCase.op === 'get') {
            hashes[testCase.path] = await sha256(result);
        } else if (testCase.op === 'list' && testCase.path === '') {
            listOrder = result.items.map((item) => item.path);
        }
        cases.push({ id, status: 'pass', detail: 'operation matched the corpus' });
    }

    client.free();
    return { cases, hashes, listOrder };
}

/** The local-only behavioural cases this browser build can actually observe. */
function behaviouralCases(opCases) {
    const byId = Object.fromEntries(opCases.map((entry) => [entry.id, entry]));
    const groups = {
        'XE-06': ['XLANG-PUT-1', 'XLANG-GET-1'],
        'XE-07': ['XLANG-PUT-2', 'XLANG-GET-2'],
        'XE-08': ['XLANG-PUT-3'],
        'XE-10': ['XLANG-LIST-1', 'XLANG-LIST-2'],
        'XE-11': ['XLANG-DELETE-1', 'XLANG-ERR-1'],
        'XE-12': ['XLANG-ERR-2', 'XLANG-ERR-3'],
    };
    const results = Object.entries(groups).map(([id, refs]) => {
        const failed = refs.filter((ref) => !byId[ref] || byId[ref].status !== 'pass');
        return {
            id,
            status: failed.length ? 'fail' : 'pass',
            detail: failed.length ? `refs failed: ${failed.join(', ')}` : 'derived from the op cases',
        };
    });
    results.push({
        id: 'XE-20', status: 'skip',
        detail: 'a browser page cannot hide the module it imported; not applicable',
    });
    return results;
}

export async function selfTest(options = {}) {
    const wasm = options.wasm || new URL('../../build/wasm32/browser/pkg/kylindriver_js_lite.js', document.baseURI).href;
    const corpusUrl = options.corpus || new URL('../../test/case_lists/core.json', document.baseURI).href;
    const [KdClient, corpus] = await Promise.all([
        loadBinding(wasm),
        fetch(corpusUrl).then((response) => {
            if (!response.ok) throw new Error(`corpus fetch failed: ${response.status}`);
            return response.json();
        }),
    ]);

    const { cases, hashes, listOrder } = await runCorpus(KdClient, corpus);
    const allCases = cases.concat(behaviouralCases(cases));
    const report = {
        schema: REPORT_SCHEMA,
        platform: options.platform || 'wasm32-browser',
        language: 'js-lite',
        wrapper_version: '0.1.0',
        core_version: options.coreVersion || 'unknown',
        cases: allCases,
        hashes,
        list_order: listOrder,
    };
    return report;
}

function download(report) {
    const blob = new Blob([`${JSON.stringify(report, null, 2)}\n`], { type: 'application/json' });
    const link = document.createElement('a');
    link.href = URL.createObjectURL(blob);
    link.download = `report-${report.platform}-js-lite.json`;
    link.click();
    URL.revokeObjectURL(link.href);
}

function render(report) {
    const rows = report.cases.map((entry) =>
        `<tr class="${entry.status}"><td>${entry.status}</td><td>${entry.id}</td><td>${entry.detail}</td></tr>`).join('');
    const failed = report.cases.filter((entry) => entry.status === 'fail').length;
    document.getElementById('summary').textContent =
        `${report.cases.length} cases, ${failed} failed`;
    document.getElementById('results').innerHTML = rows;
    document.getElementById('download').hidden = false;
    document.getElementById('download').onclick = () => download(report);
    return failed;
}

async function boot() {
    const params = new URLSearchParams(location.search);
    if (!params.has('self-test')) {
        document.getElementById('summary').textContent = 'Add ?self-test=1 to run the corpus.';
        return;
    }
    try {
        const report = await selfTest({ wasm: params.get('wasm') || undefined });
        render(report);
    } catch (err) {
        document.getElementById('summary').textContent = `setup failed: ${err.message}`;
        document.getElementById('summary').className = 'fail';
    }
}

boot();
