/*
 * The TaskPool entry point.
 *
 * `runCorpusTask` is the only thing the UI page hands to `taskpool.execute`:
 * the whole corpus (native calls are blocking by design) runs on a worker so
 * the ArkUI thread keeps rendering the running indicator. The result is a
 * serialised `TaskResult`; the report itself has already been written into the
 * app sandbox by `report.ets` on the worker thread.
 */

import type { E2EOptions } from './config';
import { runCorpus } from './e2e_runner';
import { encodeReport, logSummary, writeReport } from './report';
import type { E2EReportDocument } from './report';

/** What crosses the TaskPool boundary back to the page. */
export interface TaskResult {
  ok: boolean;
  message: string;
  reportPath: string;
  reportJson: string;
}

/**
 * Run the corpus and write its report. Must stay a top-level `@Concurrent`
 * function: TaskPool serialises the single string argument and the string
 * result, so no facade object is ever shared across threads.
 */
@Concurrent
export async function runCorpusTask(optionsJson: string): Promise<string> {
  try {
    const options = JSON.parse(optionsJson) as E2EOptions;
    const document: E2EReportDocument = await runCorpus(options);
    const reportPath: string = writeReport(options.filesDir, document);
    const reportJson: string = encodeReport(document);
    logSummary(document, reportPath);
    const result: TaskResult = {
      ok: true,
      message: 'report written',
      reportPath: reportPath,
      reportJson: reportJson
    };
    return JSON.stringify(result);
  } catch (err) {
    const result: TaskResult = {
      ok: false,
      message: (err as Error).message,
      reportPath: '',
      reportJson: ''
    };
    return JSON.stringify(result);
  }
}
