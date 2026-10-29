// High-level client facade over `KdBindings`, mirroring
// `wrappers/python/kylindriver/__init__.py`. All storage, sync, conflict and
// crypto behaviour lives in the Rust core; this file only marshals.

import 'dart:convert' show json, utf8;
import 'dart:ffi' as ffi;
import 'dart:typed_data';

import 'package:ffi/ffi.dart' as pkgffi;

import 'bindings.dart';
import 'error.dart';

/// One compiled-in provider row for the chooser (ui_design.md §4.1).
typedef ProviderRow = ({String kind, String label, String displayName, bool available});

/// Raw status event decoded from `kd_status_event` (tech_design.md §3.10).
typedef StatusEvent = ({
  int kind,
  String state,
  String providerId,
  int pending,
  int total,
  int errorCode,
  String message,
});

/// The resolved `libkylindriver` handle; create one per isolate with [open].
///
/// Quick start (the doc-test shape of the Python reference wrapper):
///
/// ```dart
/// final client = StorageClient.open(dataDir: './data');
/// final provider = client.connect(
///   kind: 'webdav',
///   label: 'Home NAS',
///   endpoint: 'https://nas.example/dav/',
///   username: 'alice',
///   password: 'app-password',
/// );
/// provider.put('notes/today.md', utf8.encode('hello'));
/// ```
class StorageClient {
  /// Loads the library (see [KdBindings.open]) and creates a core client.
  ///
  /// [dataDir] is where the core keeps its local cache and queue; it must
  /// outlive no call — the string is copied before `kd_client_new` returns.
  factory StorageClient.open({
    required String dataDir,
    int intervalMs = 60000,
    bool onReconnect = true,
    bool meteredOk = true,
    int logLevel = 2,
    String? libraryPath,
  }) {
    final client = StorageClient._raw(KdBindings.open(libraryPath: libraryPath));
    final arena = pkgffi.Arena();
    try {
      final cfg = arena<KdClientConfig>();
      cfg.ref.dataDir = dataDir.toNativeUtf8(allocator: arena);
      cfg.ref.intervalMs = intervalMs;
      cfg.ref.onReconnect = onReconnect;
      cfg.ref.meteredOk = meteredOk;
      cfg.ref.logLevel = logLevel;
      cfg.ref.logger = ffi.nullptr;
      // The credential callbacks stay null: the core uses the OS secure store.
      cfg.ref.kvUser = ffi.nullptr;
      cfg.ref.kvGet = ffi.nullptr;
      cfg.ref.kvSet = ffi.nullptr;
      cfg.ref.kvDel = ffi.nullptr;
      cfg.ref.kvList = ffi.nullptr;
      final out = arena<ffi.Pointer<ffi.Void>>();
      client._check(client._b.clientNew(cfg, out), 'client_new');
      client._handle = out.value;
    } finally {
      arena.releaseAll();
    }
    return client;
  }

  StorageClient._raw(this._b);

  final KdBindings _b;

  ffi.Pointer<ffi.Void> _handle = ffi.nullptr;
  final List<Provider> _providers = [];
  ffi.NativeCallable<KdStatusCbNative>? _statusCallable;
  void Function(StatusEvent)? _statusSink;
  bool _closed = false;

  /// Packed core version (`0x00MMmmpp`), from `kd_version`.
  int get version => _b.version();

  /// Static core message for a `kd_result` code, from `kd_error_message`.
  String errorMessage(int code) => _b.errorMessage(code).toDartString();

  void _check(int code, String operation) {
    if (code != kdOk) {
      throw KylinDriverError(code, errorMessage(code), operation);
    }
  }

  ffi.Pointer<ffi.Void> get _ptr {
    if (_closed || _handle == ffi.nullptr) {
      throw StateError('client is closed');
    }
    return _handle;
  }

  bool get _isOpen => !_closed && _handle != ffi.nullptr;

  // -- lifecycle ---------------------------------------------------------

  /// Closes every provider handle (non-destructive), unsubscribes the status
  /// callback and frees the core client. Idempotent.
  void close() {
    if (_closed) return;
    Object? firstError;
    for (final provider in List.of(_providers)) {
      try {
        provider.close();
      } catch (err) {
        firstError ??= err;
      }
    }
    _providers.clear();
    offStatus();
    if (_handle != ffi.nullptr) {
      _b.clientFree(_handle);
      _handle = ffi.nullptr;
    }
    // `kd_client_free` joins the sync worker, so no native call can be inside
    // the trampoline any more: the listener is safe to release here, and not a
    // moment earlier (see [offStatus]).
    _statusCallable?.close();
    _statusCallable = null;
    _closed = true;
    if (firstError != null) throw firstError;
  }

  // -- provider chooser --------------------------------------------------

  /// The chooser rows for this build: compiled-in providers that are usable
  /// right now (ui_design.md §4.1 — "absent connectors are simply not listed,
  /// e.g. iCloud off Apple platforms"). The core reports every compiled-in kind
  /// and flags whether it can run here; unavailable ones are dropped. [ProviderRow.available]
  /// is therefore always true for a row returned here.
  List<ProviderRow> providers() {
    final arena = pkgffi.Arena();
    try {
      final countOut = arena<ffi.Uint32>();
      _check(_b.providerCount(_ptr, countOut), 'provider_count');
      final rows = <ProviderRow>[];
      final info = arena<KdProviderInfo>();
      for (var i = 0; i < countOut.value; i++) {
        _check(_b.providerInfoGet(_ptr, i, info), 'provider_info');
        final row = (
          kind: readFixedUtf8(info.ref.kind),
          label: readFixedUtf8(info.ref.label),
          displayName: readFixedUtf8(info.ref.displayName),
          available: info.ref.available,
        );
        if (row.available) rows.add(row);
      }
      return rows;
    } finally {
      arena.releaseAll();
    }
  }

  ({bool available, String detail}) probe(String kind) {
    final arena = pkgffi.Arena();
    try {
      final result = arena<KdProbeResult>();
      _check(_b.providerProbe(_ptr, kind.toNativeUtf8(allocator: arena), result),
          'provider_probe');
      return (available: result.ref.available, detail: readFixedUtf8(result.ref.detail));
    } finally {
      arena.releaseAll();
    }
  }

  // -- connect -----------------------------------------------------------

  Provider connect({
    required String kind,
    String? label,
    String? endpoint,
    String? username,
    String? password,
  }) {
    final arena = pkgffi.Arena();
    try {
      final request = arena<KdConnectRequest>();
      request.ref.kind = kind.toNativeUtf8(allocator: arena);
      request.ref.label =
          label == null ? ffi.nullptr : label.toNativeUtf8(allocator: arena);
      request.ref.endpoint =
          endpoint == null ? ffi.nullptr : endpoint.toNativeUtf8(allocator: arena);
      request.ref.username =
          username == null ? ffi.nullptr : username.toNativeUtf8(allocator: arena);
      request.ref.password =
          password == null ? ffi.nullptr : password.toNativeUtf8(allocator: arena);
      final out = arena<ffi.Pointer<ffi.Void>>();
      _check(_b.providerConnect(_ptr, request, out), 'provider_connect');
      final provider = Provider(this, out.value);
      _providers.add(provider);
      return provider;
    } finally {
      arena.releaseAll();
    }
  }

  /// Builds the PKCE authorize URL for an OAuth provider (google/onedrive/
  /// huawei). Uses the ABI's two-call capacity protocol.
  String oauthStart(String kind) {
    final arena = pkgffi.Arena();
    try {
      final kindPtr = kind.toNativeUtf8(allocator: arena);
      final needed = arena<ffi.Uint32>();
      var code = _b.oauthStart(_ptr, kindPtr, ffi.nullptr, 0, needed);
      if (code != kdEBufferTooSmall) _check(code, 'oauth_start');
      final buf = arena<ffi.Uint8>(needed.value);
      _check(_b.oauthStart(_ptr, kindPtr, buf, needed.value, needed), 'oauth_start');
      return _readNBytes(buf, needed.value);
    } finally {
      arena.releaseAll();
    }
  }

  void oauthComplete(String redirectUrl) {
    final arena = pkgffi.Arena();
    try {
      _check(_b.oauthComplete(_ptr, redirectUrl.toNativeUtf8(allocator: arena)),
          'oauth_complete');
    } finally {
      arena.releaseAll();
    }
  }

  // -- queue / status ----------------------------------------------------

  /// Pending queue depth and, when non-zero, the oldest queued item's
  /// timestamp (absolute epoch milliseconds, not a duration).
  ({int pending, int? oldestTimestampMs}) queueStats() {
    final arena = pkgffi.Arena();
    try {
      final pending = arena<ffi.Uint32>();
      final oldest = arena<ffi.Uint64>();
      _check(_b.queueStats(_ptr, pending, oldest), 'queue_stats');
      return (
        pending: pending.value,
        oldestTimestampMs: pending.value == 0 ? null : oldest.value,
      );
    } finally {
      arena.releaseAll();
    }
  }

  /// Subscribes to status events. The core fires the native callback on a
  /// worker thread; the `NativeCallable.listener` trampolines it onto this
  /// isolate's event loop, so UI state updates (ValueNotifier/setState) are
  /// safe inside [callback]. Only one subscription exists — like the ABI.
  ///
  /// Exceptions thrown by [callback] are host bugs and are reported to the
  /// isolate (they cannot unwind into C — a listener call is deferred).
  void onStatus(void Function(StatusEvent event) callback) {
    // Resolve the handle first: a closed client must throw before a listener
    // callable (native port + closure) is allocated.
    final handle = _ptr;
    offStatus();
    _statusSink = callback;
    final callable = _trampolineCallable();
    final arena = pkgffi.Arena();
    try {
      _check(_b.statusSubscribe(handle, callable.nativeFunction, ffi.nullptr),
          'status_subscribe');
    } catch (_) {
      _statusSink = null;
      rethrow;
    } finally {
      arena.releaseAll();
    }
  }

  ffi.NativeCallable<KdStatusCbNative> _trampolineCallable() {
    final existing = _statusCallable;
    if (existing != null) return existing;
    final callable = ffi.NativeCallable<KdStatusCbNative>.listener(_statusTrampoline);
    _statusCallable = callable;
    return callable;
  }

  /// Unsubscribes the core callback, keeping the native trampoline alive.
  ///
  /// `kd_status_unsubscribe` only clears the hub's sink slot; the hub clones
  /// that sink before releasing its lock, so an emit can still be in flight
  /// when this returns, and `NativeCallable.close()` is undefined while the
  /// native function may still run. The callable therefore lives until [close],
  /// right after `kd_client_free` has joined the sync worker.
  void offStatus() {
    if (_statusSink == null) return;
    _statusSink = null;
    if (!_closed) {
      // Best effort — mirrors the reference wrapper (never throws here).
      try {
        _check(_b.statusUnsubscribe(_ptr), 'status_unsubscribe');
      } catch (_) {/* already gone */}
    }
  }

  /// The event the core retained last, or null when none has fired yet.
  ///
  /// Safe from any isolate: it copies the hub's own event instead of touching
  /// the pointer handed to the native callback (see `kd_status_last`). Use it
  /// to seed a widget that appears after the event that matters.
  StatusEvent? lastStatus() => _isOpen ? _readLastStatus() : null;

  StatusEvent? _readLastStatus() {
    final out = pkgffi.calloc<KdStatusEvent>();
    try {
      if (_b.statusLast(_handle, out) != kdOk) return null;
      return _decodeStatus(out.ref);
    } finally {
      pkgffi.calloc.free(out);
    }
  }

  static StatusEvent _decodeStatus(KdStatusEvent e) => (
        kind: e.kind,
        state: statusNameFor(e.kind),
        providerId: readFixedUtf8(e.providerId),
        pending: e.pending,
        total: e.total,
        errorCode: e.errorCode,
        message: readFixedUtf8(e.message),
      );

  void _statusTrampoline(ffi.Pointer<ffi.Void> userData, ffi.Pointer<KdStatusEvent> event) {
    // `NativeCallable.listener` defers this to the isolate event loop, so the
    // native `event` pointer is already invalid here. Treat the callback as a
    // wake-up and read the hub's retained event instead of dereferencing it.
    final sink = _statusSink;
    if (sink == null || !_isOpen) return;
    final decoded = _readLastStatus();
    if (decoded != null) sink(decoded);
  }

  // -- internal helpers --------------------------------------------------

  static String _readNBytes(ffi.Pointer<ffi.Uint8> buf, int len) {
    final bytes = Uint8List(len);
    for (var i = 0; i < len; i++) {
      bytes[i] = (buf + i).value;
    }
    return utf8.decode(bytes, allowMalformed: true);
  }

  Uint8List _readOutBytes(ffi.Pointer<ffi.Uint8> buf, int len) {
    final bytes = Uint8List(len);
    for (var i = 0; i < len; i++) {
      bytes[i] = (buf + i).value;
    }
    return bytes;
  }

  void _forget(Provider provider) => _providers.remove(provider);
}

/// String status names mirroring `STATUS_NAMES` of the Python wrapper.
String statusNameFor(int kind) => switch (kind) {
      statusIdle => 'idle',
      statusSyncing => 'syncing',
      statusProgress => 'progress',
      statusError => 'error',
      statusAuthRequired => 'auth_required',
      _ => 'unknown_$kind',
    };

/// A connected provider handle. [close] is non-destructive (drops the handle
/// only); [remove] deletes the stored configuration and credentials.
class Provider {
  Provider(this._client, this._handle);

  final StorageClient _client;
  ffi.Pointer<ffi.Void> _handle;
  bool _closed = false;

  KdBindings get _b => _client._b;

  ffi.Pointer<ffi.Void> get _ptr {
    if (_closed) throw StateError('provider is closed');
    return _handle;
  }

  /// Releases the handle without touching the provider or its credentials.
  void close() {
    if (_closed) return;
    _b.providerFree(_handle);
    _handle = ffi.nullptr;
    _closed = true;
    _client._forget(this);
  }

  /// Deletes this provider's configuration and stored credentials.
  void remove() {
    if (_closed) throw StateError('provider is closed');
    // `kd_provider_disconnect` releases the native handle on success *and* on
    // failure, so our pointer is dead either way: drop it before the result
    // check, otherwise a throw leaves a dangling handle for later calls and
    // for [StorageClient.close] (double free).
    final clientPtr = _client._ptr;
    final handle = _handle;
    _handle = ffi.nullptr;
    _closed = true;
    _client._forget(this);
    _client._check(_b.providerDisconnect(clientPtr, handle), 'provider_disconnect');
  }

  /// Writes bytes locally; the sync worker uploads them.
  void put(String path, List<int> data) {
    final bytes = data is Uint8List ? data : Uint8List.fromList(data);
    final arena = pkgffi.Arena();
    try {
      final pathPtr = path.toNativeUtf8(allocator: arena);
      ffi.Pointer<ffi.Uint8> dataPtr = ffi.nullptr;
      if (bytes.isNotEmpty) {
        dataPtr = arena<ffi.Uint8>(bytes.length);
        for (var i = 0; i < bytes.length; i++) {
          (dataPtr + i).value = bytes[i];
        }
      }
      _client._check(
          _b.put(_client._ptr, _ptr, pathPtr, dataPtr, bytes.length), 'put');
    } finally {
      arena.releaseAll();
    }
  }

  /// Reads bytes locally, downloading from the provider on a cache miss.
  /// Two-call capacity protocol like the reference wrapper.
  Uint8List get(String path) {
    final arena = pkgffi.Arena();
    try {
      final pathPtr = path.toNativeUtf8(allocator: arena);
      final needed = arena<ffi.Uint64>();
      var code = _b.get(_client._ptr, _ptr, pathPtr, ffi.nullptr, 0, needed);
      if (code != kdEBufferTooSmall) _client._check(code, 'get');
      final buf = arena<ffi.Uint8>(needed.value == 0 ? 1 : needed.value);
      _client._check(
          _b.get(_client._ptr, _ptr, pathPtr, buf, needed.value, needed), 'get');
      return _client._readOutBytes(buf, needed.value);
    } finally {
      arena.releaseAll();
    }
  }

  /// The core listing JSON decoded to a Map (`items` / `next` keys).
  Map<String, dynamic> list({String prefix = ''}) {
    final arena = pkgffi.Arena();
    try {
      final pathPtr = prefix.toNativeUtf8(allocator: arena);
      final page = arena<KdListPage>();
      final needed = arena<ffi.Uint32>();
      var code = _b.list(_client._ptr, _ptr, pathPtr, page, ffi.nullptr, 0, needed);
      if (code != kdEBufferTooSmall) _client._check(code, 'list');
      final buf = arena<ffi.Uint8>(needed.value == 0 ? 1 : needed.value);
      _client._check(
          _b.list(_client._ptr, _ptr, pathPtr, page, buf, needed.value, needed),
          'list');
      final jsonText = StorageClient._readNBytes(buf, needed.value);
      return (json.decode(jsonText) as Map).cast<String, dynamic>();
    } finally {
      arena.releaseAll();
    }
  }

  void delete(String path) {
    final arena = pkgffi.Arena();
    try {
      _client._check(
          _b.delete(_client._ptr, _ptr, path.toNativeUtf8(allocator: arena)), 'delete');
    } finally {
      arena.releaseAll();
    }
  }

  /// Requests a sync pass now (the core also runs one on its schedule).
  void sync({bool restoreProbe = false}) {
    final arena = pkgffi.Arena();
    try {
      final options = arena<KdSyncOptions>();
      options.ref.restoreProbe = restoreProbe;
      _client._check(_b.sync(_client._ptr, _ptr, options), 'sync');
    } finally {
      arena.releaseAll();
    }
  }

  /// Turns the privacy lock on for this provider (ui_design.md §4.5).
  void vaultEnable(String passphrase) {
    _vault(_b.vaultEnable, passphrase, 'vault_enable');
  }

  void vaultDisable(String passphrase) {
    _vault(_b.vaultDisable, passphrase, 'vault_disable');
  }

  void _vault(int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<ffi.Void>,
      ffi.Pointer<pkgffi.Utf8>) fn, String passphrase, String operation) {
    final arena = pkgffi.Arena();
    try {
      final ptr = passphrase.toNativeUtf8(allocator: arena);
      try {
        _client._check(fn(_client._ptr, _ptr, ptr), operation);
      } finally {
        // Wipe the UTF-8 bytes before the arena returns the buffer to the OS.
        final bytes = ptr.cast<ffi.Uint8>();
        final encoded = utf8.encode(passphrase).length;
        for (var i = 0; i < encoded; i++) {
          (bytes + i).value = 0;
        }
      }
    } finally {
      arena.releaseAll();
    }
  }

  bool vaultStatus() {
    final arena = pkgffi.Arena();
    try {
      final enabled = arena<ffi.Bool>();
      _client._check(_b.vaultStatus(_client._ptr, _ptr, enabled), 'vault_status');
      return enabled.value;
    } finally {
      arena.releaseAll();
    }
  }
}
