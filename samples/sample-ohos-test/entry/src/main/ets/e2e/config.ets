/*
 * Host settings for the corpus runner.
 *
 * A HarmonyOS app has no process environment, so every `KYLINDRIVER_*` variable
 * the desktop runners read from `System.getenv` / `Platform.environment` is
 * mapped to a preference key of the same name. Values are resolved in this
 * order (first non-empty wins):
 *
 *   1. `AppStorage` - an in-process override, used by tests and by a host that
 *      wants to change settings without persisting them.
 *   2. `preferences` store `kylindriver_e2e` - the persisted value a user sets
 *      through the sample UI or `hdc shell` tooling.
 *   3. the compile-time default below.
 *
 * | Environment variable          | Preference key                  | Default        |
 * |-------------------------------|---------------------------------|----------------|
 * | `KYLINDRIVER_E2E_STUB`        | `KYLINDRIVER_E2E_STUB`          | `''` (required)|
 * | `KYLINDRIVER_E2E_CONTROL`     | `KYLINDRIVER_E2E_CONTROL`       | `''` (required)|
 * | `KYLINDRIVER_CASE_LIST`       | `KYLINDRIVER_CASE_LIST`         | `embedded`     |
 * | `KYLINDRIVER_PLATFORM`        | `KYLINDRIVER_PLATFORM`          | `ohos-arm64`   |
 * | `KYLINDRIVER_SAMPLE_LANGUAGE` | `KYLINDRIVER_SAMPLE_LANGUAGE`   | `arkts`        |
 * | `KYLINDRIVER_CORE_VERSION`    | `KYLINDRIVER_CORE_VERSION`      | `unknown`      |
 * | `KYLINDRIVER_CRED_STORE`      | `KYLINDRIVER_CRED_STORE`        | `memory`       |
 *
 * `embedded` (or an empty value) means "use the corpus compiled into
 * `e2e_runner.ets`". Any other value is treated as a sandbox path and read with
 * `@ohos.file.fs`; if it is missing, unreadable or invalid the runner fails with
 * a setup error instead of falling back.
 */

import preferences from '@ohos.data.preferences';
import common from '@ohos.app.ability.common';
import hilog from '@ohos.hilog';

const DOMAIN: number = 0x0001;
const TAG: string = 'KylinE2E';

/** The preference store this sample owns. */
export const PREF_STORE: string = 'kylindriver_e2e';

export const KEY_STUB: string = 'KYLINDRIVER_E2E_STUB';
export const KEY_CONTROL: string = 'KYLINDRIVER_E2E_CONTROL';
export const KEY_CASE_LIST: string = 'KYLINDRIVER_CASE_LIST';
export const KEY_PLATFORM: string = 'KYLINDRIVER_PLATFORM';
export const KEY_LANGUAGE: string = 'KYLINDRIVER_SAMPLE_LANGUAGE';
export const KEY_CORE_VERSION: string = 'KYLINDRIVER_CORE_VERSION';
export const KEY_CRED_STORE: string = 'KYLINDRIVER_CRED_STORE';

export const DEFAULT_CASE_LIST: string = 'embedded';
export const DEFAULT_PLATFORM: string = 'ohos-arm64';
export const DEFAULT_LANGUAGE: string = 'arkts';
export const DEFAULT_CORE_VERSION: string = 'unknown';
export const DEFAULT_CRED_STORE: string = 'memory';

/** Everything the runner and the report need from the host. */
export interface E2EOptions {
  /** The WebDAV base URL printed by `python test/e2e/sample_stub.py --json`. */
  stubUrl: string;
  /** The loopback control base URL printed by the same command. */
  controlUrl: string;
  /** `embedded`, or an absolute sandbox path to a `core.json` copy. */
  caseList: string;
  /** The `<os>-<arch>` slug the report schema expects. */
  platform: string;
  /** The report's `language` field. */
  language: string;
  /** Recorded verbatim; the ABI does not report a core version string. */
  coreVersion: string;
  /** `memory` keeps the core off an unavailable platform credential store. */
  credStore: string;
  /** The app sandbox directory reports and scratch data live under. */
  filesDir: string;
}

function readSetting(context: common.Context, key: string, fallback: string): string {
  const override: string | undefined = AppStorage.get<string>(key);
  if (override !== undefined && override.length > 0) {
    return override;
  }
  try {
    const store = preferences.getPreferencesSync(context, { name: PREF_STORE });
    const stored: preferences.ValueType = store.getSync(key, fallback);
    if (typeof stored === 'string' && stored.length > 0) {
      return stored;
    }
  } catch (err) {
    // Preferences are an optimisation here, not a requirement: a fresh install
    // or a test context without a data dir must still run with the defaults.
    hilog.warn(DOMAIN, TAG, 'preference %{public}s unreadable: %{public}s', key, (err as Error).message);
  }
  return fallback;
}

/** Resolve the host settings for one run. */
export function readOptions(context: common.Context): E2EOptions {
  const options: E2EOptions = {
    stubUrl: readSetting(context, KEY_STUB, ''),
    controlUrl: readSetting(context, KEY_CONTROL, ''),
    caseList: readSetting(context, KEY_CASE_LIST, DEFAULT_CASE_LIST),
    platform: readSetting(context, KEY_PLATFORM, DEFAULT_PLATFORM),
    language: readSetting(context, KEY_LANGUAGE, DEFAULT_LANGUAGE),
    coreVersion: readSetting(context, KEY_CORE_VERSION, DEFAULT_CORE_VERSION),
    credStore: readSetting(context, KEY_CRED_STORE, DEFAULT_CRED_STORE),
    filesDir: context.filesDir
  };
  return options;
}

/**
 * Persist one setting so the next launch uses it. The sample UI does not edit
 * these yet; the helper exists so a `hdc shell` session or the hypium suite can
 * seed a run without editing source.
 */
export async function writeSetting(context: common.Context, key: string, value: string): Promise<void> {
  const store = await preferences.getPreferences(context, { name: PREF_STORE });
  await store.put(key, value);
  await store.flush();
  AppStorage.setOrCreate<string>(key, value);
}
