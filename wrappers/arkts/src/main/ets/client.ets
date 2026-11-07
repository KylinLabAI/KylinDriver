/*
 * The ArkTS surface over the C ABI: `StorageClient` and `Provider`.
 *
 * Zero compute: every method is a call across the shim plus a translation of
 * the result. No retry policy, no path rules, no caching, no async wrapper -
 * the core owns all of that (tech_design §3.8, solution.md §2.3).
 *
 * Calls are synchronous and block the calling thread. ArkTS has no
 * `worker_threads`, so a host that cannot block the UI thread runs these calls
 * in a TaskPool task; the ABI is blocking by design and there is no async twin.
 */

import type { KylinDriverNativeModule, NativeStatusCallback } from 'libkylindriver_napi.so';
import { KdCode, KylinDriverError } from './errors';
import { Native, ensureOk } from './native';
import type {
  ConnectRequest,
  ListPage,
  ProbeResult,
  ProviderIdentity,
  ProviderInfo,
  QueueStats,
  StatusCallback,
  StatusEvent,
  StorageClientConfig,
  SyncOptions
} from './models';
import { toStatusEvent } from './models';

export class Provider {
  private readonly client: StorageClient;
  private readonly addon: KylinDriverNativeModule;
  private id: number;
  private closed: boolean = false;
  private disconnected: boolean = false;
  /** `{ kind, label }`, as the host passed them to `StorageClient.connect`. */
  readonly info: ProviderIdentity;

  constructor(client: StorageClient, addon: KylinDriverNativeModule, id: number, info: ProviderIdentity) {
    this.client = client;
    this.addon = addon;
    this.id = id;
    this.info = info;
  }

  /**
   * The kind this provider was connected as. The core's id string is not part of
   * the ABI, so the wrapper exposes only what the host passed in - exactly as the
   * Python, Swift, Kotlin and Node wrappers do.
   */
  get kind(): string {
    return this.info.kind;
  }

  get label(): string | null {
    return this.info.label;
  }

  /** Throws while closed, rather than letting a stale handle reach the core. */
  private handleId(): number {
    if (this.closed) {
      throw new Error('provider is closed');
    }
    return this.id;
  }

  /**
   * Writes a document. `data` is a string (sent as UTF-8), an `ArrayBuffer` or a
   * `Uint8Array`; an omitted payload writes zero bytes.
   */
  put(path: string, data?: string | Uint8Array | ArrayBuffer): void {
    const result = this.addon.put(this.client.resolveHandle(), this.handleId(), path, data);
    ensureOk(result.code, result.error, 'put');
  }

  /** Reads a document as a `Uint8Array` over its own `ArrayBuffer`. */
  get(path: string): Uint8Array {
    const result = this.addon.get(this.client.resolveHandle(), this.handleId(), path);
    ensureOk(result.code, result.error, 'get');
    const data = result.data;
    if (data === undefined) {
      throw new KylinDriverError(KdCode.INTERNAL, 'get returned no data', 'get');
    }
    return data;
  }

  /**
   * Lists a prefix. Returns the core's page (`items` / `next`) parsed as is - the
   * wrapper does not reshape a listing.
   */
  list(prefix: string = ''): ListPage {
    const result = this.addon.list(this.client.resolveHandle(), this.handleId(), prefix);
    ensureOk(result.code, result.error, 'list');
    const json = result.json;
    if (json === undefined) {
      throw new KylinDriverError(KdCode.INTERNAL, 'list returned no JSON', 'list');
    }
    try {
      // The core's page JSON is returned as it is: no reshaping, no re-paging
      // (`next` is always empty today, and inventing a cursor here would be
      // compute).
      return JSON.parse(json) as ListPage;
    } catch (err) {
      // A core that returns non-JSON is a contract break, not a host error.
      throw new KylinDriverError(KdCode.INTERNAL, 'list returned undecodable JSON', 'list');
    }
  }

  /** Deletes a document. */
  delete(path: string): void {
    const result = this.addon.remove(this.client.resolveHandle(), this.handleId(), path);
    ensureOk(result.code, result.error, 'delete');
  }

  /** Requests a sync pass now (the periodic schedule also runs one). */
  sync(options?: SyncOptions): void {
    const restoreProbe: boolean = options !== undefined && options.restoreProbe === true;
    const result = this.addon.sync(this.client.resolveHandle(), this.handleId(), restoreProbe);
    ensureOk(result.code, result.error, 'sync');
  }

  vaultEnable(passphrase: string): void {
    const result = this.addon.vaultEnable(this.client.resolveHandle(), this.handleId(), passphrase);
    ensureOk(result.code, result.error, 'vault_enable');
  }

  vaultDisable(passphrase: string): void {
    const result = this.addon.vaultDisable(this.client.resolveHandle(), this.handleId(), passphrase);
    ensureOk(result.code, result.error, 'vault_disable');
  }

  vaultStatus(): boolean {
    const result = this.addon.vaultStatus(this.client.resolveHandle(), this.handleId());
    ensureOk(result.code, result.error, 'vault_status');
    return result.enabled === true;
  }

  /**
   * Deletes this provider's configuration and stored credentials.
   *
   * Destructive, and the core frees the native handle on success *and* on
   * failure, so the id is dropped before the result is checked: a raise must not
   * leave a handle that a later call could use.
   */
  disconnect(): void {
    const clientHandle: number = this.client.resolveHandle();
    const id: number = this.handleId();
    this.id = 0;
    this.closed = true;
    this.disconnected = true;
    // The client must stop owning a provider whose handle no longer exists,
    // otherwise its `close()` would try to free an id the core already dropped.
    this.client.forgetProvider(this);
    const result = this.addon.providerDisconnect(clientHandle, id);
    ensureOk(result.code, result.error, 'provider_disconnect');
  }

  /**
   * Releases the handle only; configuration and credentials stay.
   *
   * Calling it twice is harmless, but calling it after `disconnect()` is not:
   * the handle the core owns is already gone, so a silent return would hide a
   * use-after-free in the host's own code.
   */
  close(): void {
    if (this.disconnected) {
      throw new Error('provider is closed');
    }
    if (this.closed) {
      return;
    }
    this.closed = true;
    const id: number = this.id;
    this.id = 0;
    const result = this.addon.providerFree(id);
    ensureOk(result.code, result.error, 'provider_free');
  }
}

export class StorageClient {
  private readonly addon: KylinDriverNativeModule;
  private id: number;
  private closed: boolean = false;
  private providersOwned: Provider[] = [];
  private statusBridge: NativeStatusCallback | null = null;

  /**
   * `config` is the ABI client config, named the same as in `kylindriver.h`:
   * `{ dataDir, intervalMs, onReconnect, meteredOk, logLevel }`.
   *
   * `intervalMs` is applied by the core only when it is greater than zero, so
   * `0` means "use the core default", not "never run a pass" - the one field a
   * host would guess wrong.
   */
  constructor(config: StorageClientConfig) {
    if (typeof config.dataDir !== 'string' || config.dataDir.length === 0) {
      throw new Error('StorageClient needs { dataDir: string }');
    }
    this.addon = Native.module();
    const result = this.addon.clientNew({
      dataDir: config.dataDir,
      intervalMs: config.intervalMs !== undefined ? Math.trunc(config.intervalMs) : 0,
      // The defaults are the core's own (`ClientConfig::new`: `on_reconnect` and
      // `metered_ok` true, `log_level` Info = 2), which is also what every other
      // wrapper passes. Sending `false`/`0` here would make ArkTS the only host
      // that silently narrows the file log to errors and opts out of a metered
      // connection.
      onReconnect: config.onReconnect !== false,
      meteredOk: config.meteredOk !== false,
      logLevel: config.logLevel !== undefined ? Math.trunc(config.logLevel) : 2
    });
    ensureOk(result.code, result.error, 'client_new');
    const handle = result.client;
    if (handle === undefined) {
      throw new KylinDriverError(KdCode.INTERNAL, 'clientNew returned no handle', 'client_new');
    }
    this.id = handle;
  }

  /** Internal: providers resolve the live client handle through this. */
  resolveHandle(): number {
    if (this.closed) {
      throw new Error('client is closed');
    }
    return this.id;
  }

  /** Internal: the bound module, handed to each `Provider`. */
  addonRef(): KylinDriverNativeModule {
    return this.addon;
  }

  /** Internal: a disconnected provider stops being owned by this client. */
  forgetProvider(provider: Provider): void {
    const index = this.providersOwned.indexOf(provider);
    if (index >= 0) {
      this.providersOwned.splice(index, 1);
    }
  }

  /** The bound core's `kd_version`, as the packed number it returns. */
  get version(): number {
    return Native.version();
  }

  /** The core library this build resolves. */
  get corePath(): string {
    return Native.corePath();
  }

  /** The core's static message table, read from the bound library. */
  errorMessage(code: number): string {
    return Native.errorMessage(code);
  }

  // -- provider chooser --------------------------------------------------

  /** The compiled-in provider rows for the chooser, in core order. */
  providers(): ProviderInfo[] {
    const countResult = this.addon.providerCount(this.resolveHandle());
    ensureOk(countResult.code, countResult.error, 'provider_count');
    const count: number = countResult.n !== undefined ? countResult.n : 0;
    const rows: ProviderInfo[] = [];
    for (let index = 0; index < count; index++) {
      const row = this.addon.providerInfoGet(this.resolveHandle(), index);
      ensureOk(row.code, row.error, 'provider_info');
      rows.push({
        kind: row.kind !== undefined ? row.kind : '',
        label: row.label !== undefined ? row.label : '',
        displayName: row.displayName !== undefined ? row.displayName : '',
        available: row.available === true
      });
    }
    return rows;
  }

  probe(kind: string): ProbeResult {
    const result = this.addon.providerProbe(this.resolveHandle(), kind);
    ensureOk(result.code, result.error, 'provider_probe');
    return {
      available: result.available === true,
      detail: result.detail !== undefined ? result.detail : ''
    };
  }

  // -- connect -----------------------------------------------------------

  connect(request: ConnectRequest): Provider {
    if (typeof request.kind !== 'string' || request.kind.length === 0) {
      throw new Error('connect needs { kind, ... }');
    }
    const result = this.addon.providerConnect(this.resolveHandle(), {
      kind: request.kind,
      label: request.label,
      endpoint: request.endpoint,
      username: request.username,
      password: request.password
    });
    ensureOk(result.code, result.error, 'provider_connect');
    const handle = result.provider;
    if (handle === undefined) {
      throw new KylinDriverError(KdCode.INTERNAL, 'providerConnect returned no handle', 'provider_connect');
    }
    // The ABI hands back a handle, not the core's id string, and `providerInfoGet`
    // is indexed by chooser row rather than by handle, so the wrapper remembers
    // only what the host asked for. A host that wants the row's display name
    // reads it from `providers()`.
    const identity: ProviderIdentity = {
      kind: request.kind,
      label: request.label !== undefined ? request.label : null
    };
    const provider = new Provider(this, this.addon, handle, identity);
    this.providersOwned.push(provider);
    return provider;
  }

  /** Builds the PKCE authorize URL an OAuth provider needs. */
  oauthStart(kind: string): string {
    const result = this.addon.oauthStart(this.resolveHandle(), kind);
    ensureOk(result.code, result.error, 'oauth_start');
    const url = result.url;
    if (url === undefined) {
      throw new KylinDriverError(KdCode.INTERNAL, 'oauthStart returned no URL', 'oauth_start');
    }
    return url;
  }

  /** Hands the redirect URL back; the core extracts and stores the tokens. */
  oauthComplete(redirectUrl: string): void {
    const result = this.addon.oauthComplete(this.resolveHandle(), redirectUrl);
    ensureOk(result.code, result.error, 'oauth_complete');
  }

  // -- queue / status ----------------------------------------------------

  queueStats(): QueueStats {
    const result = this.addon.queueStats(this.resolveHandle());
    ensureOk(result.code, result.error, 'queue_stats');
    const oldest: number = result.oldestMs !== undefined ? result.oldestMs : 0;
    return {
      pending: result.pending !== undefined ? result.pending : 0,
      oldestMs: oldest > 0 ? oldest : null
    };
  }

  /** The event the core retained, or null when nothing has been emitted. */
  lastStatus(): StatusEvent | null {
    const result = this.addon.statusLast(this.resolveHandle());
    ensureOk(result.code, result.error, 'status_last');
    const event = result.event;
    if (event === undefined || event === null) {
      return null;
    }
    return toStatusEvent(
      event.kind,
      event.providerId,
      event.pending,
      event.total,
      event.errorCode,
      event.message
    );
  }

  /**
   * Subscribes to status events. The callback runs on the ArkTS event loop,
   * never inside a native call: the core emits from its sync worker, and the
   * shim hands the event over a threadsafe function.
   */
  onStatus(callback: StatusCallback): void {
    if (typeof callback !== 'function') {
      throw new Error('onStatus needs a callback function');
    }
    const bridge: NativeStatusCallback = (
      kind: number,
      providerId: string,
      pending: number,
      total: number,
      errorCode: number,
      message: string
    ): void => {
      // A late event after `offStatus` cannot be delivered, so the payload is
      // assembled only while this client still owns the subscription.
      if (this.statusBridge !== bridge) {
        return;
      }
      callback(toStatusEvent(kind, providerId, pending, total, errorCode, message));
    };
    const result = this.addon.statusSubscribe(this.resolveHandle(), bridge);
    ensureOk(result.code, result.error, 'status_subscribe');
    this.statusBridge = bridge;
  }

  /**
   * Unsubscribes. The stop is go-forward, not a barrier: the core clones the
   * sink before calling it, so an event whose pass had already started may still
   * be in the shim's queue. Those events are dropped by the bridge above rather
   * than delivered to a host that asked to stop.
   */
  offStatus(): void {
    const result = this.addon.statusUnsubscribe(this.resolveHandle());
    ensureOk(result.code, result.error, 'status_unsubscribe');
    this.statusBridge = null;
  }

  /**
   * Releases everything this client created: providers first, then the client
   * (which is where the core joins its sync worker).
   *
   * The order matters twice over. A provider handle must be freed while its
   * client is still alive, and after `clientFree` returns no event can be
   * delivered, so a host that closes the client on ability teardown still gets
   * a clean shutdown.
   */
  close(): void {
    if (this.closed) {
      return;
    }
    let firstError: Error | null = null;
    for (let index = 0; index < this.providersOwned.length; index++) {
      try {
        this.providersOwned[index].close();
      } catch (err) {
        if (firstError === null) {
          firstError = err instanceof Error ? err : new Error('provider close failed');
        }
      }
    }
    this.providersOwned = [];
    this.closed = true;
    try {
      const result = this.addon.clientFree(this.id);
      ensureOk(result.code, result.error, 'client_free');
    } catch (err) {
      if (firstError === null) {
        firstError = err instanceof Error ? err : new Error('client close failed');
      }
    }
    this.id = 0;
    this.statusBridge = null;
    if (firstError !== null) {
      throw firstError;
    }
  }
}
