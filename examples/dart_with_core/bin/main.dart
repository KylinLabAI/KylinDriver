// KylinDriver core-only Dart example.
//
// Calls the `libkylindriver` C ABI directly through `dart:ffi` — no language
// wrapper, no Rust toolchain at run time. Mirrors examples/core_only_cpp:
// list the compiled-in providers, then (when credentials are supplied)
// connect a WebDAV account and put / get / delete one item.
//
// Usage:
//   dart run bin/main.dart <data_dir> [webdav_endpoint username password]
//
// The native module is resolved from the app-owned `build/` or installed
// package bundle; no module-location environment variable is used.
//
// The endpoint must be a WebDAV collection URL (for example
// https://nas.example/dav/). `kd_put` / `kd_delete` return before the network
// upload; the core's sync worker flushes in the background.

import 'dart:ffi' as ffi;
import 'dart:io' show Directory, File, Platform, exit, stderr;

import 'package:ffi/ffi.dart' as pkgffi;

// Result codes (tech_design.md §3.8). KD_OK is 0; the size probe returns
// KD_E_BUFFER_TOO_SMALL (2) by design.
const int kdOk = 0;
const int kdEBufferTooSmall = 2;

// MARK: - Structs (byte-for-byte mirror of build/include/kylindriver.h)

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

  // logger + the four optional kv callbacks stay null: a null function
  // pointer is layout-identical to a null void*.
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

final class KdConnectRequest extends ffi.Struct {
  external ffi.Pointer<pkgffi.Utf8> kind;
  external ffi.Pointer<pkgffi.Utf8> label;
  external ffi.Pointer<pkgffi.Utf8> endpoint;
  external ffi.Pointer<pkgffi.Utf8> username;
  external ffi.Pointer<pkgffi.Utf8> password;
}

// MARK: - Native signatures

// Native (`C`) signatures use the ffi types; Dart-visible (`Dart`) signatures
// use plain `int`/`void` and are what the rest of the example calls.

typedef _ClientNewC = ffi.Int32 Function(
    ffi.Pointer<KdClientConfig>, ffi.Pointer<ffi.Pointer<ffi.Void>>);
typedef _ClientNewDart = int Function(
    ffi.Pointer<KdClientConfig>, ffi.Pointer<ffi.Pointer<ffi.Void>>);
typedef _ClientFreeC = ffi.Void Function(ffi.Pointer<ffi.Void>);
typedef _ClientFreeDart = void Function(ffi.Pointer<ffi.Void>);
typedef _ProviderCountC = ffi.Int32 Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Uint32>);
typedef _ProviderCountDart = int Function(
    ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Uint32>);
typedef _ProviderInfoGetC = ffi.Int32 Function(
    ffi.Pointer<ffi.Void>, ffi.Uint32, ffi.Pointer<KdProviderInfo>);
typedef _ProviderInfoGetDart = int Function(
    ffi.Pointer<ffi.Void>, int, ffi.Pointer<KdProviderInfo>);
typedef _ProviderConnectC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<KdConnectRequest>, ffi.Pointer<ffi.Pointer<ffi.Void>>);
typedef _ProviderConnectDart = int Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<KdConnectRequest>, ffi.Pointer<ffi.Pointer<ffi.Void>>);
typedef _ProviderFreeC = ffi.Void Function(ffi.Pointer<ffi.Void>);
typedef _ProviderFreeDart = void Function(ffi.Pointer<ffi.Void>);
typedef _PutC = ffi.Int32 Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, ffi.Uint64);
typedef _PutDart = int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, int);
typedef _GetC = ffi.Int32 Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, ffi.Uint64,
    ffi.Pointer<ffi.Uint64>);
typedef _GetDart = int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
    ffi.Pointer<pkgffi.Utf8>, ffi.Pointer<ffi.Uint8>, int,
    ffi.Pointer<ffi.Uint64>);
typedef _DeleteC = ffi.Int32 Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.Void>, ffi.Pointer<pkgffi.Utf8>);
typedef _DeleteDart = int Function(ffi.Pointer<ffi.Void>,
    ffi.Pointer<ffi.Void>, ffi.Pointer<pkgffi.Utf8>);
typedef _ErrorMessageC = ffi.Pointer<pkgffi.Utf8> Function(ffi.Int32);
typedef _ErrorMessageDart = ffi.Pointer<pkgffi.Utf8> Function(int);
typedef _VersionC = ffi.Uint32 Function();
typedef _VersionDart = int Function();

class _Api {
  _Api(ffi.DynamicLibrary lib)
      : clientNew = lib.lookupFunction<_ClientNewC, _ClientNewDart>(
            'kd_client_new'),
        clientFree = lib.lookupFunction<_ClientFreeC, _ClientFreeDart>(
            'kd_client_free'),
        providerCount = lib.lookupFunction<_ProviderCountC, _ProviderCountDart>(
            'kd_provider_count'),
        providerInfoGet = lib.lookupFunction<_ProviderInfoGetC,
            _ProviderInfoGetDart>('kd_provider_info_get'),
        providerConnect = lib.lookupFunction<_ProviderConnectC,
            _ProviderConnectDart>('kd_provider_connect'),
        providerFree = lib.lookupFunction<_ProviderFreeC, _ProviderFreeDart>(
            'kd_provider_free'),
        put = lib.lookupFunction<_PutC, _PutDart>('kd_put'),
        get = lib.lookupFunction<_GetC, _GetDart>('kd_get'),
        delete = lib.lookupFunction<_DeleteC, _DeleteDart>('kd_delete'),
        errorMessage = lib.lookupFunction<_ErrorMessageC, _ErrorMessageDart>(
            'kd_error_message'),
        version = lib.lookupFunction<_VersionC, _VersionDart>('kd_version');

  final _ClientNewDart clientNew;
  final _ClientFreeDart clientFree;
  final _ProviderCountDart providerCount;
  final _ProviderInfoGetDart providerInfoGet;
  final _ProviderConnectDart providerConnect;
  final _ProviderFreeDart providerFree;
  final _PutDart put;
  final _GetDart get;
  final _DeleteDart delete;
  final _ErrorMessageDart errorMessage;
  final _VersionDart version;

  String message(int code) => errorMessage(code).toDartString();
}

String _libraryName() {
  if (Platform.isWindows) return 'kylindriver.dll';
  if (Platform.isMacOS) return 'libkylindriver.dylib';
  return 'libkylindriver.so';
}

ffi.DynamicLibrary _openCore() {
  final name = _libraryName();
  final searched = <String>[];
  final roots = <String>[
    Platform.script.resolve('../../../').toFilePath(),
    Directory.current.path,
  ];
  for (final root in roots) {
    final buildRoot = Directory('$root/build');
    if (!buildRoot.existsSync()) continue;
    final dirs = buildRoot.listSync().whereType<Directory>().toList()
      ..sort((a, b) => a.path.compareTo(b.path));
    for (final dir in dirs) {
      for (final relative in <String>['bin/$name', 'lib/$name', 'release/lib/$name', name]) {
        final candidate = File('${dir.path}/$relative');
        searched.add(candidate.path);
        if (candidate.existsSync()) return ffi.DynamicLibrary.open(candidate.path);
      }
    }
  }
  throw StateError(
    'native module kylindriver-core ($name) was not found in the app-owned '
    'bundle. Run `python scripts/build.py build` first. Searched:\n'
    '  ${searched.join('\n  ')}',
  );
}

String _fixedString(ffi.Array<ffi.Uint8> array, int length) {
  final buffer = StringBuffer();
  for (var i = 0; i < length; i++) {
    final code = array[i];
    if (code == 0) break;
    buffer.writeCharCode(code);
  }
  return buffer.toString();
}

int _fail(_Api api, String operation, int code) {
  stderr.writeln('$operation failed: ${api.message(code)} ($code)');
  return 1;
}

void main(List<String> args) {
  if (args.isEmpty) {
    stderr.writeln('usage: dart run bin/main.dart <data_dir> '
        '[webdav_endpoint username password]');
    stderr.writeln('       (build the app-owned native module first)');
    exit(2);
  }

  final api = _Api(_openCore());
  print('KylinDriver ABI version: 0x${api.version().toRadixString(16).padLeft(8, '0')}');

  final arena = pkgffi.Arena();
  int code;
  try {
    final config = arena<KdClientConfig>();
    config.ref
      ..dataDir = args[0].toNativeUtf8(allocator: arena)
      ..intervalMs = 60000
      ..onReconnect = true
      ..meteredOk = true
      ..logLevel = 2;

    final clientOut = arena<ffi.Pointer<ffi.Void>>();
    code = api.clientNew(config, clientOut);
    if (code != kdOk) {
      exit(_fail(api, 'kd_client_new', code));
    }
    final client = clientOut.value;

    final countOut = arena<ffi.Uint32>();
    code = api.providerCount(client, countOut);
    if (code != kdOk) {
      exit(_fail(api, 'kd_provider_count', code));
    }
    print('Providers (${countOut.value}):');
    for (var i = 0; i < countOut.value; i++) {
      final info = arena<KdProviderInfo>();
      code = api.providerInfoGet(client, i, info);
      if (code != kdOk) {
        exit(_fail(api, 'kd_provider_info_get', code));
      }
      final available = info.ref.available ? 'available' : 'not on this device';
      print('  ${_fixedString(info.ref.kind, 32).padRight(20)}'
          ' ${_fixedString(info.ref.displayName, 96).padRight(24)} $available');
    }

    ffi.Pointer<ffi.Void>? provider;
    try {
      if (args.length >= 4) {
        final request = arena<KdConnectRequest>();
        request.ref
          ..kind = 'webdav'.toNativeUtf8(allocator: arena)
          ..label = 'Example NAS'.toNativeUtf8(allocator: arena)
          ..endpoint = args[1].toNativeUtf8(allocator: arena)
          ..username = args[2].toNativeUtf8(allocator: arena)
          ..password = args[3].toNativeUtf8(allocator: arena);

        final providerOut = arena<ffi.Pointer<ffi.Void>>();
        code = api.providerConnect(client, request, providerOut);
        if (code != kdOk) {
          exit(_fail(api, 'kd_provider_connect', code));
        }
        provider = providerOut.value;

        const path = 'hello.txt';
        final payload = 'hello from dart:ffi'.toNativeUtf8(allocator: arena);
        code = api.put(client, provider, path.toNativeUtf8(allocator: arena),
            payload.cast<ffi.Uint8>(), payload.length);
        if (code != kdOk) {
          exit(_fail(api, 'kd_put', code));
        }
        print('put $path (local-first)');

        final needed = arena<ffi.Uint64>();
        code = api.get(client, provider, path.toNativeUtf8(allocator: arena),
            ffi.nullptr, 0, needed);
        if (code != kdEBufferTooSmall) {
          exit(_fail(api, 'kd_get (size query)', code));
        }
        final buffer = arena<ffi.Uint8>(needed.value).cast<ffi.Uint8>();
        code = api.get(client, provider, path.toNativeUtf8(allocator: arena),
            buffer, needed.value, needed);
        if (code != kdOk) {
          exit(_fail(api, 'kd_get', code));
        }
        final text = String.fromCharCodes(
            List<int>.generate(needed.value, (i) => buffer[i]));
        print('get $path -> $text');

        code = api.delete(
            client, provider, path.toNativeUtf8(allocator: arena));
        if (code != kdOk) {
          exit(_fail(api, 'kd_delete', code));
        }
        print('delete $path (queued)');
      } else {
        print('(pass <webdav_endpoint> <username> <password> to run the '
            'put/get/delete round-trip)');
      }
    } finally {
      // Releasing the handle keeps the provider row and its credentials for
      // the next run; kd_provider_disconnect is the destructive variant.
      if (provider != null) api.providerFree(provider);
      api.clientFree(client);
    }
  } finally {
    arena.releaseAll();
  }
}
