// Shared Node runner for the KylinDriver sample apps (`sample-*-node-test`).
//
// It drives the golden cross-language corpus (`test/case_lists/core.json`)
// through the Node binding (`wrappers/node`) and writes the frozen E2E report
// consumed by `test/runners/report.py` (`XL-01` … `XL-04`). The WebDAV provider
// is the shared fixture hosted by `test/e2e/sample_stub.py`, so the Node lane
// observes exactly the remote behaviour the native samples do.
//
//   node test/e2e/sample_stub.py --json   (no: that is Python; keep it running)
//   KYLINDRIVER_E2E_STUB=<dav_url> node runner.js --self-test --report <path>
//
// Exit codes: 0 pass, 1 a case failed, 2 setup failed.

'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const REPO = path.resolve(__dirname, '..', '..', '..');
const CORPUS = path.join(REPO, 'test', 'case_lists', 'core.json');
const REPORT_SCHEMA = 1;
const kd = require(path.join(REPO, 'wrappers', 'node'));

function platformSlug() {
    const arch = process.arch === 'arm64' ? 'arm64' : 'x64';
    if (process.platform === 'win32') return `windows-${arch}`;
    if (process.platform === 'darwin') return `darwin-${arch}`;
    return `linux-${arch}`;
}

function argument(argv, flag) {
    const index = argv.indexOf(flag);
    return index >= 0 && index + 1 < argv.length ? argv[index + 1] : '';
}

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

function runCase(provider, testCase) {
    switch (testCase.op) {
        case 'put':
            provider.put(testCase.path, payloadOf(testCase));
            return null;
        case 'get':
            return provider.get(testCase.path);
        case 'list':
            return provider.list(testCase.path);
        case 'delete':
            provider.delete(testCase.path);
            return null;
        default:
            throw new Error(`unknown corpus op ${testCase.op}`);
    }
}

function collect(provider, corpus) {
    const cases = [];
    const hashes = {};
    let listOrder = [];

    for (const testCase of corpus.cases) {
        const caseId = testCase.id;
        let result;
        try {
            result = runCase(provider, testCase);
        } catch (err) {
            const expected = testCase.expect_error;
            if (!expected) {
                cases.push({ id: caseId, status: 'fail', detail: err.message });
                continue;
            }
            if (err.codeName !== expected) {
                cases.push({
                    id: caseId, status: 'fail',
                    detail: `expected ${expected}, got ${err.codeName}`,
                });
                continue;
            }
            cases.push({
                id: caseId, status: 'pass', detail: 'typed error matched', code: err.codeName,
            });
            continue;
        }

        if (testCase.expect_error) {
            cases.push({
                id: caseId, status: 'fail',
                detail: `expected ${testCase.expect_error}, operation succeeded`,
            });
            continue;
        }

        if (testCase.op === 'get' && testCase.sha256) {
            const digest = sha256(result);
            if (digest !== testCase.sha256) {
                cases.push({
                    id: caseId, status: 'fail',
                    detail: `sha256 ${digest} != ${testCase.sha256}`,
                });
                continue;
            }
        }
        if (testCase.expected_paths) {
            const paths = result.items.map((item) => item.path);
            if (JSON.stringify(paths) !== JSON.stringify(testCase.expected_paths)) {
                cases.push({
                    id: caseId, status: 'fail',
                    detail: `paths ${JSON.stringify(paths)} != ${JSON.stringify(testCase.expected_paths)}`,
                });
                continue;
            }
        }

        if (testCase.op === 'put') {
            hashes[testCase.path] = sha256(payloadOf(testCase));
        } else if (testCase.op === 'get') {
            hashes[testCase.path] = sha256(result);
        } else if (testCase.op === 'list' && testCase.path === '') {
            listOrder = result.items.map((item) => item.path);
        }
        cases.push({ id: caseId, status: 'pass', detail: 'operation matched the corpus' });
    }

    return { cases, hashes, listOrder };
}

function errorTextCases(client) {
    const abi = client.version;
    const textCases = [{
        id: 'XE-01',
        status: abi === 0x100 ? 'pass' : 'fail',
        detail: `abi_version=0x${abi.toString(16).padStart(4, '0')}`,
    }];
    const bad = [];
    for (let code = 0; code <= 12; code += 1) {
        if (!client.errorMessage(code)) bad.push(code);
    }
    textCases.push({
        id: 'XE-19', status: bad.length ? 'fail' : 'pass', detail: `codes_without_text=${JSON.stringify(bad)}`,
    });
    return textCases;
}

function writeReport(target, report) {
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, `${JSON.stringify(report, null, 2)}\n`);
}

function main(argv) {
    const dav = process.env.KYLINDRIVER_E2E_STUB || '';
    if (!dav) {
        console.error('KYLINDRIVER_E2E_STUB must point at test/e2e/sample_stub.py --json');
        return 2;
    }

    const platform = argument(argv, '--platform')
        || process.env.KYLINDRIVER_PLATFORM
        || platformSlug();
    const reportPath = argument(argv, '--report')
        || process.env.KYLINDRIVER_REPORT_PATH
        || path.join(REPO, 'build', 'reports', `report-${platform}-node.json`);

    let corpus;
    try {
        corpus = JSON.parse(fs.readFileSync(CORPUS, 'utf8'));
    } catch (err) {
        console.error(`cannot read the corpus: ${err.message}`);
        return 2;
    }

    process.env.KYLINDRIVER_CRED_STORE = process.env.KYLINDRIVER_CRED_STORE || 'memory';
    const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'kylindriver-node-sample-'));

    let client;
    try {
        client = new kd.StorageClient({ dataDir, intervalMs: 0 });
    } catch (err) {
        console.error(`cannot create the client: ${err.message}`);
        return 2;
    }

    let collected;
    try {
        const provider = client.connect({
            kind: 'webdav',
            label: 'Sample DAV',
            endpoint: dav,
            username: 'alice',
            password: 'app-password',
        });
        collected = collect(provider, corpus);
    } catch (err) {
        client.close();
        console.error(`cannot run the corpus: ${err.message}`);
        return 2;
    }
    client.close();

    const cases = collected.cases.concat(errorTextCases(client));
    const failed = cases.filter((entry) => entry.status === 'fail').map((entry) => entry.id);
    const hashes = {};
    for (const key of Object.keys(collected.hashes).sort()) hashes[key] = collected.hashes[key];

    writeReport(reportPath, {
        schema: REPORT_SCHEMA,
        platform,
        language: 'node',
        wrapper_version: process.env.KYLINDRIVER_WRAPPER_VERSION || '0.1.0',
        core_version: process.env.KYLINDRIVER_CORE_VERSION || 'unknown',
        cases,
        hashes,
        list_order: collected.listOrder,
    });

    for (const entry of cases) {
        console.log(`${entry.status.padStart(4)} ${entry.id}: ${entry.detail}`);
    }
    console.log(`report: ${reportPath}`);
    return failed.length ? 1 : 0;
}

process.exitCode = main(process.argv.slice(2));
