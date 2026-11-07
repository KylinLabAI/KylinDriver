/*
 * The values the facade exchanges with a host.
 *
 * These mirror the shapes `wrappers/node/lib/client.js` exposes - the same
 * names, the same optionality - so a host ported from Node keeps its field
 * names. Everything here is a plain interface or enum: no `any`, and no
 * `Record`, so ArkTS can check each field at the call site.
 */

/** The ABI client config, named as in `kylindriver.h`. */
export interface StorageClientConfig {
  /** Writable directory for the metadata store and the content cache. */
  dataDir: string;
  /** Passed through only when greater than zero. `0` means "core default", not "never run". */
  intervalMs?: number;
  /** Flush the queue as soon as connectivity returns. Default true. */
  onReconnect?: boolean;
  /** Allow a background pass on a metered connection. Default true. */
  meteredOk?: boolean;
  /** Core log level: 0 error, 1 warn, 2 info, 3 debug. Default 2. */
  logLevel?: number;
}

/** One chooser row, in core order. */
export interface ProviderInfo {
  kind: string;
  label: string;
  displayName: string;
  available: boolean;
}

/** The result of probing whether a provider kind can run on this device. */
export interface ProbeResult {
  available: boolean;
  detail: string;
}

/** What the host passes to `connect`. Credentials stay in the platform secure store. */
export interface ConnectRequest {
  kind: string;
  label?: string;
  endpoint?: string;
  username?: string;
  password?: string;
}

/** What the host passed to `connect`, kept because the core's id string is not part of the ABI. */
export interface ProviderIdentity {
  kind: string;
  label: string | null;
}

/** One record in a listing page, as the core serialises it. */
export interface ListItem {
  path: string;
  size: number;
  state: string;
  marker: string | null;
  local: boolean;
}

/** The core's page JSON (`items` / `next`), parsed as is - the wrapper does not reshape it. */
export interface ListPage {
  items: ListItem[];
  next: string | null;
}

/** Options for one `sync` call. */
export interface SyncOptions {
  /** Re-probe the provider before transferring (used when credentials may have changed). */
  restoreProbe?: boolean;
}

/** The offline queue, as the core reports it. */
export interface QueueStats {
  pending: number;
  /** Age of the oldest queued item, or null when the queue is empty. */
  oldestMs: number | null;
}

/** `kd_status_event.kind` as readable names (wire values only). */
export enum StatusKind {
  IDLE = 0,
  SYNCING = 1,
  PROGRESS = 2,
  ERROR = 3,
  AUTH_REQUIRED = 4
}

/** The status shape every wrapper documents. `rawKind` keeps an unknown code intact. */
export interface StatusEvent {
  rawKind: number;
  kind: string;
  providerId: string;
  pending: number;
  total: number;
  errorCode: number;
  message: string;
}

/** A status listener. Runs on the ArkTS event loop, never inside a native call. */
export type StatusCallback = (event: StatusEvent) => void;

/** Readable name for a wire kind; an unknown value from a newer core is preserved. */
export function statusKindName(rawKind: number): string {
  switch (rawKind) {
    case StatusKind.IDLE:
      return 'idle';
    case StatusKind.SYNCING:
      return 'syncing';
    case StatusKind.PROGRESS:
      return 'progress';
    case StatusKind.ERROR:
      return 'error';
    case StatusKind.AUTH_REQUIRED:
      return 'auth_required';
    default:
      return 'unknown_' + rawKind;
  }
}

/** Turn the shim's flat event fields into the documented shape. */
export function toStatusEvent(
  rawKind: number,
  providerId: string,
  pending: number,
  total: number,
  errorCode: number,
  message: string
): StatusEvent {
  return {
    rawKind: rawKind,
    kind: statusKindName(rawKind),
    providerId: providerId,
    pending: pending,
    total: total,
    errorCode: errorCode,
    message: message
  };
}
