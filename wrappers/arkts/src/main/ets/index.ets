/*
 * `@kylinlab/kylindriver` - the ArkTS facade over the KylinDriver C ABI.
 *
 * The public surface mirrors `wrappers/node/index.js` for everything that
 * crosses the ABI: `StorageClient`, `Provider`, `StatusKind`, `toStatusEvent`,
 * the typed error and the introspection helpers. The Node package's headless UI
 * helpers (`StorageStatusController`, `PickProviderModel`, the status-card
 * strings) are intentionally not ported: ArkUI builds those declaratively in the
 * host, and this facade stops at `StatusEvent` / `ProviderInfo`.
 *
 * Nothing here decides policy: sync, conflict resolution, encryption and the
 * queue all live in the Rust core.
 */

import { Native } from './native';

export { StorageClient, Provider } from './client';
export { KdCode, kdCodeName, KylinDriverError } from './errors';
export { CORE_LIBRARY_NAME } from './native';
export type {
  ConnectRequest,
  ListItem,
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
export { StatusKind, statusKindName, toStatusEvent } from './models';

/** The bound core's `kd_version`, or null before the first client is created. */
export function coreVersion(): number | null {
  return Native.isOpen() ? Native.version() : null;
}

/** The core library this package resolves, or null before the core is bound. */
export function corePath(): string | null {
  return Native.isOpen() ? Native.corePath() : null;
}
