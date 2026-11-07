/*
 * Hypium suite: run the shared corpus in-process and assert every non-skip case
 * passes.
 *
 * This is the self-test path documented in README.md. It needs the same host
 * settings as the UI (see `config.ets`), i.e. a reachable
 * `python test/e2e/sample_stub.py`; configure
 * KYLINDRIVER_E2E_STUB / KYLINDRIVER_E2E_CONTROL in the `kylindriver_e2e`
 * preferences (or AppStorage) before launching the test. Like the UI run, it
 * also writes the report into the app sandbox so `hdc file recv` can collect it.
 */

import { describe, expect, it } from '@ohos/hypium';
import abilityDelegatorRegistry from '@ohos.app.ability.abilityDelegatorRegistry';
import common from '@ohos.app.ability.common';
import { readOptions } from '../../../main/ets/e2e/config';
import { runCorpus } from '../../../main/ets/e2e/e2e_runner';
import { logSummary, writeReport } from '../../../main/ets/e2e/report';
import type { CaseResult, E2EReportDocument } from '../../../main/ets/e2e/report';

const EXPECTED_CASES: number = 31;

export default function e2eTest(): void {
  describe('KylinDriverE2E', () => {
    it('sharedCorpus', 0, async (done: Function) => {
      try {
        const context: common.Context =
          abilityDelegatorRegistry.getAbilityDelegator().getAppContext();
        const options = readOptions(context);
        const report: E2EReportDocument = await runCorpus(options);

        // The report is the artifact a human diffs against the other wrappers.
        const path: string = writeReport(options.filesDir, report);
        logSummary(report, path);
        expect(path.length > 0).assertTrue();

        expect(report.cases.length).assertEqual(EXPECTED_CASES);
        expect(report.cases[0].id).assertEqual('XLANG-PUT-1');
        expect(report.cases[EXPECTED_CASES - 1].id).assertEqual('XE-20');
        expect(report.abi_version).assertEqual(256);

        // Every case that was not explicitly skipped must have passed. Joining
        // the failures into one string makes a red run readable in one glance.
        let failures: string = '';
        let skipped: number = 0;
        for (let index = 0; index < report.cases.length; index++) {
          const entry: CaseResult = report.cases[index];
          if (entry.status === 'skip') {
            skipped++;
            continue;
          }
          if (entry.status !== 'pass') {
            failures += entry.id + ' [' + entry.status + '] ' + entry.detail + '\n';
          }
        }
        expect(failures).assertEqual('');
        // XE-09 (no caller-supplied capacity) and XE-20 (no child process) are
        // the two cases the ArkTS facade cannot reach; see e2e_runner.ets.
        expect(skipped).assertEqual(2);
        done();
      } catch (err) {
        expect('suite failed: ' + (err as Error).message).assertEqual('');
        done();
      }
    });
  });
}
