// Typed error surface over the C ABI result codes (tech_design.md §3.8,
// append-only). Mirrors `KylinDriverError` in the Python reference wrapper.

import 'bindings.dart';

/// Constants for the `kd_result` error table. The numbers are stable; new
/// codes are only ever appended by the core.
abstract final class KdCode {
  static const ok = kdOk;
  static const invalidArg = kdEInvalidArg;
  static const bufferTooSmall = kdEBufferTooSmall;
  static const notFound = kdENotFound;
  static const providerUnavailable = kdEProviderUnavailable;
  static const authRequired = kdEAuthRequired;
  static const network = kdENetwork;
  static const stale = kdEStale;
  static const vault = kdEVault;
  static const queueFull = kdEQueueFull;
  static const storage = kdEStorage;
  static const unsupported = kdEUnsupported;
  static const internal = kdEInternal;

  /// Names matching the `KD_E_*` macros, for readable error strings.
  static const names = <int, String>{
    kdOk: 'KD_OK',
    kdEInvalidArg: 'KD_E_INVALID_ARG',
    kdEBufferTooSmall: 'KD_E_BUFFER_TOO_SMALL',
    kdENotFound: 'KD_E_NOT_FOUND',
    kdEProviderUnavailable: 'KD_E_PROVIDER_UNAVAILABLE',
    kdEAuthRequired: 'KD_E_AUTH_REQUIRED',
    kdENetwork: 'KD_E_NETWORK',
    kdEStale: 'KD_E_STALE',
    kdEVault: 'KD_E_VAULT',
    kdEQueueFull: 'KD_E_QUEUE_FULL',
    kdEStorage: 'KD_E_STORAGE',
    kdEUnsupported: 'KD_E_UNSUPPORTED',
    kdEInternal: 'KD_E_INTERNAL',
  };

  /// Codes the core documents as retryable (network/stale/storage/queue full).
  static bool isRetryable(int code) =>
      code == kdENetwork || code == kdEStale || code == kdEStorage || code == kdEQueueFull;

  static String name(int code) => names[code] ?? 'KD_UNKNOWN_$code';
}

/// A typed core failure. [code] matches `kd_result`; [message] is the static
/// core message when the library is loaded, [operation] names the call.
final class KylinDriverError implements Exception {
  KylinDriverError(this.code, this.message, [this.operation]);

  final int code;
  final String message;
  final String? operation;

  /// The `KD_E_*` macro name for [code].
  String get name => KdCode.name(code);

  bool get isRetryable => KdCode.isRetryable(code);

  @override
  String toString() {
    final where = operation == null ? '' : ' during $operation';
    return '$name$where: $message';
  }
}
