/*
 * The sample's only page: a "Run E2E" button, a running indicator and the case
 * list.
 *
 * The corpus is blocking by design (the C ABI has no async twin), so the run is
 * dispatched to TaskPool through `e2e_task.ets`; this page only parses the
 * returned report for display. Host settings come from `config.ets`.
 */

import common from '@ohos.app.ability.common';
import taskpool from '@ohos.taskpool';
import hilog from '@ohos.hilog';
import { readOptions } from '../e2e/config';
import { runCorpusTask } from '../e2e/e2e_task';
import type { TaskResult } from '../e2e/e2e_task';
import type { CaseResult, E2EReportDocument } from '../e2e/report';

const DOMAIN: number = 0x0001;
const TAG: string = 'KylinE2E';

/** One rendered case row. Replacing the array is what re-renders the List. */
class CaseRow {
  id: string;
  status: string;
  detail: string;

  constructor(id: string, status: string, detail: string) {
    this.id = id;
    this.status = status;
    this.detail = detail;
  }
}

@Entry
@Component
struct Index {
  @State running: boolean = false;
  @State rows: CaseRow[] = [];
  @State summary: string = 'Idle. Point the app at the stub, then run the corpus.';
  @State reportPath: string = '';

  private statusColor(status: string): string {
    if (status === 'pass') {
      return '#2E7D32';
    }
    if (status === 'skip') {
      return '#B26A00';
    }
    return '#C62828';
  }

  private async startRun(): Promise<void> {
    if (this.running) {
      return;
    }
    this.running = true;
    this.rows = [];
    this.reportPath = '';
    this.summary = 'Running the corpus...';
    try {
      const context = getContext(this) as common.UIAbilityContext;
      const options = readOptions(context);
      const raw: string = (await taskpool.execute(runCorpusTask, JSON.stringify(options))) as string;
      const result = JSON.parse(raw) as TaskResult;
      if (!result.ok) {
        this.summary = 'Setup failed: ' + result.message;
        hilog.error(DOMAIN, TAG, 'run failed: %{public}s', result.message);
        return;
      }
      const report = JSON.parse(result.reportJson) as E2EReportDocument;
      const rows: CaseRow[] = [];
      let passed: number = 0;
      let skipped: number = 0;
      let failed: number = 0;
      for (let index = 0; index < report.cases.length; index++) {
        const entry: CaseResult = report.cases[index];
        rows.push(new CaseRow(entry.id, entry.status, entry.detail));
        if (entry.status === 'pass') {
          passed++;
        } else if (entry.status === 'skip') {
          skipped++;
        } else {
          failed++;
        }
      }
      this.rows = rows;
      this.reportPath = result.reportPath;
      this.summary = report.cases.length.toString() + ' cases: ' +
        passed.toString() + ' passed, ' + skipped.toString() + ' skipped, ' +
        failed.toString() + ' failed';
      hilog.info(DOMAIN, TAG, '%{public}s', this.summary);
    } catch (err) {
      this.summary = 'Run failed: ' + (err as Error).message;
      hilog.error(DOMAIN, TAG, 'run failed: %{public}s', (err as Error).message);
    } finally {
      this.running = false;
    }
  }

  build() {
    Column() {
      Text('KylinDriver E2E')
        .fontSize(24)
        .fontWeight(FontWeight.Bold)
        .width('100%')
        .textAlign(TextAlign.Start)

      Text('Runs the 11 op cases and XE-01..XE-20 through the ArkTS facade.')
        .fontSize(13)
        .fontColor('#666666')
        .margin({ top: 4, bottom: 12 })
        .width('100%')

      Row() {
        Button(this.running ? 'Running...' : 'Run E2E')
          .enabled(!this.running)
          .onClick(() => {
            this.startRun();
          })
        if (this.running) {
          LoadingProgress()
            .width(28)
            .height(28)
            .margin({ left: 12 })
        }
      }
      .width('100%')

      Text(this.summary)
        .fontSize(14)
        .fontWeight(FontWeight.Medium)
        .width('100%')
        .margin({ top: 12 })

      if (this.reportPath.length > 0) {
        Text('Report: ' + this.reportPath)
          .fontSize(11)
          .fontColor('#666666')
          .width('100%')
          .margin({ top: 4 })
      }

      List({ space: 6 }) {
        ForEach(this.rows, (row: CaseRow) => {
          ListItem() {
            Row() {
              Text(row.id)
                .fontSize(12)
                .fontFamily('monospace')
                .width(86)
              Text(row.status)
                .fontSize(12)
                .fontWeight(FontWeight.Medium)
                .fontColor(this.statusColor(row.status))
                .width(52)
              Text(row.detail)
                .fontSize(12)
                .fontColor('#444444')
                .layoutWeight(1)
                .maxLines(2)
                .textOverflow({ overflow: TextOverflow.Ellipsis })
            }
            .width('100%')
            .padding({ top: 6, bottom: 6 })
          }
        }, (row: CaseRow) => row.id + '|' + row.status)
      }
      .layoutWeight(1)
      .width('100%')
      .margin({ top: 12 })
      .divider({ strokeWidth: 1, color: '#EEEEEE' })
    }
    .width('100%')
    .height('100%')
    .padding(16)
    .alignItems(HorizontalAlign.Start)
  }
}
