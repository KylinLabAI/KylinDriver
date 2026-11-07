/*
 * The single UIAbility of the sample.
 *
 * It only owns the window and publishes `filesDir` through `AppStorage` so the
 * page (and `config.ets`) can place reports and scratch data in the app
 * sandbox without reaching back into the ability.
 */

import UIAbility from '@ohos.app.ability.UIAbility';
import window from '@ohos.window';
import hilog from '@ohos.hilog';
import type Want from '@ohos.app.ability.Want';
import type AbilityConstant from '@ohos.app.ability.AbilityConstant';

const DOMAIN: number = 0x0001;
const TAG: string = 'KylinE2E';

export default class EntryAbility extends UIAbility {
  onCreate(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    // A HarmonyOS app has no process environment, so sandbox paths and the
    // stub endpoints travel through AppStorage / preferences instead. The page
    // reads `filesDir` here and persists the rest itself (see `config.ets`).
    AppStorage.setOrCreate<string>('filesDir', this.context.filesDir);
    hilog.info(DOMAIN, TAG, 'EntryAbility created; filesDir=%{public}s', this.context.filesDir);
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    windowStage.loadContent('pages/Index', (err) => {
      if (err.code !== 0) {
        hilog.error(DOMAIN, TAG, 'loadContent failed: %{public}s', JSON.stringify(err));
      }
    });
  }

  onWindowStageDestroy(): void {
    hilog.info(DOMAIN, TAG, 'window stage destroyed');
  }

  onForeground(): void {
    hilog.info(DOMAIN, TAG, 'foreground');
  }

  onBackground(): void {
    hilog.info(DOMAIN, TAG, 'background');
  }

  onDestroy(): void {
    hilog.info(DOMAIN, TAG, 'destroyed');
  }
}
