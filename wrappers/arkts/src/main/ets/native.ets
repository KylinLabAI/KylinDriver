/*
 * Load and bind the OHOS NAPI shim.
 *
 * Unlike Node, an ArkTS module cannot choose a `.so` path at run time without
 * asking the ability context for `nativeLibraryDir`. A packaged `.har` puts the
 * shim and the core in the same `libs/arm64-v8a/` directory, and the shim is
 * linked against the core, so the loader resolves both when the module is
 * imported and `open()` is called with no path. The explicit-path form of
 * `open()` is still available for a host that ships the core elsewhere.
 */

import kylindriverNative from 'libkylindriver_napi.so';
import type { KylinDriverNativeModule } from 'libkylindriver_napi.so';
import { KdCode, KylinDriverError } from './errors';

/** The soname the shim records as DT_NEEDED, and the file in `libs/arm64-v8a/`. */
export const CORE_LIBRARY_NAME: string = 'libkylindriver.so';

export class Native {
  private static opened: boolean = false;
  private static coreVersion: number = 0;

  /** Bind the core once. Idempotent: the shim keeps the first binding. */
  static ensureOpen(): void {
    if (Native.opened) {
      return;
    }
    const result = kylindriverNative.open('');
    if (result.code !== KdCode.OK) {
      const detail: string = result.error !== undefined ? result.error : 'the core library is not loaded';
      throw new KylinDriverError(result.code, detail, 'open');
    }
    Native.coreVersion = result.version !== undefined ? result.version : 0;
    Native.opened = true;
  }

  /** Whether the shim has bound a core. Does not bind one. */
  static isOpen(): boolean {
    return kylindriverNative.isOpen();
  }

  /** `kd_version()` of the bound core, as the packed number it returns. */
  static version(): number {
    Native.ensureOpen();
    return Native.coreVersion;
  }

  /** The core this build is linked against. */
  static corePath(): string {
    return CORE_LIBRARY_NAME;
  }

  /** The shim's `dlopen`/`dlsym` detail, when a binding failed. */
  static lastError(): string {
    return kylindriverNative.lastError();
  }

  /** The bound module. Every facade call goes through here. */
  static module(): KylinDriverNativeModule {
    Native.ensureOpen();
    return kylindriverNative;
  }

  /** The core's own static message for a code, from the bound library. */
  static errorMessage(code: number): string {
    Native.ensureOpen();
    const result = kylindriverNative.errorMessage(code);
    if (result.code !== KdCode.OK) {
      throw new KylinDriverError(result.code, 'kd_error_message is unavailable', 'error_message');
    }
    return result.message !== undefined ? result.message : '';
  }
}

/**
 * Turn a `{ code }` shim result into success, or throw the typed error.
 *
 * Every call site goes through here, which is what keeps the mapping single:
 * the message comes from the core's table, not from a wrapper-side string. The
 * shim's own detail line wins when it has one - it names the missing symbol or
 * the failed `dlopen`, which the static table cannot.
 */
export function ensureOk(code: number, error: string | undefined, operation: string): void {
  if (code === KdCode.OK) {
    return;
  }
  let message: string = error !== undefined ? error : '';
  if (message.length === 0) {
    try {
      message = Native.errorMessage(code);
    } catch (err) {
      // The core is unreachable (a failed `open`, or a code this build does not
      // know). The symbolic name is still the most useful thing to report.
      message = 'no core message available';
    }
  }
  throw new KylinDriverError(code, message, operation);
}
