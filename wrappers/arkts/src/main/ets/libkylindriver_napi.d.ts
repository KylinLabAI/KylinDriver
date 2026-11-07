/*
 * Raw shape of the OHOS NAPI shim (`native/kylindriver_napi.cpp`).
 *
 * Every function returns `{ code, ... }`, where `code` is a `kd_result`. Only
 * the fields documented for the success case are present; a failure carries an
 * optional `error` detail from the shim (a failed `open`, mostly). The typed
 * facade in `src/` is the only consumer: hosts import `src/index.ets`.
 *
 * The integer arguments named `client` and `provider` are opaque handles the
 * shim allocated, not pointers. A handle that is stale or was never issued is
 * rejected with `KD_E_INVALID_ARG`.
 */

declare module 'libkylindriver_napi.so' {
  export interface NativeResult {
    code: number;
    error?: string;
  }

  export interface NativeOpenResult extends NativeResult {
    version?: number;
  }

  /* Each result extends `NativeResult` so a caller can pass any of them to one
   * error check. ArkTS has no structural typing, so the relationship has to be
   * declared rather than inferred. */
  export interface NativeClientResult extends NativeResult {
    client?: number;
  }

  export interface NativeProviderResult extends NativeResult {
    provider?: number;
  }

  export interface NativeCountResult extends NativeResult {
    n?: number;
  }

  export interface NativeInfoResult extends NativeResult {
    kind?: string;
    label?: string;
    displayName?: string;
    available?: boolean;
  }

  export interface NativeProbeResult extends NativeResult {
    available?: boolean;
    detail?: string;
  }

  export interface NativeUrlResult extends NativeResult {
    url?: string;
  }

  export interface NativeDataResult extends NativeResult {
    data?: Uint8Array;
  }

  export interface NativeListResult extends NativeResult {
    json?: string;
    next?: string;
    total?: number;
  }

  export interface NativeQueueResult extends NativeResult {
    pending?: number;
    oldestMs?: number;
  }

  export interface NativeVaultResult extends NativeResult {
    enabled?: boolean;
  }

  export interface NativeMessageResult extends NativeResult {
    message?: string;
  }

  export interface NativeStatusEvent {
    kind: number;
    providerId: string;
    pending: number;
    total: number;
    errorCode: number;
    message: string;
  }

  export interface NativeStatusLastResult extends NativeResult {
    event?: NativeStatusEvent | null;
  }

  export interface NativeClientConfig {
    dataDir: string;
    intervalMs?: number;
    onReconnect?: boolean;
    meteredOk?: boolean;
    logLevel?: number;
  }

  export interface NativeConnectRequest {
    kind: string;
    label?: string;
    endpoint?: string;
    username?: string;
    password?: string;
  }

  export type NativeStatusCallback = (
    kind: number,
    providerId: string,
    pending: number,
    total: number,
    errorCode: number,
    message: string
  ) => void;

  export interface KylinDriverNativeModule {
    /**
     * Bind the core. With a path the shim `dlopen`s it (the Node behaviour);
     * with no argument (or an empty string) it uses the `libkylindriver.so` it
     * was linked against, which is how a packaged `.har` works.
     */
    open(path?: string): NativeOpenResult;
    isOpen(): boolean;
    lastError(): string;
    errorMessage(code: number): NativeMessageResult;

    clientNew(config: NativeClientConfig): NativeClientResult;
    clientFree(client: number): NativeResult;

    providerCount(client: number): NativeCountResult;
    providerInfoGet(client: number, index: number): NativeInfoResult;
    providerProbe(client: number, kind: string): NativeProbeResult;
    providerConnect(client: number, request: NativeConnectRequest): NativeProviderResult;
    providerDisconnect(client: number, provider: number): NativeResult;
    providerFree(provider: number): NativeResult;

    oauthStart(client: number, kind: string): NativeUrlResult;
    oauthComplete(client: number, redirectUrl: string): NativeResult;

    put(client: number, provider: number, path: string, data?: string | Uint8Array | ArrayBuffer): NativeResult;
    get(client: number, provider: number, path: string): NativeDataResult;
    list(client: number, provider: number, prefix: string): NativeListResult;
    remove(client: number, provider: number, path: string): NativeResult;
    sync(client: number, provider: number, restoreProbe: boolean): NativeResult;

    queueStats(client: number): NativeQueueResult;

    vaultEnable(client: number, provider: number, passphrase: string): NativeResult;
    vaultDisable(client: number, provider: number, passphrase: string): NativeResult;
    vaultStatus(client: number, provider: number): NativeVaultResult;

    statusSubscribe(client: number, callback: NativeStatusCallback): NativeResult;
    statusUnsubscribe(client: number): NativeResult;
    statusLast(client: number): NativeStatusLastResult;
  }

  const kylindriver: KylinDriverNativeModule;
  export default kylindriver;
}
