# KylinDriver OHOS sample — shared E2E corpus

A HarmonyOS Stage-model app (API 12) that runs the **same 31 cases** every other
KylinDriver sample runs — the 11 op cases from `test/case_lists/core.json` plus
`XE-01` … `XE-20` — through the ArkTS facade in `wrappers/arkts`, then writes the
frozen report document `test/runners/report.py` validates and diffs.

The UI is one page: a **Run E2E** button, a running indicator, and a list of
`case id / status / detail`. The corpus runs on a TaskPool worker (the C ABI is
blocking by design), so the page stays responsive.

## Layout

| Path | Purpose |
|------|---------|
| `AppScope/app.json5` | Bundle identity and app label/icon. |
| `build-profile.json5`, `hvigorfile.ts`, `hvigor/hvigor-config.json5`, `oh-package.json5` | Project manifests; the hvigor model version and the local HAR dependency live here. |
| `entry/src/main/ets/e2e/e2e_runner.ets` | The shared corpus and every case implementation. |
| `entry/src/main/ets/e2e/report.ets` | Report model, sorted-key JSON serialisation, sandbox write, `hilog` summary. |
| `entry/src/main/ets/e2e/config.ets` | `AppStorage` / preferences settings with defaults (environment-variable mapping). |
| `entry/src/main/ets/e2e/e2e_task.ets` | The `@Concurrent` TaskPool entry point. |
| `entry/src/main/ets/pages/Index.ets` | The ArkUI page. |
| `entry/src/main/ets/entryability/EntryAbility.ets` | Publishes `filesDir` through `AppStorage`. |
| `entry/src/ohosTest/ets/test/E2E.test.ets` | Hypium self-test: fails unless every non-skip case passes. |
| `entry/src/main/resources/base/profile/network_config.json` | Permits cleartext HTTP to the loopback stub (debug only). |

The media assets `AppScope/resources/base/media/app_icon.png` and
`entry/src/main/resources/base/media/startIcon.png` are solid-colour
placeholders generated for this sample. Replace them with the project's real
launcher icon before signing a release build; the manifests only reference the
resource names, so no code changes are needed. The sample references no other
image, so the two `media/` folders hold no other file.

## Prerequisites

- **DevEco Studio 5.0** (or newer) with the **HarmonyOS NEXT 5.0 / API 12**
  SDK; the project pins `compatibleSdkVersion "5.0.0(12)"`.
- A device or emulator at API 12 with developer mode enabled, plus `hdc`
  (`hdc list targets`).
- The ArkTS wrapper built for `ohos-arm64`. `wrappers/arkts/libs/arm64-v8a/`
  must contain **both** `libkylindriver_napi.so` and `libkylindriver.so`; the
  source tree ships neither. Produce them on an OHOS host and copy them into the
  source dependency:

  ```sh
  python scripts/build.py package --lang arkts --platform ohos-arm64 --allow-cross
  cp build/ohos-arm64/release/pkg/arkts/libs/arm64-v8a/*.so wrappers/arkts/libs/arm64-v8a/
  ```

  The packaging step leaves the slices in
  `build/ohos-arm64/release/pkg/arkts/libs/arm64-v8a/` (the same two files it
  embeds in the `.har`). A source-only HAR builds but fails at first use with a
  typed `KylinDriverError` ("core not bound"), which is the intended no-fallback
  behaviour.
- Python 3 for the local fixture: `python test/e2e/sample_stub.py`.

## Dependency: local source HAR vs packaged `.har`

The project `oh-package.json5` depends on the wrapper folder:

```json5
"dependencies": {
  "@kylinlab/kylindriver": "file:../../wrappers/arkts"
}
```

The path is relative to `samples/sample-ohos-test/`, so it resolves to
`<repo>/wrappers/arkts`. This is the fastest loop while editing the wrapper, but
it needs the two `.so` files copied into `wrappers/arkts/libs/arm64-v8a/` (see
Prerequisites).

To consume the packaged artifact instead, copy the `.har` from `build/dist/`
into `samples/sample-ohos-test/libs/` and change that line to:

```json5
"@kylinlab/kylindriver": "file:./libs/kylindriver-0.1.0-arkts-ohos-arm64.har"
```

Then run `ohpm install` (DevEco does this on sync). Hvigor merges the HAR's
`libs/arm64-v8a/**.so` into the app, so no `module.json5` entry or
`System.loadLibrary` call is needed.

## Point the app at the local stub

Start the fixture from the **repository root** and keep it running:

```sh
python test/e2e/sample_stub.py --json
```

It prints one JSON line with the WebDAV endpoint (`dav_url`, the
`KYLINDRIVER_E2E_STUB` value) and the loopback control URL (`control_url`, the
`KYLINDRIVER_E2E_CONTROL` value). Both are `127.0.0.1` on **different** random
ports. On a physical device, forward both from the host so the device's
loopback reaches them:

```sh
hdc rport tcp:<dav-port> tcp:<dav-port>
hdc rport tcp:<control-port> tcp:<control-port>
```

HarmonyOS apps have **no process environment**, so the `KYLINDRIVER_*`
variables are mapped to preferences / `AppStorage`. `config.ets` documents the
table; the short version:

| Environment variable | Preference / `AppStorage` key | Default |
|---|---|---|
| `KYLINDRIVER_E2E_STUB` | `KYLINDRIVER_E2E_STUB` | empty → setup error |
| `KYLINDRIVER_E2E_CONTROL` | `KYLINDRIVER_E2E_CONTROL` | empty → setup error |
| `KYLINDRIVER_CASE_LIST` | `KYLINDRIVER_CASE_LIST` | `embedded` |
| `KYLINDRIVER_PLATFORM` | `KYLINDRIVER_PLATFORM` | `ohos-arm64` |
| `KYLINDRIVER_SAMPLE_LANGUAGE` | `KYLINDRIVER_SAMPLE_LANGUAGE` | `arkts` |
| `KYLINDRIVER_CORE_VERSION` | `KYLINDRIVER_CORE_VERSION` | `unknown` |
| `KYLINDRIVER_CRED_STORE` | `KYLINDRIVER_CRED_STORE` | `memory` |

`KYLINDRIVER_CRED_STORE` is a process environment variable that the Rust core
reads itself, not an app setting an OHOS process can set: the runner only
records the expected value in the report configuration. On device the core uses
the HUKS store described above.

Resolution order is `AppStorage` → `kylindriver_e2e` preferences → default.
Until a settings screen exists, seed the two URLs in
`EntryAbility.onCreate` (or edit the defaults in `config.ets`):

```ts
AppStorage.setOrCreate<string>('KYLINDRIVER_E2E_STUB', 'http://127.0.0.1:8080/');
AppStorage.setOrCreate<string>('KYLINDRIVER_E2E_CONTROL', 'http://127.0.0.1:8081');
```

`embedded` means the corpus compiled into `e2e_runner.ets`; an empty value also
selects it. Any other value is treated as an absolute sandbox path to a
`core.json` copy. If that path is missing, unreadable, invalid JSON or has no
cases, the run fails with a setup error — it never silently falls back to the
embedded copy.

> Credentials persist through the HUKS store (`core/local/src/cred/huks.rs`) under
> `<data_dir>/kylindriver/creds/`; see the wrapper README's "Credential store on
> OHOS". The sample still records the store in its report configuration.

## Build, sign, install

In DevEco Studio: **File → Project Structure → Signing Configs → Automatically
generate signature**, then **Build → Build Hap(s)/APP(s)**.

Command line (from this directory, with DevEco's `hvigorw` on `PATH`):

```sh
hvigorw.bat assembleHap --mode module -p product=default -p buildMode=debug --no-daemon
```

Install and launch:

```sh
hdc install entry/build/default/outputs/default/entry-default-signed.hap
hdc shell aa start -a EntryAbility -b io.kylinlab.sampleohos
```

An unsigned `entry-default-unsigned.hap` builds too, but HarmonyOS will not
install it.

## Run and retrieve the report

Tap **Run E2E**. The page shows each case as it lands and the report path at the
end. The file is written to:

```
/data/app/el2/100/base/io.kylinlab.sampleohos/haps/entry/files/e2e/report-ohos-arm64-arkts.json
```

Copy it off the device:

```sh
hdc file recv /data/app/el2/100/base/io.kylinlab.sampleohos/haps/entry/files/e2e/report-ohos-arm64-arkts.json .
```

DevEco's **Device File Browser** reaches the same sandbox directory. A one-line
summary (pass/skip/fail counts and the failing cases) is also in `hilog`:

```sh
hdc shell hilog -T KylinE2E
```

The document has the schema-1 keys
`schema, platform, language, wrapper_version, core_version, abi_version,
generated_at, cases, hashes, list_order, error_codes`; `hashes` and
`error_codes` are emitted with sorted keys, and the formatting matches
`json.dumps(indent=2, ensure_ascii=False)`.

Validate or diff it with the repository tooling, e.g.:

```sh
python test/runners/report.py validate report-ohos-arm64-arkts.json
python test/runners/report.py diff --mode xl01 java-report.json report-ohos-arm64-arkts.json
```

## Run the Hypium self-test

The suite (`entry/src/ohosTest/ets/test/E2E.test.ets`) calls the **same**
`runCorpus` the button calls, writes the report, and asserts:

- 31 cases, first `XLANG-PUT-1`, last `XE-20`;
- `abi_version == 256`;
- every non-skip case has status `pass`;
- exactly the two documented skips (below).

In DevEco: right-click `entry/src/ohosTest` → **Run 'Tests in entry'**. DevEco
builds the test HAP, installs it and drives `aa test` for you. The equivalent
command line (paths follow the default build output):

```sh
hvigorw.bat --mode module -p module=entry@ohosTest -p product=default -p buildMode=test assembleHap --no-daemon
hdc install entry/build/default/outputs/ohosTest/entry-ohosTest-signed.hap
hdc shell aa test -b io.kylinlab.sampleohos -m entry_test -s unittest OpenHarmonyTestRunner -s timeout 900000
```

The stub must be reachable and the two URLs configured before the suite starts;
otherwise the suite fails fast with the setup message.

## Case coverage

All 11 op cases are implemented (`XLANG-PUT-1/2/3`, `XLANG-GET-1/2`,
`XLANG-LIST-1/2`, `XLANG-ERR-1/2/3`, `XLANG-DELETE-1`).

Of `XE-01` … `XE-20`, **18 are fully implemented** with real assertions.
**On OHOS exactly two cases are `skip`, and these are the only two:** `XE-09`
and `XE-20`. Both are documented deliberate skips, not expected failures:

| Case | Result | Why |
|------|--------|-----|
| `XE-09` Capacity protocol | `skip` (after asserting the reachable half) | `Provider.get` allocates its own buffer; the ArkTS shim exposes no caller-supplied capacity, so cap 0 / exact / padded / short-buffer calls cannot be made. The exact-size, unpadded read is asserted before the skip is recorded. |
| `XE-20` No pure-language fallback | documented `skip` on OHOS | The case spawns a child process with the native library hidden and reads its exit code. An OHOS app sandbox cannot relaunch itself with the library hidden, cannot spawn such a child, and the NAPI module is bound at import. The no-fallback contract is covered by the desktop runners. |

`XE-02`, `XE-12` and `XE-18` replace raw null C pointers (null config, null
out-pointer, null handle, `provider_free(NULL)`) with the ArkTS-reachable
equivalent — an empty `dataDir`, a closed client and a repeated `close()` — and
say so in `detail`. Every other case is a direct port of the Java/Dart
assertions: lifecycle, provider chooser, probe, credentials, bytes/UTF-8/binary
roundtrips, listing order, delete/not-found, outage queue, status stream, vault,
last-writer-wins and restart durability.

## DEFERRED VERIFICATION

This project was authored on a **Windows host with no OHOS SDK, NDK or DevEco
Studio**. Nothing here has been compiled, signed, installed or run. Before
trusting a green report:

- Build it once in DevEco 5.0 (API 12). ArkTS strict mode may require touch-ups
  in `e2e_runner.ets` — the contextually typed object literals, `JSON.parse(...)
  as T`, and the nullable `Provider` locals are the most likely spots.
- Confirm the TaskPool import of `e2e_runner.ets` works with the NAPI module in
  a worker: the shim registers its module per N-API environment, but only a
  device run proves a TaskPool thread can bind it.
- Confirm the app can reach `127.0.0.1` through `hdc rport`, and that the
  `ohos.net.http.NetworkSecurityConfig` metadata key and
  `resources/base/profile/network_config.json` shape are accepted by the API 12
  toolchain.
- `entry/src/ohosTest/module.json5` is the minimal form DevEco 5 expects; if the
  IDE generates a test ability/runner, keep the suite files and let it add them.
