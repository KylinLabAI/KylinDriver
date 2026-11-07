/*
 * The frozen E2E report document and its writer.
 *
 * The shape is `test/runners/report.py`'s schema `1`, the same document the
 * Java, Dart, Swift, C and Rust runners write:
 *
 *   schema, platform, language, wrapper_version, core_version, abi_version,
 *   generated_at, cases, hashes, list_order, error_codes
 *
 * `hashes` and `error_codes` are kept as ordered arrays internally (ArkTS has
 * no `Record`), then emitted as JSON objects with sorted keys. Pretty-printing
 * matches Python's `json.dumps(indent=2, ensure_ascii=False)`: two spaces,
 * non-ASCII preserved, trailing newline.
 */

import fs from '@ohos.file.fs';
import hilog from '@ohos.hilog';

const DOMAIN: number = 0x0001;
const TAG: string = 'KylinE2E';

/** The report schema version pinned by `test/runners/report.py`. */
export const REPORT_SCHEMA_VERSION: number = 1;

/** One case verdict. `code` is omitted from JSON when absent. */
export interface CaseResult {
  id: string;
  status: string;
  detail: string;
  code?: string;
}

/** One content digest, keyed by path. */
export interface HashEntry {
  path: string;
  digest: string;
}

/** One static error message, keyed by `KD_*` name. */
export interface ErrorCodeEntry {
  name: string;
  text: string;
}

/** The document as it is written to disk. */
export interface E2EReportDocument {
  schema: number;
  platform: string;
  language: string;
  wrapper_version: string;
  core_version: string;
  abi_version: number;
  generated_at: string;
  cases: CaseResult[];
  hashes: HashEntry[];
  list_order: string[];
  error_codes: ErrorCodeEntry[];
}

function escapeString(text: string): string {
  let out: string = '"';
  for (let index = 0; index < text.length; index++) {
    const ch: string = text.charAt(index);
    switch (ch) {
      case '"':
        out += '\\"';
        break;
      case '\\':
        out += '\\\\';
        break;
      case '\n':
        out += '\\n';
        break;
      case '\r':
        out += '\\r';
        break;
      case '\t':
        out += '\\t';
        break;
      default: {
        const code: number = text.charCodeAt(index);
        if (code < 0x20) {
          out += '\\u' + code.toString(16).padStart(4, '0');
        } else {
          out += ch;
        }
      }
    }
  }
  return out + '"';
}

function indent(depth: number): string {
  let out: string = '';
  for (let index = 0; index < depth; index++) {
    out += '  ';
  }
  return out;
}

function sortedHashes(entries: HashEntry[]): HashEntry[] {
  const copy: HashEntry[] = entries.slice();
  copy.sort((left: HashEntry, right: HashEntry) => left.path < right.path ? -1 : (left.path > right.path ? 1 : 0));
  return copy;
}

function sortedCodes(entries: ErrorCodeEntry[]): ErrorCodeEntry[] {
  const copy: ErrorCodeEntry[] = entries.slice();
  copy.sort((left: ErrorCodeEntry, right: ErrorCodeEntry) => left.name < right.name ? -1 : (left.name > right.name ? 1 : 0));
  return copy;
}

function encodeCase(entry: CaseResult, depth: number): string {
  const pad: string = indent(depth + 1);
  let out: string = '{\n';
  out += pad + '"id": ' + escapeString(entry.id) + ',\n';
  out += pad + '"status": ' + escapeString(entry.status) + ',\n';
  out += pad + '"detail": ' + escapeString(entry.detail);
  if (entry.code !== undefined && entry.code.length > 0) {
    out += ',\n' + pad + '"code": ' + escapeString(entry.code);
  }
  out += '\n' + indent(depth) + '}';
  return out;
}

/** Serialise the document exactly as `report.py` expects it on disk. */
export function encodeReport(doc: E2EReportDocument): string {
  const hashes: HashEntry[] = sortedHashes(doc.hashes);
  const codes: ErrorCodeEntry[] = sortedCodes(doc.error_codes);

  let out: string = '{\n';
  out += '  "schema": ' + doc.schema.toString() + ',\n';
  out += '  "platform": ' + escapeString(doc.platform) + ',\n';
  out += '  "language": ' + escapeString(doc.language) + ',\n';
  out += '  "wrapper_version": ' + escapeString(doc.wrapper_version) + ',\n';
  out += '  "core_version": ' + escapeString(doc.core_version) + ',\n';
  out += '  "abi_version": ' + doc.abi_version.toString() + ',\n';
  out += '  "generated_at": ' + escapeString(doc.generated_at) + ',\n';

  out += '  "cases": [';
  if (doc.cases.length === 0) {
    out += ']';
  } else {
    out += '\n';
    for (let index = 0; index < doc.cases.length; index++) {
      out += '    ' + encodeCase(doc.cases[index], 2);
      out += index + 1 < doc.cases.length ? ',\n' : '\n';
    }
    out += '  ]';
  }
  out += ',\n';

  out += '  "hashes": {';
  if (hashes.length === 0) {
    out += '}';
  } else {
    out += '\n';
    for (let index = 0; index < hashes.length; index++) {
      out += '    ' + escapeString(hashes[index].path) + ': ' + escapeString(hashes[index].digest);
      out += index + 1 < hashes.length ? ',\n' : '\n';
    }
    out += '  }';
  }
  out += ',\n';

  out += '  "list_order": [';
  if (doc.list_order.length === 0) {
    out += ']';
  } else {
    out += '\n';
    for (let index = 0; index < doc.list_order.length; index++) {
      out += '    ' + escapeString(doc.list_order[index]);
      out += index + 1 < doc.list_order.length ? ',\n' : '\n';
    }
    out += '  ]';
  }
  out += ',\n';

  out += '  "error_codes": {';
  if (codes.length === 0) {
    out += '}';
  } else {
    out += '\n';
    for (let index = 0; index < codes.length; index++) {
      out += '    ' + escapeString(codes[index].name) + ': ' + escapeString(codes[index].text);
      out += index + 1 < codes.length ? ',\n' : '\n';
    }
    out += '  }';
  }
  out += '\n}\n';
  return out;
}

/** The filename every runner uses: `report-<platform>-<language>.json`. */
export function reportFileName(doc: E2EReportDocument): string {
  return 'report-' + doc.platform + '-' + doc.language + '.json';
}

/**
 * Write the report into `<filesDir>/e2e/` and return its absolute sandbox
 * path. `hdc file recv` reads exactly that path.
 */
export function writeReport(filesDir: string, doc: E2EReportDocument): string {
  const directory: string = filesDir + '/e2e';
  if (!fs.accessSync(directory)) {
    fs.mkdirSync(directory, true);
  }
  const path: string = directory + '/' + reportFileName(doc);
  const file = fs.openSync(path, fs.OpenMode.CREATE | fs.OpenMode.READ_WRITE | fs.OpenMode.TRUNC);
  try {
    fs.writeSync(file.fd, encodeReport(doc));
  } finally {
    fs.closeSync(file);
  }
  return path;
}

/** One `hilog` line per run: the terminal-side summary a `hdc hilog` shows. */
export function logSummary(doc: E2EReportDocument, reportPath: string): void {
  let passed: number = 0;
  let failed: number = 0;
  let skipped: number = 0;
  for (let index = 0; index < doc.cases.length; index++) {
    const status: string = doc.cases[index].status;
    if (status === 'pass') {
      passed++;
    } else if (status === 'skip') {
      skipped++;
    } else {
      failed++;
    }
  }
  hilog.info(DOMAIN, TAG,
    'sample %{public}s: %{public}d cases, %{public}d passed, %{public}d skipped, %{public}d failed -> %{public}s',
    doc.language, doc.cases.length, passed, skipped, failed, reportPath);
  for (let index = 0; index < doc.cases.length; index++) {
    const entry: CaseResult = doc.cases[index];
    if (entry.status !== 'pass') {
      hilog.info(DOMAIN, TAG, '%{public}s %{public}s: %{public}s',
        entry.status, entry.id, entry.detail);
    }
  }
}
