/*
 * The `kd_result` table (tech_design §3.8) and the typed error an ArkTS host
 * catches.
 *
 * This module adds no policy: a non-zero code becomes a thrown error, and the
 * core's static message is preserved verbatim. The shim itself never throws for
 * a core failure, so this is the only place a code turns into an exception.
 */

/** The documented result codes. Values are the ABI values from `kylindriver.h`. */
export enum KdCode {
  OK = 0,
  INVALID_ARG = 1,
  BUFFER_TOO_SMALL = 2,
  NOT_FOUND = 3,
  PROVIDER_UNAVAILABLE = 4,
  AUTH_REQUIRED = 5,
  NETWORK = 6,
  STALE = 7,
  VAULT = 8,
  QUEUE_FULL = 9,
  STORAGE = 10,
  UNSUPPORTED = 11,
  INTERNAL = 12
}

/**
 * Stable identifiers matching the C macros (`KD_E_NETWORK`, ...).
 *
 * A newer core may return a code this build does not know; that is reported as
 * `KD_E_UNKNOWN_<n>` rather than dropped, so the raw value still round-trips.
 */
export function kdCodeName(rawCode: number): string {
  switch (rawCode) {
    case KdCode.OK:
      return 'KD_OK';
    case KdCode.INVALID_ARG:
      return 'KD_E_INVALID_ARG';
    case KdCode.BUFFER_TOO_SMALL:
      return 'KD_E_BUFFER_TOO_SMALL';
    case KdCode.NOT_FOUND:
      return 'KD_E_NOT_FOUND';
    case KdCode.PROVIDER_UNAVAILABLE:
      return 'KD_E_PROVIDER_UNAVAILABLE';
    case KdCode.AUTH_REQUIRED:
      return 'KD_E_AUTH_REQUIRED';
    case KdCode.NETWORK:
      return 'KD_E_NETWORK';
    case KdCode.STALE:
      return 'KD_E_STALE';
    case KdCode.VAULT:
      return 'KD_E_VAULT';
    case KdCode.QUEUE_FULL:
      return 'KD_E_QUEUE_FULL';
    case KdCode.STORAGE:
      return 'KD_E_STORAGE';
    case KdCode.UNSUPPORTED:
      return 'KD_E_UNSUPPORTED';
    case KdCode.INTERNAL:
      return 'KD_E_INTERNAL';
    default:
      return 'KD_E_UNKNOWN_' + rawCode;
  }
}

/** A core failure, or a wrapper-level failure to reach the core. */
export class KylinDriverError extends Error {
  /** The value that came back, kept so an unknown code still round-trips. */
  readonly rawCode: number;
  /** `KD_E_*` (or `KD_E_UNKNOWN_<n>`). */
  readonly codeName: string;
  /** The message from the core's table, or the shim's detail line. */
  readonly coreMessage: string;
  /** The facade operation that failed, e.g. `put` or `provider_connect`. */
  readonly operation: string | null;

  constructor(rawCode: number, coreMessage: string, operation: string | null) {
    super();
    this.name = 'KylinDriverError';
    this.rawCode = rawCode;
    this.codeName = kdCodeName(rawCode);
    this.coreMessage = coreMessage;
    this.operation = operation;
    this.message = this.format();
  }

  private format(): string {
    const where: string = this.operation !== null ? ' during ' + this.operation : '';
    return this.codeName + where + ': ' + this.coreMessage;
  }
}
