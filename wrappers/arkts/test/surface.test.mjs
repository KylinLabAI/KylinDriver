// Static conformance suite for the ArkTS wrapper.
//
// There is no OHOS SDK or NAPI host on a desktop CI row, so the runtime tests
// cannot execute here. What can be checked without one is the part that
// actually drifts: the JS surface the shim exports, the ArkTS facade that has to
// call every one of them, the manifests' relative paths, and the CMake wiring.
// Run with `node --test wrappers/arkts/test/*.test.mjs`.
//
// The on-device suite lives in `KylinDriverFacade.test.ets` (hypium); this
// directory is a HAR module rather than an hvigor project, so that suite is run
// from `samples/sample-ohos-test`, which depends on it.

import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const repo = resolve(root, '..', '..');
const srcDir = join(root, 'src', 'main', 'ets');

const SHIM_EXPORTS = [
  'open',
  'isOpen',
  'lastError',
  'errorMessage',
  'clientNew',
  'clientFree',
  'providerCount',
  'providerInfoGet',
  'providerProbe',
  'providerConnect',
  'providerDisconnect',
  'providerFree',
  'oauthStart',
  'oauthComplete',
  'put',
  'get',
  'list',
  'remove',
  'sync',
  'queueStats',
  'vaultEnable',
  'vaultDisable',
  'vaultStatus',
  'statusSubscribe',
  'statusUnsubscribe',
  'statusLast'
];

function read(path) {
  return readFileSync(path, 'utf8');
}

/** Comments in the shim are allowed to name Node facilities ("there is no
 *  `node_api.h` here"); only real code is checked for them. */
function stripCComments(text) {
  return text.replace(/\/\*[\s\S]*?\*\//g, ' ').replace(/\/\/[^\n]*/g, ' ');
}

function arktsSources() {
  return readdirSync(srcDir)
    .filter((name) => name.endsWith('.ets'))
    .map((name) => ({ name, text: read(join(srcDir, name)) }));
}

/** The JSON5 files here only use whole-line `//` comments, so a line filter is
 *  enough and avoids a JSON5 dependency. */
function parseJson5(text) {
  const stripped = text
    .split(/\r?\n/)
    .filter((line) => !/^\s*\/\//.test(line))
    .join('\n');
  return JSON.parse(stripped);
}

test('the shim exports the exact JS surface the facade expects', () => {
  const shim = read(join(root, 'native', 'kylindriver_napi.cpp'));
  const found = [...shim.matchAll(/EXPORT\("([A-Za-z0-9_]+)"/g)].map((match) => match[1]);
  assert.deepEqual(found, SHIM_EXPORTS);
});

test('the shim is an OHOS NAPI module, not a Node addon', () => {
  const shim = read(join(root, 'native', 'kylindriver_napi.cpp'));
  const code = stripCComments(shim);
  assert.match(shim, /#include <napi\/native_api\.h>/);
  assert.doesNotMatch(code, /#include <node_api\.h>/);
  assert.doesNotMatch(code, /\bNAPI_MODULE\b/);
  assert.doesNotMatch(code, /\bnode_api\.h\b/);
  assert.doesNotMatch(code, /\bprocess\./);
  assert.doesNotMatch(code, /\brequire\s*\(/);
  assert.match(shim, /"kylindriver_napi"/);
  assert.match(code, /napi_module_register\(&kylindriver_module\)/);
  assert.match(code, /__attribute__\(\(constructor\)\)/);
});

test('the shim bridges status through a threadsafe function', () => {
  const shim = read(join(root, 'native', 'kylindriver_napi.cpp'));
  assert.match(shim, /napi_create_threadsafe_function\(/);
  assert.match(shim, /napi_call_threadsafe_function\(/);
  assert.match(shim, /napi_tsfn_nonblocking/);
  assert.match(shim, /napi_release_threadsafe_function\(tsfn, napi_tsfn_abort\)/);
});

test('the shim uses the two-call buffer protocol for get and list', () => {
  const shim = read(join(root, 'native', 'kylindriver_napi.cpp'));
  assert.match(shim, /code == KD_E_BUFFER_TOO_SMALL && needed > cap/);
  assert.match(shim, /kd_get/);
  assert.match(shim, /kd_list/);
  // ArkTS has no Node Buffer: a document is an ArrayBuffer-backed Uint8Array.
  assert.match(shim, /napi_create_arraybuffer\(/);
  assert.match(shim, /napi_create_typedarray\(env, napi_uint8_array/);
  assert.doesNotMatch(shim, /napi_create_buffer\(/);
});

test('every shim export is reachable from the ArkTS facade', () => {
  const sources = arktsSources();
  const all = sources.map((source) => source.text).join('\n');
  for (const name of SHIM_EXPORTS) {
    assert.match(
      all,
      new RegExp(`\\.${name}\\(`),
      `the facade never calls the shim's ${name}()`
    );
  }
});

test('the public barrel exports the documented surface', () => {
  const barrel = read(join(srcDir, 'index.ets'));
  for (const name of [
    'StorageClient',
    'Provider',
    'KdCode',
    'KylinDriverError',
    'StatusKind',
    'toStatusEvent',
    'coreVersion',
    'corePath'
  ]) {
    assert.match(barrel, new RegExp(`\\b${name}\\b`));
  }
  assert.doesNotMatch(barrel, /\bany\b/);
});

test('the KD_E_* code map covers every ABI value', () => {
  const errors = read(join(srcDir, 'errors.ets'));
  const codes = [
    'KD_OK',
    'KD_E_INVALID_ARG',
    'KD_E_BUFFER_TOO_SMALL',
    'KD_E_NOT_FOUND',
    'KD_E_PROVIDER_UNAVAILABLE',
    'KD_E_AUTH_REQUIRED',
    'KD_E_NETWORK',
    'KD_E_STALE',
    'KD_E_VAULT',
    'KD_E_QUEUE_FULL',
    'KD_E_STORAGE',
    'KD_E_UNSUPPORTED',
    'KD_E_INTERNAL'
  ];
  for (const code of codes) {
    assert.match(errors, new RegExp(`'${code}'`), `${code} is missing from the name map`);
  }
  // 0..12 inclusive: the append-only table in core/local/src/error.rs.
  assert.match(errors, /OK = 0/);
  assert.match(errors, /INTERNAL = 12/);
});

test('every relative import in src/ resolves to a file', () => {
  const files = [
    ...arktsSources(),
    { name: 'libkylindriver_napi.d.ts', text: read(join(srcDir, 'libkylindriver_napi.d.ts')) }
  ];
  for (const source of files) {
    for (const match of source.text.matchAll(/from\s+'(\.[^']+)'/g)) {
      const target = resolve(srcDir, match[1]);
      const candidates = [target, `${target}.ets`, `${target}.d.ts`];
      assert.ok(
        candidates.some((candidate) => existsSync(candidate)),
        `${source.name} imports ${match[1]}, which does not resolve`
      );
    }
  }
});

test('oh-package.json5 points at real files', () => {
  const manifest = parseJson5(read(join(root, 'oh-package.json5')));
  assert.equal(manifest.name, '@kylinlab/kylindriver');
  // One version for the whole repo: the workspace manifest is the authority.
  const coreVersion = /^version = "([^"]+)"/m.exec(
    read(join(repo, 'Cargo.toml')))[1];
  assert.equal(manifest.version, coreVersion);
  assert.equal(manifest.main, 'Index.ets');
  assert.equal(manifest.types, 'Index.ets');
  assert.deepEqual(manifest.dependencies, {});
  assert.ok(existsSync(join(root, manifest.main)), 'main does not exist');
  assert.ok(existsSync(join(root, manifest.types)), 'types does not exist');
});

test('the canonical HAR layout is in place', () => {
  assert.match(read(join(root, 'Index.ets')), /export \* from '\.\/src\/main\/ets\/index'/);
  const mainModule = parseJson5(read(join(root, 'src', 'main', 'module.json5')));
  assert.equal(mainModule.module.type, 'har');
  const testModule = parseJson5(read(join(root, 'src', 'ohosTest', 'module.json5')));
  assert.equal(testModule.module.type, 'feature');
  assert.ok(existsSync(join(root, 'src', 'ohosTest', 'ets', 'test', 'List.test.ets')));
});

test('build-profile.json5 is a stage-mode library target', () => {
  const profile = parseJson5(read(join(root, 'build-profile.json5')));
  assert.equal(profile.apiType, 'stageMode');
  assert.ok(Array.isArray(profile.targets));
  assert.ok(profile.targets.some((target) => target.name === 'default'));
});

test('CMake builds the shim against the OHOS NAPI library and the core slice', () => {
  const native = read(join(root, 'native', 'CMakeLists.txt'));
  assert.match(native, /find_library\(ace_napi libace_napi\.z\.so\)/);
  assert.match(native, /kylindriver_napi\.cpp/);
  assert.match(native, /CXX_STANDARD 17/);
  assert.match(native, /KYLINDRIVER_BUNDLE_DIR/);
  assert.match(native, /NAMES kylindriver/);
  assert.match(native, /OUTPUT_NAME "kylindriver_napi"/);
});

test('the shim declares only real C ABI entry points', () => {
  const shim = read(join(root, 'native', 'kylindriver_napi.cpp'));
  const declared = [...shim.matchAll(/extern "C" [A-Za-z0-9_ *]+ (kd_[a-z_]+)\(/g)].map(
    (match) => match[1]
  );
  // The two exceptions the generated header omits but ffi.rs exports.
  for (const symbol of declared) {
    assert.ok(
      ['kd_provider_free', 'kd_status_last'].includes(symbol),
      `${symbol} should come from kylindriver.h, not be declared locally`
    );
  }
});

test('runtime cases are skipped on a host without the OHOS core', (t) => {
  const core = join(root, 'libs', 'arm64-v8a', 'libkylindriver.so');
  if (!existsSync(core)) {
    t.skip('libs/arm64-v8a/libkylindriver.so is absent (expected on a desktop host)');
    return;
  }
  assert.ok(existsSync(join(root, 'libs', 'arm64-v8a', 'libkylindriver_napi.so')));
});
