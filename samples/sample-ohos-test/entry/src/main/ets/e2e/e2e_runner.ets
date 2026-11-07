/*
 * The shared ArkTS corpus runner: the 11 op cases from
 * `test/case_lists/core.json` plus `XE-01` … `XE-20`.
 *
 * It mirrors `samples/e2e/dart/lib/src/e2e_runner.dart` case for case and
 * `samples/e2e/java/.../E2ERunner.java` for semantics, so
 * `test/runners/report.py diff --mode xl01` can prove the ArkTS binding
 * observes exactly what every other language observes.
 *
 * Differences forced by the ArkTS facade (documented per case):
 *  - The facade is the only native surface: raw null C pointers (the null half
 *    of XE-02, XE-12, XE-18) and caller-supplied read capacity (XE-09) do not
 *    exist. Those cases assert the reachable contract and say so in `detail`.
 *  - XE-20 needs a child process with the library hidden; an OHOS app cannot
 *    spawn one, so it is reported as `skip`.
 *  - Host settings come from `config.ets`, not the environment.
 */

import fs from '@ohos.file.fs';
import http from '@ohos.net.http';
import hilog from '@ohos.hilog';
import util from '@ohos.util';
import cryptoFramework from '@ohos.security.cryptoFramework';
import {
  KylinDriverError,
  Provider,
  StorageClient,
  kdCodeName
} from '@kylinlab/kylindriver';
import type { ListPage, StatusEvent } from '@kylinlab/kylindriver';
import type { E2EOptions } from './config';
import type { CaseResult, E2EReportDocument, ErrorCodeEntry, HashEntry } from './report';
import { REPORT_SCHEMA_VERSION } from './report';

const DOMAIN: number = 0x0001;
const TAG: string = 'KylinE2E';

/** The credentials the fixture always accepts (see `test/e2e/sample_stub.py`). */
const KD_USER: string = 'alice';
const KD_PASSWORD: string = 'app-password';

// -- corpus ---------------------------------------------------------------

interface OpCase {
  id: string;
  op: string;
  path?: string;
  payload_utf8?: string;
  payload_base64?: string;
  size?: number;
  sha256?: string;
  expected_paths?: string[];
  expect_error?: string;
}

interface E2ECaseExpect {
  abi_version?: number;
  provider_count?: number;
  /** `XE-03` lists strings; upstream `XE-04` uses the single string `webdav`. */
  available?: string | string[];
  typed_errors?: string[];
  error?: string;
  min_pending?: number;
  event_kinds?: string[];
  codes?: number[];
  exit_code?: number;
}

interface E2ECaseMeta {
  id: string;
  title?: string;
  steps?: string;
  expect?: E2ECaseExpect;
}

interface CorpusE2E {
  version: number;
  local_only: string[];
  cases?: E2ECaseMeta[];
}

interface CorpusDocument {
  schema?: number;
  cases?: OpCase[];
  e2e?: CorpusE2E;
}

/**
 * A verbatim copy of `test/case_lists/core.json`'s `cases`. An OHOS app cannot
 * read the repository at run time; `config.ets` can point at a sandbox copy,
 * and this embedded copy is the default.
 */
const EMBEDDED_OP_CASES: OpCase[] = [
  {
    id: 'XLANG-PUT-1',
    op: 'put',
    path: 'notes/hello.txt',
    payload_utf8: 'hello KylinDriver\n',
    size: 18,
    sha256: '07f7acd87330e8576802ffcd893971921691d22f64f85e8cf523c5f020ccc396'
  },
  {
    id: 'XLANG-PUT-2',
    op: 'put',
    path: '文档/笔记.txt',
    payload_utf8: '你好，KylinDriver\n',
    size: 21,
    sha256: '7b72dce648c9823e971f3eeea3aaddec23383dff8e5ec8d26ba18d8ba305d101'
  },
  {
    id: 'XLANG-PUT-3',
    op: 'put',
    path: 'bin/blob.bin',
    payload_base64: 'AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0+P0BBQkNERUZHSElKS0xNTk9QUVJTVFVWV1hZWltcXV5fYGFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6e3x9fn+AgYKDhIWGh4iJiouMjY6PkJGSk5SVlpeYmZqbnJ2en6ChoqOkpaanqKmqq6ytrq+wsbKztLW2t7i5uru8vb6/wMHCw8TFxsfIycrLzM3Oz9DR0tPU1dbX2Nna29zd3t/g4eLj5OXm5+jp6uvs7e7v8PHy8/T19vf4+fr7/P3+/w==',
    size: 256,
    sha256: '40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880'
  },
  {
    id: 'XLANG-GET-1',
    op: 'get',
    path: 'notes/hello.txt',
    sha256: '07f7acd87330e8576802ffcd893971921691d22f64f85e8cf523c5f020ccc396'
  },
  {
    id: 'XLANG-GET-2',
    op: 'get',
    path: '文档/笔记.txt',
    sha256: '7b72dce648c9823e971f3eeea3aaddec23383dff8e5ec8d26ba18d8ba305d101'
  },
  {
    id: 'XLANG-LIST-1',
    op: 'list',
    path: '',
    expected_paths: ['bin/blob.bin', 'notes/hello.txt', '文档/笔记.txt']
  },
  {
    id: 'XLANG-LIST-2',
    op: 'list',
    path: 'notes',
    expected_paths: ['notes/hello.txt']
  },
  {
    id: 'XLANG-ERR-1',
    op: 'get',
    path: 'missing.txt',
    expect_error: 'KD_E_NOT_FOUND'
  },
  {
    id: 'XLANG-ERR-2',
    op: 'put',
    path: '../escape',
    expect_error: 'KD_E_INVALID_ARG'
  },
  {
    id: 'XLANG-ERR-3',
    op: 'get',
    path: '',
    expect_error: 'KD_E_INVALID_ARG'
  },
  {
    id: 'XLANG-DELETE-1',
    op: 'delete',
    path: 'bin/blob.bin'
  }
];

/** A verbatim copy of `core.json`'s `e2e.cases` metadata. */
const EMBEDDED_E2E_CASES: E2ECaseMeta[] = [
  {
    id: 'XE-01',
    title: 'ABI identity and version',
    steps: 'load the packaged library; kd_version == 0x00000100; every exported symbol resolves; each documented result code maps to a non-empty text',
    expect: { abi_version: 256 }
  },
  {
    id: 'XE-02',
    title: 'Client lifecycle',
    steps: 'kd_client_new creates the data dir; kd_client_free releases it; a null config and a null client free are typed, never fatal'
  },
  {
    id: 'XE-03',
    title: 'Provider chooser',
    steps: 'kd_provider_count is the compiled-in family count; every index reads kind/label/display_name/available; webdav is available',
    expect: { provider_count: 5, available: ['webdav'] }
  },
  {
    id: 'XE-04',
    title: 'Probe reports typed availability',
    steps: "kd_provider_probe('webdav') succeeds; an unknown kind returns a typed code, not a crash",
    expect: { available: 'webdav', typed_errors: ['KD_E_INVALID_ARG', 'KD_E_PROVIDER_UNAVAILABLE'] }
  },
  {
    id: 'XE-05',
    title: 'Connect / disconnect',
    steps: 'connect with verified credentials succeeds; wrong credentials fail with a typed auth code and persist nothing; disconnect succeeds',
    expect: { error: 'KD_E_AUTH_REQUIRED' }
  },
  {
    id: 'XE-06',
    title: 'PUT/GET ASCII',
    steps: 'put and get a small ASCII document; bytes and sha256 match'
  },
  {
    id: 'XE-07',
    title: 'PUT/GET UTF-8',
    steps: 'put and get a UTF-8 path and payload; bytes and sha256 match'
  },
  {
    id: 'XE-08',
    title: 'PUT/GET binary',
    steps: 'put and get binary bytes including 0x00 and 0xFF; sha256 matches'
  },
  {
    id: 'XE-09',
    title: 'Capacity protocol',
    steps: 'get with cap 0 returns BUFFER_TOO_SMALL plus the exact length; exact and padded buffers succeed without padding bytes; a short buffer never truncates'
  },
  {
    id: 'XE-10',
    title: 'List ordering',
    steps: "list('') and list('notes') return the same ordered paths as the corpus"
  },
  {
    id: 'XE-11',
    title: 'Delete and not-found',
    steps: 'delete removes one object; get after delete and get of a missing path are both NOT_FOUND; list no longer contains it'
  },
  {
    id: 'XE-12',
    title: 'Typed invalid input',
    steps: 'path traversal, empty path, null out-pointer and null client are typed INVALID_ARG; the client stays usable afterwards'
  },
  {
    id: 'XE-13',
    title: 'Outage queue and flush',
    steps: 'put during an outage queues locally; after the provider returns, sync flushes and the queue drains',
    expect: { min_pending: 1 }
  },
  {
    id: 'XE-14',
    title: 'Status stream',
    steps: 'subscribe before any event reads NOT_FOUND (null in ArkTS); a sync emits events; unsubscribe stops delivery; the last event stays readable',
    expect: { event_kinds: ['idle', 'syncing'] }
  },
  {
    id: 'XE-15',
    title: 'Vault seals remote bytes',
    steps: 'enable vault, put, remote bytes are ciphertext (no plaintext), get returns exact bytes, disable clears the status'
  },
  {
    id: 'XE-16',
    title: 'Last writer wins',
    steps: 'two clients on one remote: the newer remote marker wins when pulling, in both directions'
  },
  {
    id: 'XE-17',
    title: 'Restart, local-first, durable queue',
    steps: 'after a restart a synced object reads offline; an offline write survives another restart and flushes later'
  },
  {
    id: 'XE-18',
    title: 'Handle lifecycle',
    steps: 'disconnect; free a fresh provider handle without touching configuration; provider_free(null) is safe; the client survives'
  },
  {
    id: 'XE-19',
    title: 'Error text',
    steps: 'kd_error_message is non-empty for every documented code; an unknown code never crashes',
    expect: { codes: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12] }
  },
  {
    id: 'XE-20',
    title: 'No pure-language fallback',
    steps: 'with the native library hidden, a process exits 2 and names the library it looked for; it never reads or writes content',
    expect: { exit_code: 2 }
  }
];

// -- small value types ----------------------------------------------------

/** Raised for a case that ran but did not observe the expected result. */
class CaseFailure extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'CaseFailure';
  }
}

/** Raised when the suite cannot run at all (bad settings, unreadable corpus). */
class SetupFailure extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'SetupFailure';
  }
}

/** One case verdict; `status` is `pass` or `skip` (failures are exceptions). */
class CaseOutcome {
  detail: string;
  code: string;
  status: string;

  constructor(detail: string, code: string, status: string = 'pass') {
    this.detail = detail;
    this.code = code;
    this.status = status;
  }
}

interface ControlResponse {
  status: number;
  body: Uint8Array;
}

interface RequestHeader {
  'Content-Type': string;
}

// -- byte / string helpers ------------------------------------------------

function encodeUtf8(text: string): Uint8Array {
  return new util.TextEncoder().encodeInto(text);
}

function decodeBase64(text: string): Uint8Array {
  return new util.Base64Helper().decodeSync(text);
}

function oneByte(value: number): Uint8Array {
  const bytes = new Uint8Array(1);
  bytes[0] = value;
  return bytes;
}

function bytesEqual(left: Uint8Array | null, right: Uint8Array | null): boolean {
  if (left === null || right === null) {
    return left === right;
  }
  if (left.length !== right.length) {
    return false;
  }
  for (let index = 0; index < left.length; index++) {
    if (left[index] !== right[index]) {
      return false;
    }
  }
  return true;
}

function sameStrings(left: string[], right: string[]): boolean {
  if (left.length !== right.length) {
    return false;
  }
  for (let index = 0; index < left.length; index++) {
    if (left[index] !== right[index]) {
      return false;
    }
  }
  return true;
}

function bytesToHex(bytes: Uint8Array): string {
  let out: string = '';
  for (let index = 0; index < bytes.length; index++) {
    out += bytes[index].toString(16).padStart(2, '0');
  }
  return out;
}

function containsAscii(bytes: Uint8Array, text: string): boolean {
  if (text.length === 0 || bytes.length < text.length) {
    return false;
  }
  for (let start = 0; start + text.length <= bytes.length; start++) {
    let matched: boolean = true;
    for (let offset = 0; offset < text.length; offset++) {
      if (bytes[start + offset] !== text.charCodeAt(offset)) {
        matched = false;
        break;
      }
    }
    if (matched) {
      return true;
    }
  }
  return false;
}

function hex8(value: number): string {
  return (value >>> 0).toString(16).padStart(8, '0');
}

function twoDigits(value: number): string {
  return value < 10 ? '0' + value.toString() : value.toString();
}

function utcTimestamp(date: Date): string {
  return date.getUTCFullYear().toString().padStart(4, '0') + '-' +
    twoDigits(date.getUTCMonth() + 1) + '-' + twoDigits(date.getUTCDate()) + 'T' +
    twoDigits(date.getUTCHours()) + ':' + twoDigits(date.getUTCMinutes()) + ':' +
    twoDigits(date.getUTCSeconds()) + 'Z';
}

function delay(milliseconds: number): Promise<void> {
  return new Promise<void>((resolve) => {
    setTimeout(() => {
      resolve();
    }, milliseconds);
  });
}

async function sha256Hex(data: Uint8Array): Promise<string> {
  const messageDigest = cryptoFramework.createMd('SHA256');
  await messageDigest.update({ data: data });
  const digest = await messageDigest.digest();
  return bytesToHex(digest.data);
}

// -- runner ---------------------------------------------------------------

class Runner {
  private readonly options: E2EOptions;
  private readonly stubUrl: string;
  private readonly controlUrl: string;
  private opCases: OpCase[] = EMBEDDED_OP_CASES;
  private e2eCases: E2ECaseMeta[] = EMBEDDED_E2E_CASES;
  private readonly opCaseById: Map<string, OpCase> = new Map<string, OpCase>();
  private readonly hashes: Map<string, string> = new Map<string, string>();
  private readonly errorCodes: Map<string, string> = new Map<string, string>();
  private listOrder: string[] = [];
  private rootListing: string[] = [];
  private notesListing: string[] = [];
  private scratchRoot: string = '';
  private scratchCounter: number = 0;
  private abiVersion: number = 0;

  constructor(options: E2EOptions) {
    if (options.stubUrl.trim().length === 0 || options.controlUrl.trim().length === 0) {
      throw new SetupFailure(
        'KYLINDRIVER_E2E_STUB and KYLINDRIVER_E2E_CONTROL must point at ' +
        '`python test/e2e/sample_stub.py --json` (set them in the app preferences)');
    }
    this.options = options;
    this.stubUrl = options.stubUrl.trim();
    this.controlUrl = options.controlUrl.trim();
    if (options.credStore !== 'memory') {
      hilog.warn(DOMAIN, TAG,
        'KYLINDRIVER_CRED_STORE is %{public}s, not memory; the core may use the OS credential store',
        options.credStore);
    }
    this.loadCorpus(options.caseList);
    this.prepareScratch();
  }

  /**
   * Use the embedded copy only for an empty value or the literal `embedded`.
   * A configured corpus that exists but cannot be read or parsed is a setup
   * failure: silently switching corpora would hide a broken configuration.
   */
  private loadCorpus(caseList: string): void {
    const configured: string = caseList.trim();
    if (configured.length === 0 || configured === 'embedded') {
      return;
    }
    if (!fs.accessSync(configured)) {
      throw new SetupFailure('case list not found: ' + configured);
    }
    const text: string = this.readCorpus(configured);
    const corpus: CorpusDocument = this.parseCorpus(configured, text);
    const opCases: OpCase[] | undefined = corpus.cases;
    const e2eBlock: CorpusE2E | undefined = corpus.e2e;
    if (opCases === undefined || e2eBlock === undefined ||
      e2eBlock.cases === undefined ||
      opCases.length === 0 || e2eBlock.cases.length === 0) {
      throw new SetupFailure('case list at ' + configured + ' has no cases');
    }
    this.opCases = opCases;
    this.e2eCases = e2eBlock.cases;
    hilog.info(DOMAIN, TAG, 'using corpus %{public}s', configured);
  }

  private readCorpus(path: string): string {
    try {
      return fs.readTextSync(path);
    } catch (err) {
      throw new SetupFailure('case list at ' + path + ' cannot be read: ' + (err as Error).message);
    }
  }

  private parseCorpus(path: string, text: string): CorpusDocument {
    try {
      return JSON.parse(text) as CorpusDocument;
    } catch (err) {
      throw new SetupFailure('case list at ' + path + ' is not valid JSON: ' + (err as Error).message);
    }
  }

  private prepareScratch(): void {
    this.scratchRoot = this.options.filesDir + '/e2e/scratch';
    if (!fs.accessSync(this.scratchRoot)) {
      fs.mkdirSync(this.scratchRoot, true);
    }
    for (let index = 0; index < this.opCases.length; index++) {
      this.opCaseById.set(this.opCases[index].id, this.opCases[index]);
    }
    const root: OpCase = this.requireOpCase('XLANG-LIST-1');
    this.rootListing = root.expected_paths !== undefined ? root.expected_paths.slice() : [];
    const notes: OpCase = this.requireOpCase('XLANG-LIST-2');
    this.notesListing = notes.expected_paths !== undefined ? notes.expected_paths.slice() : [];
  }

  private requireOpCase(id: string): OpCase {
    const entry: OpCase | undefined = this.opCaseById.get(id);
    if (entry === undefined) {
      throw new SetupFailure('case ' + id + ' missing from the corpus');
    }
    return entry;
  }

  // -- report -------------------------------------------------------------

  async buildReport(): Promise<E2EReportDocument> {
    const cases: CaseResult[] = [];
    await this.control('/reset', new Uint8Array(0));

    const client = new StorageClient({ dataDir: this.scratch('op-corpus') });
    let provider: Provider | null = null;
    try {
      this.abiVersion = client.version;
      provider = this.connectStub(client, 'connect');
      const observations: CaseResult[] = await this.runOpCorpus(provider);
      for (let index = 0; index < observations.length; index++) {
        cases.push(observations[index]);
      }
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }

    for (let index = 0; index < this.e2eCases.length; index++) {
      const meta: E2ECaseMeta = this.e2eCases[index];
      await this.control('/reset', new Uint8Array(0));
      try {
        const outcome: CaseOutcome = await this.runE2E(meta.id, meta);
        const entry: CaseResult = {
          id: meta.id,
          status: outcome.status,
          detail: outcome.detail,
          code: outcome.code
        };
        cases.push(entry);
      } catch (err) {
        const failure: CaseResult = {
          id: meta.id,
          status: 'fail',
          detail: (err as Error).message
        };
        cases.push(failure);
      }
    }

    const hashes: HashEntry[] = [];
    this.hashes.forEach((digest: string, path: string) => {
      const entry: HashEntry = { path: path, digest: digest };
      hashes.push(entry);
    });
    const codes: ErrorCodeEntry[] = [];
    this.errorCodes.forEach((text: string, name: string) => {
      const entry: ErrorCodeEntry = { name: name, text: text };
      codes.push(entry);
    });

    return {
      schema: REPORT_SCHEMA_VERSION,
      platform: this.options.platform,
      language: this.options.language,
      wrapper_version: 'n/a',
      core_version: this.options.coreVersion,
      abi_version: this.abiVersion,
      generated_at: utcTimestamp(new Date()),
      cases: cases,
      hashes: hashes,
      list_order: this.listOrder,
      error_codes: codes
    };
  }

  private async runE2E(caseId: string, meta: E2ECaseMeta): Promise<CaseOutcome> {
    if (caseId === 'XE-01') {
      return this.xe01(meta);
    }
    if (caseId === 'XE-02') {
      return this.xe02(meta);
    }
    if (caseId === 'XE-03') {
      return this.xe03(meta);
    }
    if (caseId === 'XE-04') {
      return this.xe04(meta);
    }
    if (caseId === 'XE-05') {
      return this.xe05(meta);
    }
    if (caseId === 'XE-06') {
      return this.storageCase('XLANG-PUT-1', 'XLANG-GET-1');
    }
    if (caseId === 'XE-07') {
      return this.storageCase('XLANG-PUT-2', 'XLANG-GET-2');
    }
    if (caseId === 'XE-08') {
      return this.storageCase('XLANG-PUT-3', 'XLANG-PUT-3');
    }
    if (caseId === 'XE-09') {
      return this.xe09(meta);
    }
    if (caseId === 'XE-10') {
      return this.xe10(meta);
    }
    if (caseId === 'XE-11') {
      return this.xe11(meta);
    }
    if (caseId === 'XE-12') {
      return this.xe12(meta);
    }
    if (caseId === 'XE-13') {
      return this.xe13(meta);
    }
    if (caseId === 'XE-14') {
      return this.xe14(meta);
    }
    if (caseId === 'XE-15') {
      return this.xe15(meta);
    }
    if (caseId === 'XE-16') {
      return this.xe16(meta);
    }
    if (caseId === 'XE-17') {
      return this.xe17(meta);
    }
    if (caseId === 'XE-18') {
      return this.xe18(meta);
    }
    if (caseId === 'XE-19') {
      return this.xe19(meta);
    }
    if (caseId === 'XE-20') {
      return this.xe20(meta);
    }
    throw new SetupFailure('unknown case id ' + caseId);
  }

  // -- op corpus ----------------------------------------------------------

  private async runOpCorpus(provider: Provider): Promise<CaseResult[]> {
    const observations: CaseResult[] = [];
    for (let index = 0; index < this.opCases.length; index++) {
      observations.push(await this.runOpCase(provider, this.opCases[index]));
    }
    return observations;
  }

  private async runOpCase(provider: Provider, entry: OpCase): Promise<CaseResult> {
    const path: string = entry.path !== undefined ? entry.path : '';
    let result: Uint8Array | null = null;
    let paths: string[] | null = null;
    let typed: KylinDriverError | null = null;
    try {
      if (entry.op === 'put') {
        const payload: Uint8Array = this.payloadFor(entry);
        provider.put(path, payload);
        result = payload;
      } else if (entry.op === 'get') {
        result = provider.get(path);
      } else if (entry.op === 'list') {
        paths = this.listPathsOf(provider.list(path));
      } else if (entry.op === 'delete') {
        provider.delete(path);
      } else {
        throw new SetupFailure('unknown op ' + entry.op);
      }
    } catch (err) {
      if (err instanceof KylinDriverError) {
        typed = err;
      } else {
        throw err;
      }
    }

    if (typed !== null) {
      if (entry.expect_error === undefined) {
        throw new CaseFailure('unexpected ' + typed.codeName + ' (' + typed.message + ')');
      }
      if (entry.expect_error !== typed.codeName) {
        throw new CaseFailure('expected ' + entry.expect_error + ', got ' + typed.codeName);
      }
      return { id: entry.id, status: 'pass', detail: 'typed error matched', code: typed.codeName };
    }
    if (entry.expect_error !== undefined) {
      throw new CaseFailure('expected ' + entry.expect_error + ', operation succeeded');
    }

    if (entry.op === 'put' || entry.op === 'get') {
      const digest: string = await sha256Hex(result as Uint8Array);
      if (entry.op === 'get' && entry.sha256 !== undefined && entry.sha256 !== digest) {
        throw new CaseFailure('sha256 ' + digest + ' != ' + entry.sha256);
      }
      this.hashes.set(path, digest);
    } else if (entry.op === 'list') {
      const actual: string[] = paths !== null ? paths : [];
      if (entry.expected_paths !== undefined && !sameStrings(entry.expected_paths, actual)) {
        throw new CaseFailure('paths [' + actual.join(', ') + '] != [' + entry.expected_paths.join(', ') + ']');
      }
      if (path.length === 0) {
        this.listOrder = actual.slice();
      }
    }
    return { id: entry.id, status: 'pass', detail: 'operation matched the corpus' };
  }

  // -- XE cases -----------------------------------------------------------

  private async xe01(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe01');
    try {
      const version: number = client.version;
      this.abiVersion = version;
      const wanted: number = this.expectNumber(meta, 'abi_version');
      if (version !== wanted) {
        throw new CaseFailure('kd_version is 0x' + hex8(version) + ', expected 0x' + hex8(wanted));
      }
      // 0 = KD_OK … 12 = KD_E_INTERNAL, the documented table in errors.ets.
      for (let code: number = 0; code <= 12; code++) {
        const message: string = client.errorMessage(code);
        if (message.length === 0) {
          throw new CaseFailure('kd_error_message(' + code.toString() + ') is empty');
        }
        this.errorCodes.set(kdCodeName(code), message);
      }
      return new CaseOutcome('abi 0x' + hex8(version) + '; 13 documented error texts', 'KD_OK');
    } finally {
      client.close();
    }
  }

  private async xe02(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const directory: string = this.scratch('xe02');
    const client = new StorageClient({ dataDir: directory });
    if (!fs.accessSync(directory)) {
      client.close();
      throw new CaseFailure('kd_client_new did not create the data dir');
    }
    client.close();
    // A repeated close is the ArkTS-safe stand-in for `kd_client_free(NULL)`:
    // the facade must make the second release a no-op instead of double-freeing.
    client.close();

    // An empty dataDir is the ArkTS stand-in for a null config: the value the
    // facade rejects before any handle can reach the core.
    let rejected: boolean = false;
    try {
      const invalid = new StorageClient({ dataDir: '' });
      invalid.close();
    } catch (err) {
      rejected = err instanceof Error;
    }
    if (!rejected) {
      throw new CaseFailure('an empty dataDir was accepted');
    }
    return new CaseOutcome('create/free ok; empty dataDir typed; repeat free safe', 'KD_OK');
  }

  private async xe03(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe03');
    try {
      const rows = client.providers();
      const wanted: number = this.expectNumber(meta, 'provider_count');
      if (rows.length !== wanted) {
        throw new CaseFailure('kd_provider_count is ' + rows.length.toString() + ', expected ' + wanted.toString());
      }
      const kinds: string[] = [];
      for (let index = 0; index < rows.length; index++) {
        const row = rows[index];
        if (row.kind.length === 0 || row.label.length === 0 || row.displayName.length === 0) {
          throw new CaseFailure('provider ' + index.toString() + ' has an empty kind/label/display name');
        }
        kinds.push(row.kind);
        if (row.kind === 'webdav' && !row.available) {
          throw new CaseFailure('webdav is compiled in but reported unavailable');
        }
      }
      const required: string[] = this.expectStrings(meta, 'available');
      for (let index = 0; index < required.length; index++) {
        if (!kinds.includes(required[index])) {
          throw new CaseFailure("required provider '" + required[index] + "' is missing from [" + kinds.join(', ') + ']');
        }
      }
      const sorted: string[] = kinds.slice();
      sorted.sort();
      return new CaseOutcome(rows.length.toString() + ' providers: [' + sorted.join(', ') + ']', 'KD_OK');
    } finally {
      client.close();
    }
  }

  private async xe04(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe04');
    try {
      const probe = client.probe('webdav');
      if (!probe.available) {
        throw new CaseFailure('webdav probe reported unavailable: ' + probe.detail);
      }
      let name: string = '';
      try {
        client.probe('not-a-provider');
      } catch (err) {
        if (err instanceof KylinDriverError) {
          name = err.codeName;
        } else {
          throw err;
        }
      }
      if (name.length === 0) {
        throw new CaseFailure('the unknown provider probe succeeded');
      }
      const typed: string[] = this.expectStrings(meta, 'typed_errors');
      if (!typed.includes(name)) {
        throw new CaseFailure('unknown provider returned ' + name + ', expected one of [' + typed.join(', ') + ']');
      }
      return new CaseOutcome('webdav available; unknown kind -> ' + name, 'KD_OK');
    } finally {
      client.close();
    }
  }

  private async xe05(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe05');
    let provider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(client, 'connect');
      provider = connected;
      connected.disconnect();
      provider = null;

      let wrongName: string = '';
      try {
        const wrong: Provider = client.connect({
          kind: 'webdav',
          label: 'webdav',
          endpoint: this.stubUrl,
          username: KD_USER,
          password: 'wrong-password'
        });
        wrong.close();
      } catch (err) {
        if (err instanceof KylinDriverError) {
          wrongName = err.codeName;
        } else {
          throw err;
        }
      }
      const expected: string = this.expectString(meta, 'error');
      if (wrongName !== expected) {
        throw new CaseFailure('wrong credentials returned ' + wrongName + ', expected ' + expected);
      }
      if (await this.remoteBytes('notes/hello.txt') !== null) {
        throw new CaseFailure('wrong credentials still wrote to the provider');
      }
      provider = this.connectStub(client, 'connect');
      return new CaseOutcome('verified connect/disconnect ok; wrong password typed; nothing persisted', 'KD_OK');
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }
  }

  private async storageCase(putRef: string, shaRef: string): Promise<CaseOutcome> {
    const client = this.newClient('storage-' + putRef.toLowerCase());
    let provider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(client, 'connect');
      provider = connected;
      const digestEntry: OpCase = this.requireOpCase(shaRef);
      const path: string = await this.putAndHash(connected, putRef);
      const got: Uint8Array = this.expectGet(connected, path);
      const expected: OpCase = this.requireOpCase(putRef);
      if (!bytesEqual(got, this.payloadFor(expected))) {
        throw new CaseFailure('roundtrip bytes differ for ' + path);
      }
      const size: number = this.requireSize(expected);
      if (got.length !== size) {
        throw new CaseFailure('get reported ' + got.length.toString() + ' bytes, expected ' + size.toString());
      }
      if (digestEntry.sha256 === undefined || await sha256Hex(got) !== digestEntry.sha256) {
        throw new CaseFailure('sha256 mismatch for ' + path);
      }
      if (!bytesEqual(await this.remoteBytes(path), this.payloadFor(expected))) {
        throw new CaseFailure('provider did not store ' + path + ' byte-identically');
      }
      return new CaseOutcome(path + ': ' + got.length.toString() + ' bytes, sha256 ok', 'KD_OK');
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }
  }

  private async xe09(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe09');
    let provider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(client, 'connect');
      provider = connected;
      const entry: OpCase = this.requireOpCase('XLANG-PUT-1');
      const path: string = await this.putAndHash(connected, 'XLANG-PUT-1');
      const size: number = this.requireSize(entry);
      const got: Uint8Array = this.expectGet(connected, path);
      if (got.length !== size) {
        throw new CaseFailure('exact-capacity read returned ' + got.length.toString() +
          ' bytes, expected ' + size.toString());
      }
      if (!bytesEqual(got, this.payloadFor(entry))) {
        throw new CaseFailure('exact-capacity read was not byte-identical');
      }
      // The ArkTS shim's `get` allocates the buffer itself: there is no way to
      // pass cap 0, an exact-sized buffer, a padded one or a short one, so the
      // BUFFER_TOO_SMALL half of the ABI cannot be observed from ArkTS. The
      // reachable part (no padding, exact length) is asserted above.
      return new CaseOutcome(
        'skip: the ArkTS facade Provider.get has no caller-supplied capacity, so cap 0 / exact / padded / short-buffer reads are unreachable; the exact-size read returned ' +
        size.toString() + ' bytes without padding; desktop Java/Dart cover the protocol',
        'KD_OK',
        'skip');
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }
  }

  private async xe10(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe10');
    let provider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(client, 'connect');
      provider = connected;
      const ids: string[] = ['XLANG-PUT-1', 'XLANG-PUT-2', 'XLANG-PUT-3'];
      for (let index = 0; index < ids.length; index++) {
        await this.putAndHash(connected, ids[index]);
      }
      const paths: string[] = this.listPaths(connected, '');
      if (!sameStrings(paths, this.rootListing)) {
        throw new CaseFailure('root listing is [' + paths.join(', ') + '], expected [' + this.rootListing.join(', ') + ']');
      }
      const notes: string[] = this.listPaths(connected, 'notes');
      if (!sameStrings(notes, this.notesListing)) {
        throw new CaseFailure('notes listing is [' + notes.join(', ') + '], expected [' + this.notesListing.join(', ') + ']');
      }
      this.listOrder = this.rootListing.slice();
      return new CaseOutcome('root [' + this.rootListing.join(', ') + ']; notes [' + this.notesListing.join(', ') + ']', 'KD_OK');
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }
  }

  private async xe11(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe11');
    let provider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(client, 'connect');
      provider = connected;
      const blob: string = this.requirePath('XLANG-DELETE-1');
      const missing: string = this.requirePath('XLANG-ERR-1');
      const ids: string[] = ['XLANG-PUT-1', 'XLANG-PUT-2', 'XLANG-PUT-3'];
      for (let index = 0; index < ids.length; index++) {
        await this.putAndHash(connected, ids[index]);
      }
      this.expectOk(() => connected.delete(blob), 'delete ' + blob);
      await this.waitFor('remote delete ' + blob, async () => (await this.remoteBytes(blob)) === null);
      if (this.errorCodeName(() => connected.get(blob)) !== 'KD_E_NOT_FOUND') {
        throw new CaseFailure('get after delete did not return KD_E_NOT_FOUND');
      }
      if (this.errorCodeName(() => connected.get(missing)) !== 'KD_E_NOT_FOUND') {
        throw new CaseFailure('get missing did not return KD_E_NOT_FOUND');
      }
      if (this.listPaths(connected, '').includes(blob)) {
        throw new CaseFailure('deleted object is still listed');
      }
      return new CaseOutcome('delete ok; post-delete and missing reads NOT_FOUND; list clean', 'KD_E_NOT_FOUND');
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }
  }

  private async xe12(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe12');
    let provider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(client, 'connect');
      provider = connected;
      const traversal: string = this.requirePath('XLANG-ERR-2');
      const emptyPath: string = this.requirePath('XLANG-ERR-3');

      this.expectCodeName(() => connected.put(traversal, oneByte(0x78)), 'KD_E_INVALID_ARG', 'put traversal');
      this.expectCodeName(() => connected.get(emptyPath), 'KD_E_INVALID_ARG', 'get empty path');

      // `null` out-pointers and null client handles do not exist in ArkTS. The
      // equivalent "no live handle" is a closed client: the facade must reject
      // the call before anything reaches the core.
      const staleClient = this.newClient('xe12-stale');
      const staleProvider: Provider = this.connectStub(staleClient, 'connect');
      staleClient.close();
      let refused: boolean = false;
      try {
        staleProvider.get('notes/hello.txt');
      } catch (err) {
        refused = err instanceof Error;
      }
      if (!refused) {
        throw new CaseFailure('a closed client still reached the core');
      }

      const path: string = await this.putAndHash(connected, 'XLANG-PUT-1');
      const expected: OpCase = this.requireOpCase('XLANG-PUT-1');
      const got: Uint8Array = this.expectGet(connected, path);
      if (!bytesEqual(got, this.payloadFor(expected))) {
        throw new CaseFailure('client reuse after typed errors returned the wrong bytes');
      }
      return new CaseOutcome('traversal/empty typed; closed-client call rejected; client still usable', 'KD_E_INVALID_ARG');
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }
  }

  private async xe13(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe13');
    let provider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(client, 'connect');
      provider = connected;
      await this.control('/offline', new Uint8Array(0));
      const entry: OpCase = this.requireOpCase('XLANG-PUT-1');
      const path: string = entry.path !== undefined ? entry.path : '';
      const data: Uint8Array = this.payloadFor(entry);
      this.expectOk(() => connected.put(path, data), 'offline put (queued)');
      const stats = client.queueStats();
      const minPending: number = this.expectNumber(meta, 'min_pending');
      if (stats.pending < minPending) {
        throw new CaseFailure('offline put queued ' + stats.pending.toString() +
          ' writes, expected >=' + minPending.toString());
      }
      await this.control('/online', new Uint8Array(0));
      this.expectOk(() => connected.sync({ restoreProbe: true }), 'kd_sync after reconnect');
      await this.waitFor('queue drain', async () => client.queueStats().pending === 0);
      if (!bytesEqual(await this.remoteBytes(path), data)) {
        throw new CaseFailure('queued write never reached the provider');
      }
      this.hashes.set(path, await sha256Hex(data));
      return new CaseOutcome('queued ' + stats.pending.toString() + ' while offline; flushed after reconnect', 'KD_OK');
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }
  }

  private async xe14(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe14');
    let provider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(client, 'connect');
      provider = connected;
      if (client.lastStatus() !== null) {
        throw new CaseFailure('status_last before events did not return null');
      }
      const events: StatusEvent[] = [];
      client.onStatus((event: StatusEvent) => {
        events.push(event);
      });
      const entry: OpCase = this.requireOpCase('XLANG-PUT-1');
      const path: string = entry.path !== undefined ? entry.path : '';
      this.expectOk(() => connected.put(path, this.payloadFor(entry)), 'put');
      this.expectOk(() => connected.sync(), 'kd_sync');
      await this.waitFor('status events', async () => events.length > 0);

      const expected: string[] = this.expectStrings(meta, 'event_kinds');
      let matched: boolean = false;
      for (let index = 0; index < events.length; index++) {
        if (expected.includes(events[index].kind)) {
          matched = true;
          break;
        }
      }
      if (!matched) {
        throw new CaseFailure('sync emitted no expected status kind [' + expected.join(', ') + ']');
      }
      const last: StatusEvent | null = client.lastStatus();
      if (last === null || !expected.includes(last.kind)) {
        throw new CaseFailure('kd_status_last did not retain a sync lifecycle event');
      }
      client.offStatus();
      const delivered: number = events.length;
      this.expectOk(() => connected.sync(), 'kd_sync after unsubscribe');
      await delay(500);
      if (events.length !== delivered) {
        throw new CaseFailure('events were delivered after unsubscribe');
      }
      return new CaseOutcome('unsubscribe stopped delivery at ' + delivered.toString(), 'KD_OK');
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }
  }

  private async xe15(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe15');
    let provider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(client, 'connect');
      provider = connected;
      if (this.vaultEnabled(connected, 'kd_vault_status before enable')) {
        throw new CaseFailure('vault reported enabled before enable');
      }
      this.expectOk(() => connected.vaultEnable(KD_PASSWORD), 'kd_vault_enable');
      if (!this.vaultEnabled(connected, 'kd_vault_status after enable')) {
        throw new CaseFailure('vault did not report enabled');
      }

      const entry: OpCase = this.requireOpCase('XLANG-PUT-1');
      const path: string = entry.path !== undefined ? entry.path : '';
      const data: Uint8Array = this.payloadFor(entry);
      this.expectOk(() => connected.put(path, data), 'put under vault');
      this.expectOk(() => connected.sync(), 'kd_sync under vault');
      await this.waitFor('sealed upload', async () => (await this.remoteBytes(path)) !== null);
      const remote: Uint8Array | null = await this.remoteBytes(path);
      if (remote === null) {
        throw new CaseFailure('the vault upload never reached the provider');
      }
      if (bytesEqual(remote, data) || containsAscii(remote, 'KylinDriver')) {
        throw new CaseFailure('remote bytes are plaintext while the vault is enabled');
      }

      const got: Uint8Array = this.expectGet(connected, path);
      if (!bytesEqual(got, data)) {
        throw new CaseFailure('vault roundtrip bytes differ');
      }
      this.hashes.set(path, await sha256Hex(got));

      this.expectOk(() => connected.vaultDisable(KD_PASSWORD), 'kd_vault_disable');
      if (this.vaultEnabled(connected, 'kd_vault_status after disable')) {
        throw new CaseFailure('vault still reports enabled after disable');
      }
      await this.syncUntil(connected, 'plaintext upload after disable',
        async () => bytesEqual(await this.remoteBytes(path), data));
      return new CaseOutcome('ciphertext ' + remote.length.toString() +
        ' bytes, roundtrip exact, disable restored plaintext', 'KD_OK');
    } finally {
      if (provider !== null) {
        provider.close();
      }
      client.close();
    }
  }

  private async xe16(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const path: string = 'shared/notes.md';
    const firstData: Uint8Array = encodeUtf8('alpha');
    const secondData: Uint8Array = encodeUtf8('beta');
    const thirdData: Uint8Array = encodeUtf8('gamma');
    const first = new StorageClient({ dataDir: this.scratch('xe16-a') });
    const second = new StorageClient({ dataDir: this.scratch('xe16-b') });
    let providerA: Provider | null = null;
    let providerB: Provider | null = null;
    try {
      const a: Provider = this.connectStub(first, 'connect');
      providerA = a;
      const b: Provider = this.connectStub(second, 'connect');
      providerB = b;

      this.expectOk(() => a.put(path, firstData), 'A put');
      await this.syncUntil(a, "A's upload", async () => bytesEqual(await this.remoteBytes(path), firstData));
      this.expectOk(() => b.put(path, secondData), 'B put');
      await this.syncUntil(b, "B's upload", async () => bytesEqual(await this.remoteBytes(path), secondData));
      await this.syncUntil(a, 'A pull', async () => bytesEqual(a.get(path), secondData));

      this.expectOk(() => a.put(path, thirdData), 'A put 2');
      await this.syncUntil(a, "A's second upload", async () => bytesEqual(await this.remoteBytes(path), thirdData));
      await this.syncUntil(b, 'B pull', async () => bytesEqual(b.get(path), thirdData));
      this.hashes.set(path, await sha256Hex(thirdData));
      return new CaseOutcome('newer marker won in both directions', 'KD_OK');
    } finally {
      if (providerA !== null) {
        providerA.close();
      }
      if (providerB !== null) {
        providerB.close();
      }
      first.close();
      second.close();
    }
  }

  private async xe17(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const directory: string = this.scratch('xe17');
    const entry: OpCase = this.requireOpCase('XLANG-PUT-1');
    const path: string = entry.path !== undefined ? entry.path : '';
    const queuedPath: string = 'notes/queued.txt';
    const data: Uint8Array = this.payloadFor(entry);
    const queued: Uint8Array = encodeUtf8('queued after restart\n');

    const first = new StorageClient({ dataDir: directory });
    let firstProvider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(first, 'initial connect');
      firstProvider = connected;
      this.expectOk(() => connected.put(path, data), 'initial put');
      await this.syncUntil(connected, 'initial sync', async () => bytesEqual(await this.remoteBytes(path), data));
    } finally {
      if (firstProvider !== null) {
        firstProvider.close();
      }
      first.close();
    }

    await this.control('/offline', new Uint8Array(0));
    const second = new StorageClient({ dataDir: directory });
    let secondProvider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(second, 'reconnect while offline');
      secondProvider = connected;
      const got: Uint8Array = this.expectGet(connected, path);
      if (!bytesEqual(got, data)) {
        throw new CaseFailure('offline read after restart did not return the synced bytes');
      }
      this.expectOk(() => connected.put(queuedPath, queued), 'offline put after restart');
      if (second.queueStats().pending < 1) {
        throw new CaseFailure('offline put after restart did not queue');
      }
    } finally {
      if (secondProvider !== null) {
        secondProvider.close();
      }
      second.close();
    }

    await this.control('/online', new Uint8Array(0));
    const third = new StorageClient({ dataDir: directory });
    let thirdProvider: Provider | null = null;
    try {
      const connected: Provider = this.connectStub(third, 'reconnect after recovery');
      thirdProvider = connected;
      await this.syncUntil(connected, 'queue drain after restart', async () =>
        third.queueStats().pending === 0 && bytesEqual(await this.remoteBytes(queuedPath), queued));
      this.hashes.set(queuedPath, await sha256Hex(queued));
      return new CaseOutcome('offline read exact; queued write survived restart and flushed', 'KD_OK');
    } finally {
      if (thirdProvider !== null) {
        thirdProvider.close();
      }
      third.close();
    }
  }

  private async xe18(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe18');
    try {
      const handle: Provider = this.connectStub(client, 'connect');
      this.expectOk(() => handle.disconnect(), 'kd_provider_disconnect');
      const fresh: Provider = this.connectStub(client, 'connect');
      fresh.close();
      // The second close is the ArkTS stand-in for `provider_free(NULL)`.
      fresh.close();
      const count: number = client.providers().length;
      const wanted: number = this.expectNumber(this.e2eCaseById('XE-03'), 'provider_count');
      if (count !== wanted) {
        throw new CaseFailure('provider registry count changed after handle free');
      }
      return new CaseOutcome('disconnect + fresh-free + repeated free safe; client alive', 'KD_OK');
    } finally {
      client.close();
    }
  }

  private async xe19(meta: E2ECaseMeta): Promise<CaseOutcome> {
    const client = this.newClient('xe19');
    try {
      const codes: number[] = this.expectNumbers(meta, 'codes');
      const messages: Map<string, string> = new Map<string, string>();
      for (let index = 0; index < codes.length; index++) {
        const code: number = codes[index];
        const first: string = client.errorMessage(code);
        const second: string = client.errorMessage(code);
        if (first.length === 0) {
          throw new CaseFailure('kd_error_message(' + code.toString() + ') is empty');
        }
        if (first !== second) {
          throw new CaseFailure('kd_error_message(' + code.toString() + ') is not stable');
        }
        messages.set(kdCodeName(code), first);
      }
      // An unknown code must not crash. The facade either returns the core's
      // text or throws a typed error; both are a surviving observation.
      try {
        client.errorMessage(99);
      } catch (err) {
        if (!(err instanceof KylinDriverError)) {
          throw err;
        }
      }
      messages.forEach((text: string, name: string) => {
        this.errorCodes.set(name, text);
      });
      return new CaseOutcome(messages.size.toString() + ' stable texts; unknown code survived', 'KD_OK');
    } finally {
      client.close();
    }
  }

  private async xe20(meta: E2ECaseMeta): Promise<CaseOutcome> {
    // XE-20 starts a child process with the native library hidden and reads its
    // exit status. An OHOS app cannot spawn such a child, and the NAPI module is
    // bound at import time, so the exit-2 contract has no equivalent here.
    return new CaseOutcome(
      'skip: an OHOS app cannot spawn a child process with the native library hidden, and the NAPI module is bound at import; the exit-2 no-fallback contract is covered by the desktop runners',
      'KD_OK',
      'skip');
  }

  // -- helpers ------------------------------------------------------------

  private newClient(name: string): StorageClient {
    return new StorageClient({ dataDir: this.scratch(name) });
  }

  private scratch(name: string): string {
    const directory: string = this.scratchRoot + '/' + name + '-' +
      Date.now().toString() + '-' + this.scratchCounter.toString();
    this.scratchCounter++;
    if (!fs.accessSync(directory)) {
      fs.mkdirSync(directory, true);
    }
    return directory;
  }

  private payloadFor(entry: OpCase): Uint8Array {
    if (entry.payload_utf8 !== undefined) {
      return encodeUtf8(entry.payload_utf8);
    }
    if (entry.payload_base64 !== undefined) {
      return decodeBase64(entry.payload_base64);
    }
    return oneByte(0x78);
  }

  private requireSize(entry: OpCase): number {
    if (entry.size === undefined) {
      throw new SetupFailure('case ' + entry.id + ' has no size');
    }
    return entry.size;
  }

  private requirePath(caseId: string): string {
    const entry: OpCase = this.requireOpCase(caseId);
    if (entry.path === undefined) {
      throw new SetupFailure('case ' + caseId + ' has no path');
    }
    return entry.path;
  }

  private connectStub(client: StorageClient, stage: string): Provider {
    try {
      return client.connect({
        kind: 'webdav',
        label: 'webdav',
        endpoint: this.stubUrl,
        username: KD_USER,
        password: KD_PASSWORD
      });
    } catch (err) {
      if (err instanceof KylinDriverError) {
        throw new CaseFailure(stage + ': ' + err.message);
      }
      throw err;
    }
  }

  private expectOk(action: () => void, what: string): void {
    try {
      action();
    } catch (err) {
      if (err instanceof KylinDriverError) {
        throw new CaseFailure(what + ': expected KD_OK, got ' + err.codeName);
      }
      throw err;
    }
  }

  private expectCodeName(action: () => void, wanted: string, what: string): void {
    const actual: string = this.errorCodeName(action);
    if (actual !== wanted) {
      throw new CaseFailure(what + ': expected ' + wanted + ', got ' + actual);
    }
  }

  private errorCodeName(action: () => void): string {
    try {
      action();
      return 'KD_OK';
    } catch (err) {
      if (err instanceof KylinDriverError) {
        return err.codeName;
      }
      throw err;
    }
  }

  private expectGet(provider: Provider, path: string): Uint8Array {
    try {
      return provider.get(path);
    } catch (err) {
      if (err instanceof KylinDriverError) {
        throw new CaseFailure('get ' + path + ': expected KD_OK, got ' + err.codeName);
      }
      throw err;
    }
  }

  private vaultEnabled(provider: Provider, what: string): boolean {
    try {
      return provider.vaultStatus();
    } catch (err) {
      if (err instanceof KylinDriverError) {
        throw new CaseFailure(what + ': expected KD_OK, got ' + err.codeName);
      }
      throw err;
    }
  }

  private listPaths(provider: Provider, prefix: string): string[] {
    try {
      return this.listPathsOf(provider.list(prefix));
    } catch (err) {
      if (err instanceof KylinDriverError) {
        throw new CaseFailure("kd_list('" + prefix + "'): expected KD_OK, got " + err.codeName);
      }
      throw err;
    }
  }

  private listPathsOf(page: ListPage): string[] {
    const paths: string[] = [];
    if (page.items === undefined) {
      throw new CaseFailure('kd_list returned no items array');
    }
    for (let index = 0; index < page.items.length; index++) {
      paths.push(page.items[index].path);
    }
    return paths;
  }

  private async putAndHash(provider: Provider, caseId: string): Promise<string> {
    const entry: OpCase = this.requireOpCase(caseId);
    const data: Uint8Array = this.payloadFor(entry);
    const path: string = entry.path !== undefined ? entry.path : '';
    this.expectOk(() => provider.put(path, data), 'put ' + path);
    await this.waitFor('remote ' + path, async () => bytesEqual(await this.remoteBytes(path), data));
    this.hashes.set(path, await sha256Hex(data));
    return path;
  }

  private async waitFor(what: string, condition: () => Promise<boolean>, timeoutMs: number = 20000): Promise<void> {
    const deadline: number = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (await condition()) {
        return;
      }
      await delay(200);
    }
    throw new CaseFailure('timed out waiting for ' + what);
  }

  private async syncUntil(provider: Provider, what: string, condition: () => Promise<boolean>): Promise<void> {
    const deadline: number = Date.now() + 30000;
    while (Date.now() < deadline) {
      this.expectOk(() => provider.sync(), 'kd_sync');
      try {
        if (await condition()) {
          return;
        }
      } catch (err) {
        // A just-synced item can briefly read as absent; poll again.
        if (!(err instanceof KylinDriverError)) {
          throw err;
        }
      }
      await delay(200);
    }
    throw new CaseFailure('timed out waiting for ' + what);
  }

  private e2eCaseById(id: string): E2ECaseMeta {
    for (let index = 0; index < this.e2eCases.length; index++) {
      if (this.e2eCases[index].id === id) {
        return this.e2eCases[index];
      }
    }
    throw new SetupFailure('case ' + id + ' missing from the corpus');
  }

  private requireExpect(meta: E2ECaseMeta): E2ECaseExpect {
    if (meta.expect === undefined) {
      throw new SetupFailure('case ' + meta.id + ' has no expect block');
    }
    return meta.expect;
  }

  private expectNumber(meta: E2ECaseMeta, key: string): number {
    const expect: E2ECaseExpect = this.requireExpect(meta);
    let value: number | undefined;
    if (key === 'abi_version') {
      value = expect.abi_version;
    } else if (key === 'provider_count') {
      value = expect.provider_count;
    } else if (key === 'min_pending') {
      value = expect.min_pending;
    } else if (key === 'exit_code') {
      value = expect.exit_code;
    }
    if (value === undefined) {
      throw new SetupFailure('case ' + meta.id + ' has no numeric expect.' + key);
    }
    return value;
  }

  private expectString(meta: E2ECaseMeta, key: string): string {
    const expect: E2ECaseExpect = this.requireExpect(meta);
    if (key !== 'error' || expect.error === undefined) {
      throw new SetupFailure('case ' + meta.id + ' has no string expect.' + key);
    }
    return expect.error;
  }

  private expectStrings(meta: E2ECaseMeta, key: string): string[] {
    const expect: E2ECaseExpect = this.requireExpect(meta);
    let value: string[] | undefined;
    if (key === 'available') {
      const available: string | string[] | undefined = expect.available;
      value = typeof available === 'string' ? [available] : available;
    } else if (key === 'typed_errors') {
      value = expect.typed_errors;
    } else if (key === 'event_kinds') {
      value = expect.event_kinds;
    }
    if (value === undefined) {
      throw new SetupFailure('case ' + meta.id + ' has no array expect.' + key);
    }
    return value;
  }

  private expectNumbers(meta: E2ECaseMeta, key: string): number[] {
    const expect: E2ECaseExpect = this.requireExpect(meta);
    if (key !== 'codes' || expect.codes === undefined) {
      throw new SetupFailure('case ' + meta.id + ' has no numeric array expect.' + key);
    }
    return expect.codes;
  }

  // -- control channel ----------------------------------------------------

  private async remoteBytes(path: string): Promise<Uint8Array | null> {
    const response: ControlResponse = await this.controlRaw('/bytes', encodeUtf8(path));
    if (response.status === 404) {
      return null;
    }
    if (response.status !== 200) {
      throw new CaseFailure('control /bytes returned ' + response.status.toString());
    }
    return response.body;
  }

  private async control(route: string, body: Uint8Array): Promise<void> {
    const response: ControlResponse = await this.controlRaw(route, body);
    if (response.status !== 200) {
      throw new CaseFailure('control ' + route + ' returned ' + response.status.toString());
    }
  }

  private async controlRaw(route: string, body: Uint8Array): Promise<ControlResponse> {
    const request = http.createHttp();
    try {
      const header: RequestHeader = { 'Content-Type': 'application/octet-stream' };
      const response = await request.request(this.controlUrl + route, {
        method: http.RequestMethod.POST,
        header: header,
        extraData: toArrayBuffer(body),
        expectDataType: http.HttpDataType.ARRAY_BUFFER,
        connectTimeout: 10000,
        readTimeout: 30000
      });
      const status: number = response.responseCode as number;
      const result: string | Object | ArrayBuffer = response.result;
      let bytes: Uint8Array = new Uint8Array(0);
      if (result instanceof ArrayBuffer) {
        bytes = new Uint8Array(result);
      } else if (typeof result === 'string') {
        bytes = encodeUtf8(result as string);
      }
      return { status: status, body: bytes };
    } catch (err) {
      throw new CaseFailure('control ' + route + ' failed: ' + (err as Error).message);
    } finally {
      request.destroy();
    }
  }
}

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const copy = new Uint8Array(bytes.length);
  copy.set(bytes);
  return copy.buffer;
}

/** Run the whole corpus and return the frozen report document. */
export async function runCorpus(options: E2EOptions): Promise<E2EReportDocument> {
  const runner = new Runner(options);
  return runner.buildReport();
}
