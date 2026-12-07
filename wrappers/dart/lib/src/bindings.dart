// Low-level `dart:ffi` mirror of the generated `kylindriver.h` (ABI v0.1.0).
//
// This file only declares the C surface — struct layouts and function
// signatures. Behaviour lives in the Rust core; higher-level Dart in
// `client.dart` forwards to it. Keep every struct in sync with
// `build/include/kylindriver.h` (cbindgen regenerates that file each build),
// exactly as `wrappers/python/kylindriver/_ffi.py` mirrors it with ctypes.
//
// Field order and sizes are pinned to the C layout; do not reorder them. The
// `char[N]` buffers become `Array<Uint8>` of the same length and the trailing
// `bool` is the ABI's 1-byte `_Bool`.

import 'dart:convert' show utf8;
import 'dart:ffi' as ffi;
import 'dart:io' show Directory, File, FileSystemException, Platform;

import 'package:ffi/ffi.dart' as pkgffi;

/// Result code alias (`KD_OK` is 0; every other value is a failure).
typedef KdResult = int;

// Error codes (tech_design.md §3.8, append-only).
const int kdOk = 0;
const int kdEInvalidArg = 1;
const int kdEBufferTooSmall = 2;
const int kdENotFound = 3;
const int kdEProviderUnavailable = 4;
const int kdEAuthRequired = 5;
const int kdENetwork = 6;
const int kdEStale = 7;
const int kdEVault = 8;
const int kdEQueueFull = 9;
const int kdEStorage = 10;
const int kdEUnsupported = 11;
const int kdEInternal = 12;

// Status kinds (tech_design.md §3.10).
const int statusIdle = 0;
const int statusSyncing = 1;
const int statusProgress = 2;
const int statusError = 3;
const int statusAuthRequired = 4;

// MARK: - Structs (must match cbindgen output byte-for-byte)

final class KdClientConfig extends ffi.Struct {
  external ffi.Pointer<pkgffi.Utf8> dataDir;

  @ffi.Uint64()
  external int intervalMs;

  @ffi.Bool()
  external bool onReconnect;

  @ffi.Bool()
  external bool meteredOk;

  @ffi.Int32()
  external int logLevel;

  // logger + the four optional kv callbacks are passed as null by this
  // wrapper; a null function pointer is layout-identical to a null void*.
  external ffi.Pointer<ffi.Void> logger;
  external ffi.Pointer<ffi.Void> kvUser;
  external ffi.Pointer<ffi.Void> kvGet;
  external ffi.Pointer<ffi.Void> kvSet;
  external ffi.Pointer<ffi.Void> kvDel;
  external ffi.Pointer<ffi.Void> kvList;
}

final class KdProviderInfo extends ffi.Struct {
  @ffi.Array<ffi.Uint8>(32)
  external ffi.Array<ffi.Uint8> kind;

  @ffi.Array<ffi.Uint8>(64)
  external ffi.Array<ffi.Uint8> label;

  @ffi.Array<ffi.Uint8>(96)
  external ffi.Array<ffi.Uint8> displayName;

  @ffi.Bool()
  external bool available;
}

final class KdProbeResult extends ffi.Struct {
  @ffi.Bool()
  external bool available;

  @ffi.Array<ffi.Uint8>(128)
  external ffi.Array<ffi.Uint8> detail;
}

final class KdConnectRequest extends ffi.Struct {
  external ffi.Pointer<pkgffi.Utf8> kind;
  external ffi.Pointer<pkgffi.Utf8> label;
  external ffi.Pointer<pkgffi.Utf8> endpoint;
  external ffi.Pointer<pkgffi.Utf8> username;
  external ffi.Pointer<pkgffi.Utf8> password;
}

final class KdListPage extends ffi.Struct {
  @ffi.Array<ffi.Uint8>(64)
  external ffi.Array<ffi.Uint8> next;

  @ffi.Uint32()
  external int total;
}

final class KdSyncOptions extends ffi.Struct {
  @ffi.Bool()
  external bool restoreProbe;
}

final class KdStatusEvent extends ffi.Struct {
  @ffi.Int32()
  external int kind;

  @ffi.Array<ffi.Uint8>(64)
  external ffi.Array<ffi.Uint8> providerId;

  @ffi.Uint32()
  external int pending;

  @ffi.Uint32()
  external int total;

  @ffi.Int32()
  external int errorCode;

  @ffi.Array<ffi.Uint8>(256)
  external ffi.Array<ffi.Uint8> message;
}

/// Native signature of `kd_status_cb`.
typedef KdStatusCbNative = ffi.Void Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<KdStatusEvent>);

// MARK: - Bound function types (native `C` + Dart-visible `Dart` pairs)

typedef _ClientNewC = ffi.Int32 Function(
    ffi.Pointer<KdClientConfig>, ffi.Pointer<ffi.Pointer<ffi.Void>>);
typedef KdClientNewDart = int Function(
    ffi.Pointer<KdClientConfig>, ffi.Pointer<ffi.Pointer<ffi.Void>>);

typedef _ClientFreeC = ffi.Void Function(ffi.Pointer<ffi.Void>);
typedef KdClientFreeDart = void Function(ffi.Pointer<ffi.Void>);

typedef _ProviderCountC = ffi.Int32 Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Uint32>);
typedef KdProviderCountDart = int Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Uint32>);

typedef _ProviderInfoGetC = ffi.Int32 Function(
    ffi.Pointer<ffi.Void>, ffi.Uint32, ffi.Pointer<KdProviderInfo>);
typedef KdProviderInfoGetDart = int Function(
    ffi.Pointer<ffi.Void>, int, ffi.Pointer<KdProviderInfo>);

typedef _ProviderProbeC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<KdProbeResult>);
typedef KdProviderProbeDart = int Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<KdProbeResult>);

typedef _ProviderConnectC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<KdConnectRequest>, ffi.Pointer<ffi.Pointer<ffi.Void>>);
typedef KdProviderConnectDart = int Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<KdConnectRequest>, ffi.Pointer<ffi.Pointer<ffi.Void>>);

typedef _ProviderDisconnectC = ffi.Int32 Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>);
typedef KdProviderDisconnectDart = int Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>);

typedef _ProviderFreeC = ffi.Void Function(ffi.Pointer<ffi.Void>);
typedef KdProviderFreeDart = void Function(ffi.Pointer<ffi.Void>);

typedef _OAuthStartC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, ffi.Uint32,
    ffi.Pointer<ffi.Uint32>);
typedef KdOAuthStartDart = int Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, int,
    ffi.Pointer<ffi.Uint32>);

typedef _OAuthCompleteC = ffi.Int32 Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<pkgffi.Utf8>);
typedef KdOAuthCompleteDart = int Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<pkgffi.Utf8>);

typedef _PutC = ffi.Int32 Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, ffi.Uint64);
typedef KdPutDart = int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, int);

typedef _GetC = ffi.Int32 Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, ffi.Uint64,
    ffi.Pointer<ffi.Uint64>);
typedef KdGetDart = int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, int,
    ffi.Pointer<ffi.Uint64>);

typedef _ListC = ffi.Int32 Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<KdListPage>, ffi.Pointer<ffi.Uint8>,
    ffi.Uint32, ffi.Pointer<ffi.Uint32>);
typedef KdListDart = int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<KdListPage>, ffi.Pointer<ffi.Uint8>,
    int, ffi.Pointer<ffi.Uint32>);

typedef _DeleteC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.Void>, ffi.Pointer<pkgffi.Utf8>);
typedef KdDeleteDart = int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>);

typedef _SyncC = ffi.Int32 Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<KdSyncOptions>);
typedef KdSyncDart = int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<KdSyncOptions>);

typedef _QueueStatsC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.Uint32>, ffi.Pointer<ffi.Uint64>);
typedef KdQueueStatsDart = int Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.Uint32>, ffi.Pointer<ffi.Uint64>);

typedef _VaultEnableC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.Void>, ffi.Pointer<pkgffi.Utf8>);
typedef KdVaultEnableDart = int Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.Void>, ffi.Pointer<pkgffi.Utf8>);

typedef _VaultStatusC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Bool>);
typedef KdVaultStatusDart = int Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Bool>);

typedef _StatusSubscribeC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.NativeFunction<KdStatusCbNative>>, ffi.Pointer<ffi.Void>);
typedef KdStatusSubscribeDart = int Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.NativeFunction<KdStatusCbNative>>, ffi.Pointer<ffi.Void>);

typedef _StatusUnsubscribeC = ffi.Int32 Function(ffi.Pointer<ffi.Void>);
typedef KdStatusUnsubscribeDart = int Function(ffi.Pointer<ffi.Void>);

typedef _StatusLastC = ffi.Int32 Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<KdStatusEvent>);
typedef KdStatusLastDart = int Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<KdStatusEvent>);

typedef _ErrorMessageC = ffi.Pointer<pkgffi.Utf8> Function(ffi.Int32);
typedef KdErrorMessageDart = ffi.Pointer<pkgffi.Utf8> Function(int);

typedef _VersionC = ffi.Uint32 Function();
typedef KdVersionDart = int Function();

/// The resolved `libkylindriver` entry points.
class KdBindings {
  KdBindings._(this._lib)
      : clientNew = _lib.lookupFunction<_ClientNewC, KdClientNewDart>('kd_client_new'),
        clientFree =
            _lib.lookupFunction<_ClientFreeC, KdClientFreeDart>('kd_client_free'),
        providerCount = _lib
            .lookupFunction<_ProviderCountC, KdProviderCountDart>('kd_provider_count'),
        providerInfoGet = _lib.lookupFunction<_ProviderInfoGetC,
            KdProviderInfoGetDart>('kd_provider_info_get'),
        providerProbe = _lib
            .lookupFunction<_ProviderProbeC, KdProviderProbeDart>('kd_provider_probe'),
        providerConnect = _lib.lookupFunction<_ProviderConnectC,
            KdProviderConnectDart>('kd_provider_connect'),
        providerDisconnect = _lib.lookupFunction<_ProviderDisconnectC,
            KdProviderDisconnectDart>('kd_provider_disconnect'),
        providerFree = _lib
            .lookupFunction<_ProviderFreeC, KdProviderFreeDart>('kd_provider_free'),
        oauthStart = _lib
            .lookupFunction<_OAuthStartC, KdOAuthStartDart>('kd_provider_oauth_start'),
        oauthComplete = _lib.lookupFunction<_OAuthCompleteC,
            KdOAuthCompleteDart>('kd_provider_oauth_complete'),
        put = _lib.lookupFunction<_PutC, KdPutDart>('kd_put'),
        get = _lib.lookupFunction<_GetC, KdGetDart>('kd_get'),
        list = _lib.lookupFunction<_ListC, KdListDart>('kd_list'),
        delete = _lib.lookupFunction<_DeleteC, KdDeleteDart>('kd_delete'),
        sync = _lib.lookupFunction<_SyncC, KdSyncDart>('kd_sync'),
        queueStats =
            _lib.lookupFunction<_QueueStatsC, KdQueueStatsDart>('kd_queue_stats'),
        vaultEnable =
            _lib.lookupFunction<_VaultEnableC, KdVaultEnableDart>('kd_vault_enable'),
        vaultDisable =
            _lib.lookupFunction<_VaultEnableC, KdVaultEnableDart>('kd_vault_disable'),
        vaultStatus =
            _lib.lookupFunction<_VaultStatusC, KdVaultStatusDart>('kd_vault_status'),
        statusSubscribe = _lib.lookupFunction<_StatusSubscribeC,
            KdStatusSubscribeDart>('kd_status_subscribe'),
        statusUnsubscribe = _lib.lookupFunction<_StatusUnsubscribeC,
            KdStatusUnsubscribeDart>('kd_status_unsubscribe'),
        statusLast =
            _lib.lookupFunction<_StatusLastC, KdStatusLastDart>('kd_status_last'),
        errorMessage = _lib
            .lookupFunction<_ErrorMessageC, KdErrorMessageDart>('kd_error_message'),
        version = _lib.lookupFunction<_VersionC, KdVersionDart>('kd_version');

  final ffi.DynamicLibrary _lib;

  /// The loaded library (kept so hosts can dispose it if they own the path).
  ffi.DynamicLibrary get library => _lib;

  final KdClientNewDart clientNew;
  final KdClientFreeDart clientFree;
  final KdProviderCountDart providerCount;
  final KdProviderInfoGetDart providerInfoGet;
  final KdProviderProbeDart providerProbe;
  final KdProviderConnectDart providerConnect;
  final KdProviderDisconnectDart providerDisconnect;
  final KdProviderFreeDart providerFree;
  final KdOAuthStartDart oauthStart;
  final KdOAuthCompleteDart oauthComplete;
  final KdPutDart put;
  final KdGetDart get;
  final KdListDart list;
  final KdDeleteDart delete;
  final KdSyncDart sync;
  final KdQueueStatsDart queueStats;
  final KdVaultEnableDart vaultEnable;
  final KdVaultEnableDart vaultDisable;
  final KdVaultStatusDart vaultStatus;
  final KdStatusSubscribeDart statusSubscribe;
  final KdStatusUnsubscribeDart statusUnsubscribe;
  final KdStatusLastDart statusLast;
  final KdErrorMessageDart errorMessage;
  final KdVersionDart version;

  /// Loads `libkylindriver` from an explicit call-site path or the app-owned
  /// package/build bundle. No module-location environment variable is read.
  static KdBindings open({String? libraryPath}) {
    return KdBindings._(libraryPath != null
        ? ffi.DynamicLibrary.open(libraryPath)
        : _openPlatformLibrary());
  }

  static ffi.DynamicLibrary _openPlatformLibrary() {
    if (Platform.isIOS) {
      // iOS links the static XCFramework slice into the app binary, so the
      // entry points live in the process image — Apple forbids side-loading a
      // downloaded dylib.
      return ffi.DynamicLibrary.process();
    }
    if (Platform.isAndroid) {
      // The APK/AAR provides `libkylindriver.so` under `nativeLibraryDir`;
      // the bare name is the platform's package-provided loader contract.
      return ffi.DynamicLibrary.open('libkylindriver.so');
    }
    return ffi.DynamicLibrary.open(_defaultLibraryPath());
  }

  static String _defaultLibraryPath() {
    final name = _libraryName();
    final searched = <String>[];
    // Both the app's CWD (repo root when running from there) and the package's
    // own position inside the repo (tests run from wrappers/dart/) are probed.
    for (final root in <String>['.', '../..']) {
      for (final profile in <String>['release', 'debug']) {
        final target = File('$root/target/$profile/$name');
        searched.add(target.absolute.path);
        if (target.existsSync()) return target.absolute.path;
      }
      // `build.py package` names its output after the platform slug
      // (`darwin-arm64`, `linux-x64`, `windows-x64`), so enumerate instead of
      // guessing names that change with host and arch.
      final buildRoot = Directory('$root/build');
      if (!buildRoot.existsSync()) continue;
      final List<Directory> dirs;
      try {
        dirs = buildRoot.listSync().whereType<Directory>().toList()
          ..sort((a, b) => a.path.compareTo(b.path));
      } on FileSystemException {
        continue;
      }
      for (final dir in dirs) {
        for (final profile in <String>['release', 'debug']) {
          final nested = File('${dir.path}/$profile/lib/$name');
          searched.add(nested.absolute.path);
          if (nested.existsSync()) return nested.absolute.path;
        }
        final packaged = File('${dir.path}/$name');
        searched.add(packaged.absolute.path);
        if (packaged.existsSync()) return packaged.absolute.path;
      }
    }
    throw StateError(
      'native module kylindriver-core ($name) was not found in the app-owned '
      'bundle. Build it with `python scripts/build.py build` or install the '
      'packaged app. Searched:\n  ${searched.join('\n  ')}',
    );
  }

  static String _libraryName() {
    if (Platform.isMacOS) return 'libkylindriver.dylib';
    if (Platform.isWindows) return 'kylindriver.dll';
    return 'libkylindriver.so';
  }
}

/// Reads a NUL-terminated UTF-8 buffer of fixed size (a C `char[N]`).
String readFixedUtf8(ffi.Array<ffi.Uint8> buffer) {
  final view = buffer.elements; // full-capacity Uint8List view of the char[N]
  var end = 0;
  while (end < view.length && view[end] != 0) {
    end++;
  }
  // allowMalformed mirrors the reference wrapper's "replace" decoding.
  return utf8.decode(view.sublist(0, end), allowMalformed: true);
}
