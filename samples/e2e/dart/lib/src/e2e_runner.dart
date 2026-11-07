// The shared Dart corpus runner: the 11 op cases plus `XE-01` … `XE-20`.
//
// It mirrors `samples/e2e/java/.../E2ERunner.java` case for case: one frozen
// report document, so `test/runners/report.py diff --mode xl01` can prove the
// Dart binding observes exactly what every other language observes.
//
// Only `dart:io` is used for HTTP (the loopback control channel); the native
// C ABI is reached through the public `package:kylindriver` facade, dropping
// to the raw bindings where the Java reference runner does (null handles and
// the explicit-capacity read of XE-09).

import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:ffi' as ffi;
import 'dart:io';
import 'dart:isolate';
import 'dart:typed_data';

// Unprefixed so the `String.toNativeUtf8` extension is in scope.
import 'package:ffi/ffi.dart';
// Import the non-Flutter libraries directly: the umbrella `kylindriver.dart`
// also exports the UI widgets, which import `package:flutter`/`dart:ui` and
// cannot be compiled by a plain `dart run` CLI.
import 'package:kylindriver/src/bindings.dart' as raw;
import 'package:kylindriver/src/client.dart'
    show Provider, StatusEvent, StorageClient;
import 'package:kylindriver/src/error.dart' show KdCode, KylinDriverError;

/// The credentials the fixture always accepts (see `test/e2e/sample_stub.py`).
const String kdUser = 'alice';
const String kdPassword = 'app-password';

/// The report schema version pinned by `test/runners/report.py`.
const int reportSchemaVersion = 1;

/// `KdBindings` resolves this many entry points on construction.
const int resolvedCoreSymbols = 24;

/// Raised for anything that prevents the suite from running at all.
class E2ESetupException implements Exception {
  E2ESetupException(this.message);

  final String message;

  @override
  String toString() => message;
}

/// One case verdict in the report.
class E2ECaseResult {
  const E2ECaseResult({
    required this.id,
    required this.status,
    required this.detail,
    this.code,
  });

  factory E2ECaseResult.fromJson(Map<String, Object?> json) => E2ECaseResult(
        id: json['id']! as String,
        status: json['status']! as String,
        detail: json['detail']! as String,
        code: json['code'] as String?,
      );

  final String id;
  final String status;
  final String detail;
  final String? code;

  bool get passed => status == 'pass';

  Map<String, Object?> toJson() => <String, Object?>{
        'id': id,
        'status': status,
        'detail': detail,
        if (code != null && code!.isNotEmpty) 'code': code,
      };
}

/// The report document plus typed accessors for the sample UIs.
class E2EReport {
  E2EReport(this.document)
      : cases = List<E2ECaseResult>.unmodifiable(
          (document['cases']! as List<Object?>).map(
            (entry) => E2ECaseResult.fromJson(
              (entry! as Map<Object?, Object?>).cast<String, Object?>(),
            ),
          ),
        );

  final Map<String, Object?> document;
  final List<E2ECaseResult> cases;

  int get failed => cases.where((entry) => !entry.passed).length;

  String get platform => document['platform']! as String;

  String get language => document['language']! as String;

  /// The report exactly as `test/runners/report.py` expects it on disk.
  String encode() => '${const JsonEncoder.withIndent('  ').convert(document)}\n';
}

/// Host and corpus settings, resolved from the environment (with a
/// compile-time `--dart-define` fallback for Flutter apps, which do not get a
/// process environment on mobile).
class E2EOptions {
  E2EOptions({
    this.stubUrl,
    this.controlUrl,
    String? caseListPath,
    String? platform,
    String? language,
    String? coreVersion,
  })  : caseListPath = caseListPath ?? 'test/case_lists/core.json',
        platform = platform ?? hostPlatform(),
        language = language ?? 'dart',
        coreVersion = coreVersion ?? 'unknown';

  factory E2EOptions.fromEnvironment() => E2EOptions(
        stubUrl: _setting('KYLINDRIVER_E2E_STUB'),
        controlUrl: _setting('KYLINDRIVER_E2E_CONTROL'),
        caseListPath: _setting('KYLINDRIVER_CASE_LIST'),
        platform: _setting('KYLINDRIVER_PLATFORM'),
        language: _setting('KYLINDRIVER_SAMPLE_LANGUAGE'),
        coreVersion: _setting('KYLINDRIVER_CORE_VERSION'),
      );

  final String? stubUrl;
  final String? controlUrl;
  final String caseListPath;
  final String platform;
  final String language;
  final String coreVersion;
}

/// The `<os>-<arch>` slug the report schema expects.
String hostPlatform() {
  final os = switch (Platform.operatingSystem) {
    'windows' => 'windows',
    'macos' => 'darwin',
    'linux' => 'linux',
    'android' => 'android',
    'ios' => 'ios',
    final String other => other,
  };
  // `Abi.current().toString()` renders lowercase names (`Abi(ios_arm64)`,
  // `Abi(macos_arm64)`, `Abi(windows_x64)`), so match case-insensitively.
  final abi = ffi.Abi.current().toString().toLowerCase();
  final arch = abi.contains('arm64') || abi.contains('aarch64') ? 'arm64' : 'x64';
  return '$os-$arch';
}

String? _setting(String name) {
  String? value;
  try {
    value = Platform.environment[name];
  } on UnsupportedError {
    // Mobile apps get no process environment; `--dart-define` is the channel.
    value = null;
  }
  if (value != null && value.trim().isNotEmpty) return value;
  final defined = _compileTimeDefine(name);
  return defined.isEmpty ? null : defined;
}

String _compileTimeDefine(String name) => switch (name) {
      'KYLINDRIVER_E2E_STUB' =>
        const String.fromEnvironment('KYLINDRIVER_E2E_STUB'),
      'KYLINDRIVER_E2E_CONTROL' =>
        const String.fromEnvironment('KYLINDRIVER_E2E_CONTROL'),
      'KYLINDRIVER_CASE_LIST' =>
        const String.fromEnvironment('KYLINDRIVER_CASE_LIST'),
      'KYLINDRIVER_PLATFORM' =>
        const String.fromEnvironment('KYLINDRIVER_PLATFORM'),
      'KYLINDRIVER_SAMPLE_LANGUAGE' =>
        const String.fromEnvironment('KYLINDRIVER_SAMPLE_LANGUAGE'),
      'KYLINDRIVER_CORE_VERSION' =>
        const String.fromEnvironment('KYLINDRIVER_CORE_VERSION'),
      'KYLINDRIVER_CRED_STORE' =>
        const String.fromEnvironment('KYLINDRIVER_CRED_STORE'),
      _ => '',
    };

/// Runs the corpus and returns the report. Every call starts from an empty
/// fixture (`POST /reset`), exactly like the Java and Rust runners.
class E2ERunner {
  E2ERunner._({
    required E2EOptions options,
    required raw.KdBindings bindings,
    required String stubUrl,
    required String controlUrl,
    required List<Map<String, dynamic>> opCases,
    required List<Map<String, dynamic>> e2eCases,
  })  : _options = options,
        _bindings = bindings,
        _stubUrl = stubUrl,
        _controlUrl = controlUrl,
        _opCases = opCases,
        _e2eCases = e2eCases;

  static Future<E2EReport> run({E2EOptions? options}) async {
    final runner = _create(options ?? E2EOptions.fromEnvironment());
    return E2EReport(await runner._buildReport());
  }

  static E2ERunner _create(E2EOptions options) {
    final stubUrl = options.stubUrl;
    final controlUrl = options.controlUrl;
    if (stubUrl == null ||
        stubUrl.trim().isEmpty ||
        controlUrl == null ||
        controlUrl.trim().isEmpty) {
      throw E2ESetupException(
        'KYLINDRIVER_E2E_STUB and KYLINDRIVER_E2E_CONTROL must point at '
        '`python test/e2e/sample_stub.py --json`',
      );
    }
    final credentialStore = _setting('KYLINDRIVER_CRED_STORE');
    if (credentialStore != 'memory') {
      stderr.writeln(
        'warning: KYLINDRIVER_CRED_STORE is not memory; the core may use the '
        'OS credential store',
      );
    }

    final corpusFile = _resolveCorpus(options.caseListPath);
    if (!corpusFile.existsSync()) {
      throw E2ESetupException(
        'case list not found: ${corpusFile.absolute.path}',
      );
    }
    final corpus =
        _map(json.decode(corpusFile.readAsStringSync(encoding: utf8)));
    final opCases = _mapList(corpus['cases']);
    final e2eCases = _mapList(_map(corpus['e2e'])['cases']);
    final byId = <String, Map<String, dynamic>>{
      for (final entry in opCases) entry['id'] as String: entry,
    };
    if (!byId.containsKey('XLANG-LIST-1') ||
        !byId.containsKey('XLANG-LIST-2')) {
      throw E2ESetupException('case list is missing the XLANG-LIST cases');
    }

    final bindings = raw.KdBindings.open();
    return E2ERunner._(
      options: options,
      bindings: bindings,
      stubUrl: stubUrl,
      controlUrl: controlUrl,
      opCases: opCases,
      e2eCases: e2eCases,
    );
  }

  final E2EOptions _options;
  final raw.KdBindings _bindings;
  final String _stubUrl;
  final String _controlUrl;
  final List<Map<String, dynamic>> _opCases;
  final List<Map<String, dynamic>> _e2eCases;

  final Map<String, Map<String, dynamic>> _opCaseById = {};
  final Map<String, String> _hashes = {};
  final Map<String, String> _errorCodes = {};
  List<String> _listOrder = <String>[];
  late final List<String> _rootListing;
  late final List<String> _notesListing;

  // -- report -------------------------------------------------------------

  Future<Map<String, Object?>> _buildReport() async {
    _opCaseById.addAll(<String, Map<String, dynamic>>{
      for (final entry in _opCases) entry['id'] as String: entry,
    });
    _rootListing = _strings(_opCaseById['XLANG-LIST-1']!['expected_paths']);
    _notesListing = _strings(_opCaseById['XLANG-LIST-2']!['expected_paths']);

    final cases = <E2ECaseResult>[];
    await _control('/reset', const <int>[]);

    final client = StorageClient.open(dataDir: _scratch('op-corpus').path);
    Provider? provider;
    try {
      final connected = client.connect(
        kind: 'webdav',
        label: 'webdav',
        endpoint: _stubUrl,
        username: kdUser,
        password: kdPassword,
      );
      provider = connected;
      cases.addAll(_runOpCorpus(connected));
    } finally {
      provider?.close();
      client.close();
    }

    for (final meta in _e2eCases) {
      final caseId = meta['id'] as String;
      await _control('/reset', const <int>[]);
      try {
        final result = await _runE2E(caseId, meta);
        cases.add(E2ECaseResult(
          id: caseId,
          status: 'pass',
          detail: result.detail,
          code: result.code,
        ));
      } on _CaseFailure catch (failure) {
        cases.add(E2ECaseResult(
          id: caseId,
          status: 'fail',
          detail: failure.message,
          code: failure.code,
        ));
      } catch (failure) {
        cases.add(E2ECaseResult(
          id: caseId,
          status: 'fail',
          detail: '${failure.runtimeType}: $failure',
        ));
      }
    }

    return <String, Object?>{
      'schema': reportSchemaVersion,
      'platform': _options.platform,
      'language': _options.language,
      'wrapper_version': 'n/a',
      'core_version': _options.coreVersion,
      'abi_version': _bindings.version(),
      'generated_at': _utcTimestamp(DateTime.now().toUtc()),
      'cases': cases.map((entry) => entry.toJson()).toList(),
      'hashes': SplayTreeMap<String, String>.from(_hashes),
      'list_order': List<String>.from(_listOrder),
      'error_codes': SplayTreeMap<String, String>.from(_errorCodes),
    };
  }

  Future<_Result> _runE2E(String caseId, Map<String, dynamic> meta) async {
    switch (caseId) {
      case 'XE-01':
        return _xe01(meta);
      case 'XE-02':
        return _xe02(meta);
      case 'XE-03':
        return _xe03(meta);
      case 'XE-04':
        return _xe04(meta);
      case 'XE-05':
        return _xe05(meta);
      case 'XE-06':
        return _storageCase('XLANG-PUT-1', 'XLANG-GET-1');
      case 'XE-07':
        return _storageCase('XLANG-PUT-2', 'XLANG-GET-2');
      case 'XE-08':
        return _storageCase('XLANG-PUT-3', 'XLANG-PUT-3');
      case 'XE-09':
        return _xe09(meta);
      case 'XE-10':
        return _xe10(meta);
      case 'XE-11':
        return _xe11(meta);
      case 'XE-12':
        return _xe12(meta);
      case 'XE-13':
        return _xe13(meta);
      case 'XE-14':
        return _xe14(meta);
      case 'XE-15':
        return _xe15(meta);
      case 'XE-16':
        return _xe16(meta);
      case 'XE-17':
        return _xe17(meta);
      case 'XE-18':
        return _xe18(meta);
      case 'XE-19':
        return _xe19(meta);
      case 'XE-20':
        return _xe20(meta);
      default:
        throw E2ESetupException('unknown case id $caseId');
    }
  }

  // -- op corpus ----------------------------------------------------------

  List<E2ECaseResult> _runOpCorpus(Provider provider) =>
      _opCases.map((entry) => _runOpCase(provider, entry)).toList();

  E2ECaseResult _runOpCase(
      Provider provider, Map<String, dynamic> entry) {
    final id = entry['id'] as String;
    final op = entry['op'] as String;
    final path = entry['path'] as String? ?? '';
    final expectError = entry['expect_error'] as String?;
    Uint8List? result;
    List<String>? paths;
    try {
      switch (op) {
        case 'put':
          final payload = _payloadFor(entry);
          provider.put(path, payload);
          result = payload;
          break;
        case 'get':
          result = provider.get(path);
          break;
        case 'list':
          paths = _paths(provider.list(prefix: path));
          break;
        case 'delete':
          provider.delete(path);
          break;
        default:
          throw E2ESetupException('unknown op $op');
      }
    } on KylinDriverError catch (failure) {
      if (expectError == null) {
        throw _CaseFailure(
          'unexpected ${failure.name} (${failure.message})',
        );
      }
      if (expectError != failure.name) {
        throw _CaseFailure('expected $expectError, got ${failure.name}');
      }
      return E2ECaseResult(
        id: id,
        status: 'pass',
        detail: 'typed error matched',
        code: failure.name,
      );
    }
    if (expectError != null) {
      throw _CaseFailure('expected $expectError, operation succeeded');
    }
    if (op == 'put' || op == 'get') {
      final digest = _sha256(result!);
      final expected = entry['sha256'];
      if (op == 'get' && expected != null && expected != digest) {
        throw _CaseFailure('sha256 $digest != $expected');
      }
      _hashes[path] = digest;
    } else if (op == 'list') {
      final expectedPaths = entry['expected_paths'];
      if (expectedPaths != null &&
          !_sameStrings(_strings(expectedPaths), paths ?? <String>[])) {
        throw _CaseFailure('paths $paths != $expectedPaths');
      }
      if (path.isEmpty) {
        _listOrder = List<String>.from(paths ?? <String>[]);
      }
    }
    return E2ECaseResult(
      id: id,
      status: 'pass',
      detail: 'operation matched the corpus',
    );
  }

  // -- XE cases -----------------------------------------------------------

  _Result _xe01(Map<String, dynamic> meta) {
    final version = _bindings.version();
    final wanted = _asLong(_expect(meta)['abi_version']);
    if (version != wanted) {
      throw _CaseFailure(
        'kd_version is 0x${_hex8(version)}, expected 0x${_hex8(wanted)}',
      );
    }
    final messages = <String, String>{};
    for (var code = 0; code <= 12; code++) {
      final message = _errorText(code);
      if (message.isEmpty) {
        throw _CaseFailure('kd_error_message($code) is empty');
      }
      messages[KdCode.name(code)] = message;
    }
    _errorCodes.addAll(messages);
    return _Result(
      'abi 0x${_hex8(version)}, $resolvedCoreSymbols symbols, 13 error texts',
      'KD_OK',
    );
  }

  _Result _xe02(Map<String, dynamic> meta) {
    final directory = _scratch('xe02');
    final client = StorageClient.open(dataDir: directory.path);
    if (!directory.existsSync()) {
      throw _CaseFailure('kd_client_new did not create the data dir');
    }
    client.close();
    _bindings.clientFree(ffi.nullptr);
    final out = calloc<ffi.Pointer<ffi.Void>>();
    try {
      _expectCode(
        _bindings.clientNew(ffi.nullptr, out),
        raw.kdEInvalidArg,
        'kd_client_new(null)',
      );
    } finally {
      calloc.free(out);
    }
    return const _Result(
      'create/free ok; null config typed; null free safe',
      'KD_OK',
    );
  }

  _Result _xe03(Map<String, dynamic> meta) {
    final client = _RawClient.open(_scratch('xe03').path, _bindings);
    try {
      final count = client.providerCount();
      final expect = _expect(meta);
      final wanted = _asLong(expect['provider_count']);
      if (count != wanted) {
        throw _CaseFailure(
          'kd_provider_count is $count, expected $wanted',
        );
      }
      final kinds = <String>[];
      for (var index = 0; index < count; index++) {
        final info = client.providerInfo(index);
        if (info.kind.isEmpty ||
            info.label.isEmpty ||
            info.displayName.isEmpty) {
          throw _CaseFailure(
            'provider $index has an empty kind/label/display name',
          );
        }
        kinds.add(info.kind);
        if (info.kind == 'webdav' && !info.available) {
          throw _CaseFailure('webdav is compiled in but reported unavailable');
        }
      }
      final required = _strings(expect['available']);
      for (final kind in required) {
        if (!kinds.contains(kind)) {
          throw _CaseFailure(
            "required provider '$kind' is missing from $kinds",
          );
        }
      }
      final sorted = List<String>.from(kinds)..sort();
      return _Result('$count providers: $sorted', 'KD_OK');
    } finally {
      client.close();
    }
  }

  _Result _xe04(Map<String, dynamic> meta) {
    final client = StorageClient.open(dataDir: _scratch('xe04').path);
    try {
      final probe = client.probe('webdav');
      if (!probe.available) {
        throw _CaseFailure(
          'webdav probe reported unavailable: ${probe.detail}',
        );
      }
      try {
        client.probe('not-a-provider');
      } on KylinDriverError catch (failure) {
        final typed = _strings(_expect(meta)['typed_errors']);
        if (!typed.contains(failure.name)) {
          throw _CaseFailure(
            'unknown provider returned ${failure.name}, expected one of '
            '$typed',
          );
        }
        return _Result(
          'webdav available; unknown kind -> ${failure.name}',
          'KD_OK',
        );
      }
      throw _CaseFailure('the unknown provider probe succeeded');
    } finally {
      client.close();
    }
  }

  Future<_Result> _xe05(Map<String, dynamic> meta) async {
    final client = StorageClient.open(dataDir: _scratch('xe05').path);
    Provider? provider;
    try {
      final connected = _connectStub(client, 'connect');
      provider = connected;
      _disconnect(connected);
      provider = null;

      String? wrongName;
      try {
        final wrong = client.connect(
          kind: 'webdav',
          label: 'webdav',
          endpoint: _stubUrl,
          username: kdUser,
          password: 'wrong-password',
        );
        wrong.close();
      } on KylinDriverError catch (failure) {
        wrongName = failure.name;
      }
      final expected = _expect(meta)['error'] as String;
      if (wrongName != expected) {
        throw _CaseFailure(
          'wrong credentials returned $wrongName, expected $expected',
        );
      }
      if (await _remoteBytes('notes/hello.txt') != null) {
        throw _CaseFailure('wrong credentials still wrote to the provider');
      }
      provider = _connectStub(client, 'connect');
      return const _Result(
        'verified connect/disconnect ok; wrong password typed; nothing '
        'persisted',
        'KD_OK',
      );
    } finally {
      provider?.close();
      client.close();
    }
  }

  Future<_Result> _storageCase(String putRef, String shaRef) async {
    final client =
        StorageClient.open(dataDir: _scratch('storage-${putRef.toLowerCase()}').path);
    Provider? provider;
    try {
      final connected = _connectStub(client, 'connect');
      provider = connected;
      final entry = _opCaseById[shaRef]!;
      final path = await _putAndHash(connected, putRef);
      final got = _expectGet(connected, path);
      final expected = _opCaseById[putRef]!;
      if (!_bytesEqual(got, _payloadFor(expected))) {
        throw _CaseFailure('roundtrip bytes differ for $path');
      }
      final size = _asLong(expected['size']);
      if (got.length != size) {
        throw _CaseFailure(
          'get reported ${got.length} bytes, expected $size',
        );
      }
      if (_sha256(got) != entry['sha256']) {
        throw _CaseFailure('sha256 mismatch for $path');
      }
      if (!_bytesEqual(await _remoteBytes(path), _payloadFor(expected))) {
        throw _CaseFailure(
          'provider did not store $path byte-identically',
        );
      }
      return _Result(
        '$path: ${got.length} bytes, sha256 ok',
        'KD_OK',
      );
    } finally {
      provider?.close();
      client.close();
    }
  }

  Future<_Result> _xe09(Map<String, dynamic> meta) async {
    final client = _RawClient.open(_scratch('xe09').path, _bindings);
    ffi.Pointer<ffi.Void>? provider;
    try {
      final connected = client.connect(_stubUrl);
      provider = connected;
      final entry = _opCaseById['XLANG-PUT-1']!;
      final size = _asLong(entry['size']);
      final payload = _payloadFor(entry);
      final path = entry['path'] as String;
      _expectCode(
        client.put(connected, path, payload),
        raw.kdOk,
        'put $path',
      );
      await _waitFor(
        'remote $path',
        () async => _bytesEqual(await _remoteBytes(path), payload),
      );
      _hashes[path] = _sha256(payload);

      final probe = client.get(connected, path, 0);
      if (probe.code != raw.kdEBufferTooSmall ||
          probe.outLen != size ||
          probe.data != null) {
        throw _CaseFailure(
          'cap 0 returned ${KdCode.name(probe.code)}/${probe.outLen} bytes, '
          'expected BUFFER_TOO_SMALL/$size and no payload',
        );
      }
      final exact = client.get(connected, path, size);
      if (exact.code != raw.kdOk ||
          exact.data == null ||
          exact.data!.length != size) {
        throw _CaseFailure('exact-capacity read failed');
      }
      final padded = client.get(connected, path, size + 8);
      if (padded.code != raw.kdOk || !_bytesEqual(padded.data, payload)) {
        throw _CaseFailure('padded-capacity read was not byte-identical');
      }
      final shortBuffer = client.get(connected, path, size - 1);
      if (shortBuffer.code != raw.kdEBufferTooSmall ||
          shortBuffer.data != null ||
          shortBuffer.outLen != size) {
        throw _CaseFailure(
          'a short buffer truncated silently instead of returning '
          'BUFFER_TOO_SMALL',
        );
      }
      return _Result(
        'cap 0/$size/${size + 8}/${size - 1} all behaved',
        'KD_OK',
      );
    } finally {
      if (provider != null) client.freeProvider(provider);
      client.close();
    }
  }

  Future<_Result> _xe10(Map<String, dynamic> meta) async {
    final client = StorageClient.open(dataDir: _scratch('xe10').path);
    Provider? provider;
    try {
      final connected = _connectStub(client, 'connect');
      provider = connected;
      for (final caseId in const <String>[
        'XLANG-PUT-1',
        'XLANG-PUT-2',
        'XLANG-PUT-3',
      ]) {
        await _putAndHash(connected, caseId);
      }
      final paths = _listPaths(connected, '');
      if (!_sameStrings(paths, _rootListing)) {
        throw _CaseFailure(
          'root listing is $paths, expected $_rootListing',
        );
      }
      final notes = _listPaths(connected, 'notes');
      if (!_sameStrings(notes, _notesListing)) {
        throw _CaseFailure(
          'notes listing is $notes, expected $_notesListing',
        );
      }
      _listOrder = List<String>.from(_rootListing);
      return _Result(
        'root $_rootListing; notes $_notesListing',
        'KD_OK',
      );
    } finally {
      provider?.close();
      client.close();
    }
  }

  Future<_Result> _xe11(Map<String, dynamic> meta) async {
    final client = StorageClient.open(dataDir: _scratch('xe11').path);
    Provider? provider;
    try {
      final connected = _connectStub(client, 'connect');
      provider = connected;
      final blob = _opCaseById['XLANG-DELETE-1']!['path'] as String;
      final missing = _opCaseById['XLANG-ERR-1']!['path'] as String;
      for (final caseId in const <String>[
        'XLANG-PUT-1',
        'XLANG-PUT-2',
        'XLANG-PUT-3',
      ]) {
        await _putAndHash(connected, caseId);
      }
      _expectOk(() => connected.delete(blob), 'delete $blob');
      await _waitFor(
        'remote delete $blob',
        () async => (await _remoteBytes(blob)) == null,
      );
      if (_errorNameOf(() => connected.get(blob)) != 'KD_E_NOT_FOUND') {
        throw _CaseFailure(
          'get after delete did not return KD_E_NOT_FOUND',
        );
      }
      if (_errorNameOf(() => connected.get(missing)) != 'KD_E_NOT_FOUND') {
        throw _CaseFailure('get missing did not return KD_E_NOT_FOUND');
      }
      if (_listPaths(connected, '').contains(blob)) {
        throw _CaseFailure('deleted object is still listed');
      }
      return const _Result(
        'delete ok; post-delete and missing reads NOT_FOUND; list clean',
        'KD_E_NOT_FOUND',
      );
    } finally {
      provider?.close();
      client.close();
    }
  }

  Future<_Result> _xe12(Map<String, dynamic> meta) async {
    final client = _RawClient.open(_scratch('xe12').path, _bindings);
    ffi.Pointer<ffi.Void>? provider;
    try {
      final connected = client.connect(_stubUrl);
      provider = connected;
      final traversal = _opCaseById['XLANG-ERR-2']!['path'] as String;
      final emptyPath = _opCaseById['XLANG-ERR-3']!['path'] as String;

      _expectCode(
        client.put(connected, traversal, Uint8List.fromList(<int>[0x78])),
        raw.kdEInvalidArg,
        'put traversal',
      );
      _expectCode(
        client.get(connected, emptyPath, 0).code,
        raw.kdEInvalidArg,
        'get empty path',
      );
      _expectCode(
        client.getNullOut(connected, 'notes/hello.txt'),
        raw.kdEInvalidArg,
        'get with a null out buffer',
      );
      final one = calloc<ffi.Uint8>();
      try {
        one.value = 0x78;
        _expectCode(
          client.putWithNullClient(connected, 'notes/hello.txt', one, 1),
          raw.kdEInvalidArg,
          'put with a null client',
        );
      } finally {
        calloc.free(one);
      }

      final path = await _putAndHashRaw(client, connected, 'XLANG-PUT-1');
      final expected = _opCaseById['XLANG-PUT-1']!;
      final got = client.get(connected, path, _asLong(expected['size']));
      if (got.code != raw.kdOk || !_bytesEqual(got.data, _payloadFor(expected))) {
        throw _CaseFailure(
          'client reuse after typed errors returned the wrong bytes',
        );
      }
      return const _Result(
        'traversal/empty/null out/null client typed; client still usable',
        'KD_E_INVALID_ARG',
      );
    } finally {
      if (provider != null) client.freeProvider(provider);
      client.close();
    }
  }

  Future<_Result> _xe13(Map<String, dynamic> meta) async {
    final client = StorageClient.open(dataDir: _scratch('xe13').path);
    Provider? provider;
    try {
      provider = _connectStub(client, 'connect');
      await _control('/offline', const <int>[]);
      final entry = _opCaseById['XLANG-PUT-1']!;
      final path = entry['path'] as String;
      final data = _payloadFor(entry);
      _expectOk(() => provider!.put(path, data), 'offline put (queued)');
      final stats = client.queueStats();
      final minPending = _asLong(_expect(meta)['min_pending']);
      if (stats.pending < minPending) {
        throw _CaseFailure(
          'offline put queued ${stats.pending} writes, expected >=$minPending',
        );
      }
      await _control('/online', const <int>[]);
      _expectOk(() => provider!.sync(restoreProbe: true),
          'kd_sync after reconnect');
      await _waitFor(
        'queue drain',
        () async => client.queueStats().pending == 0,
      );
      if (!_bytesEqual(await _remoteBytes(path), data)) {
        throw _CaseFailure('queued write never reached the provider');
      }
      _hashes[path] = _sha256(data);
      return _Result(
        'queued ${stats.pending} while offline; flushed after reconnect',
        'KD_OK',
      );
    } finally {
      provider?.close();
      client.close();
    }
  }

  Future<_Result> _xe14(Map<String, dynamic> meta) async {
    final client = StorageClient.open(dataDir: _scratch('xe14').path);
    Provider? provider;
    try {
      provider = _connectStub(client, 'connect');
      if (client.lastStatus() != null) {
        throw _CaseFailure(
          'status_last before events did not return NOT_FOUND',
        );
      }
      final events = <StatusEvent>[];
      _expectOk(
        () => client.onStatus(events.add),
        'kd_status_subscribe',
      );
      final entry = _opCaseById['XLANG-PUT-1']!;
      _expectOk(
        () => provider!.put(entry['path'] as String, _payloadFor(entry)),
        'put',
      );
      _expectOk(() => provider!.sync(), 'kd_sync');
      await _waitFor('status events', () async => events.isNotEmpty);

      final expected = _strings(_expect(meta)['event_kinds']);
      final matched = events.any(
        (event) => expected.contains(_statusKindName(event.kind)),
      );
      if (!matched) {
        throw _CaseFailure(
          'sync emitted no expected status kind $expected',
        );
      }
      final last = client.lastStatus();
      if (last == null || !expected.contains(_statusKindName(last.kind))) {
        throw _CaseFailure(
          'kd_status_last did not retain a sync lifecycle event',
        );
      }
      client.offStatus();
      final delivered = events.length;
      _expectOk(() => provider!.sync(), 'kd_sync after unsubscribe');
      await Future<void>.delayed(const Duration(milliseconds: 500));
      if (events.length != delivered) {
        throw _CaseFailure('events were delivered after unsubscribe');
      }
      return _Result(
        'unsubscribe stopped delivery at $delivered',
        'KD_OK',
      );
    } finally {
      provider?.close();
      client.close();
    }
  }

  Future<_Result> _xe15(Map<String, dynamic> meta) async {
    final client = StorageClient.open(dataDir: _scratch('xe15').path);
    Provider? provider;
    try {
      final connected = _connectStub(client, 'connect');
      provider = connected;
      if (_vaultEnabled(connected, 'kd_vault_status before enable')) {
        throw _CaseFailure('vault reported enabled before enable');
      }
      _expectOk(
        () => connected.vaultEnable(kdPassword),
        'kd_vault_enable',
      );
      if (!_vaultEnabled(connected, 'kd_vault_status after enable')) {
        throw _CaseFailure('vault did not report enabled');
      }

      final entry = _opCaseById['XLANG-PUT-1']!;
      final path = entry['path'] as String;
      final data = _payloadFor(entry);
      _expectOk(() => connected.put(path, data), 'put under vault');
      _expectOk(() => connected.sync(), 'kd_sync under vault');
      await _waitFor(
        'sealed upload',
        () async => (await _remoteBytes(path)) != null,
      );
      final remote = await _remoteBytes(path);
      if (remote == null ||
          _bytesEqual(remote, data) ||
          utf8
              .decode(remote, allowMalformed: true)
              .contains('KylinDriver')) {
        throw _CaseFailure(
          'remote bytes are plaintext while the vault is enabled',
        );
      }

      final got = _expectGet(connected, path);
      if (!_bytesEqual(got, data)) {
        throw _CaseFailure('vault roundtrip bytes differ');
      }
      _hashes[path] = _sha256(got);

      _expectOk(
        () => connected.vaultDisable(kdPassword),
        'kd_vault_disable',
      );
      if (_vaultEnabled(connected, 'kd_vault_status after disable')) {
        throw _CaseFailure('vault still reports enabled after disable');
      }
      await _syncUntil(
        connected,
        'plaintext upload after disable',
        () async => _bytesEqual(await _remoteBytes(path), data),
      );
      return _Result(
        'ciphertext ${remote.length} bytes, roundtrip exact, disable restored '
        'plaintext',
        'KD_OK',
      );
    } finally {
      provider?.close();
      client.close();
    }
  }

  Future<_Result> _xe16(Map<String, dynamic> meta) async {
    const path = 'shared/notes.md';
    final firstData = Uint8List.fromList(utf8.encode('alpha'));
    final secondData = Uint8List.fromList(utf8.encode('beta'));
    final thirdData = Uint8List.fromList(utf8.encode('gamma'));
    final first = StorageClient.open(dataDir: _scratch('xe16-a').path);
    final second = StorageClient.open(dataDir: _scratch('xe16-b').path);
    Provider? a;
    Provider? b;
    try {
      final providerA = _connectStub(first, 'connect');
      a = providerA;
      final providerB = _connectStub(second, 'connect');
      b = providerB;

      _expectOk(() => providerA.put(path, firstData), 'A put');
      await _syncUntil(
        providerA,
        "A's upload",
        () async => _bytesEqual(await _remoteBytes(path), firstData),
      );
      _expectOk(() => providerB.put(path, secondData), 'B put');
      await _syncUntil(
        providerB,
        "B's upload",
        () async => _bytesEqual(await _remoteBytes(path), secondData),
      );
      await _syncUntil(
        providerA,
        'A pull',
        () async => _bytesEqual(providerA.get(path), secondData),
      );

      _expectOk(() => providerA.put(path, thirdData), 'A put 2');
      await _syncUntil(
        providerA,
        "A's second upload",
        () async => _bytesEqual(await _remoteBytes(path), thirdData),
      );
      await _syncUntil(
        providerB,
        'B pull',
        () async => _bytesEqual(providerB.get(path), thirdData),
      );
      _hashes[path] = _sha256(thirdData);
      return const _Result(
        'newer marker won in both directions',
        'KD_OK',
      );
    } finally {
      a?.close();
      b?.close();
      first.close();
      second.close();
    }
  }

  Future<_Result> _xe17(Map<String, dynamic> meta) async {
    final directory = _scratch('xe17');
    final path = _opCaseById['XLANG-PUT-1']!['path'] as String;
    const queuedPath = 'notes/queued.txt';
    final data = _payloadFor(_opCaseById['XLANG-PUT-1']!);
    final queued = Uint8List.fromList(utf8.encode('queued after restart\n'));

    final first = StorageClient.open(dataDir: directory.path);
    Provider? firstProvider;
    try {
      final connected = _connectStub(first, 'initial connect');
      firstProvider = connected;
      _expectOk(() => connected.put(path, data), 'initial put');
      await _syncUntil(
        connected,
        'initial sync',
        () async => _bytesEqual(await _remoteBytes(path), data),
      );
    } finally {
      firstProvider?.close();
      first.close();
    }

    await _control('/offline', const <int>[]);
    final second = StorageClient.open(dataDir: directory.path);
    Provider? secondProvider;
    try {
      final connected = _connectStub(second, 'reconnect while offline');
      secondProvider = connected;
      final got = _expectGet(connected, path);
      if (!_bytesEqual(got, data)) {
        throw _CaseFailure(
          'offline read after restart did not return the synced bytes',
        );
      }
      _expectOk(
        () => connected.put(queuedPath, queued),
        'offline put after restart',
      );
      if (second.queueStats().pending < 1) {
        throw _CaseFailure('offline put after restart did not queue');
      }
    } finally {
      secondProvider?.close();
      second.close();
    }

    await _control('/online', const <int>[]);
    final third = StorageClient.open(dataDir: directory.path);
    Provider? thirdProvider;
    try {
      final connected = _connectStub(third, 'reconnect after recovery');
      thirdProvider = connected;
      await _syncUntil(
        connected,
        'queue drain after restart',
        () async =>
            third.queueStats().pending == 0 &&
            _bytesEqual(await _remoteBytes(queuedPath), queued),
      );
      _hashes[queuedPath] = _sha256(queued);
      return const _Result(
        'offline read exact; queued write survived restart and flushed',
        'KD_OK',
      );
    } finally {
      thirdProvider?.close();
      third.close();
    }
  }

  _Result _xe18(Map<String, dynamic> meta) {
    final client = _RawClient.open(_scratch('xe18').path, _bindings);
    try {
      final handle = client.connect(_stubUrl);
      _expectCode(
        client.disconnect(handle),
        raw.kdOk,
        'kd_provider_disconnect',
      );
      final fresh = client.connect(_stubUrl);
      client.freeProvider(fresh);
      client.freeProvider(ffi.nullptr);
      final count = client.providerCount();
      final wanted =
          _asLong(_expect(_e2eCaseById('XE-03'))['provider_count']);
      if (count != wanted) {
        throw _CaseFailure(
          'provider registry count changed after handle free',
        );
      }
      return const _Result(
        'disconnect + fresh-free + free(null) safe; client alive',
        'KD_OK',
      );
    } finally {
      client.close();
    }
  }

  _Result _xe19(Map<String, dynamic> meta) {
    final messages = <String, String>{};
    for (final code in _longs(_expect(meta)['codes'])) {
      final first = _errorText(code);
      final second = _errorText(code);
      if (first.isEmpty) {
        throw _CaseFailure('kd_error_message($code) is empty');
      }
      if (first != second) {
        throw _CaseFailure('kd_error_message($code) is not stable');
      }
      messages[KdCode.name(code)] = first;
    }
    _errorText(99);
    _errorCodes.addAll(messages);
    return _Result(
      '${messages.length} stable texts; unknown code survived',
      'KD_OK',
    );
  }

  Future<_Result> _xe20(Map<String, dynamic> meta) async {
    final parent = _scratch('xe20');
    final hidden = '${parent.path}/libkylindriver-not-there';
    final wanted = _asLong(_expect(meta)['exit_code']);
    final outcome = await _runMissingLibraryProbe(hidden);
    if (outcome.exitCode != wanted) {
      throw _CaseFailure(
        'hiding the library exited ${outcome.exitCode}, expected $wanted: '
        '${outcome.stderr.trim()}',
      );
    }
    if (!outcome.stderr.contains(hidden)) {
      throw _CaseFailure(
        'the failure message did not name the library it looked for',
      );
    }
    if (parent.listSync().isNotEmpty) {
      throw _CaseFailure('a missing-library process still wrote content');
    }
    return _Result(
      'exit $wanted; message names the hidden path',
      'KD_OK',
    );
  }

  // -- helpers ------------------------------------------------------------

  String _errorText(int code) {
    final pointer = _bindings.errorMessage(code);
    if (pointer == ffi.nullptr) return '';
    return pointer.toDartString();
  }

  Provider _connectStub(StorageClient client, String stage) {
    try {
      return client.connect(
        kind: 'webdav',
        label: 'webdav',
        endpoint: _stubUrl,
        username: kdUser,
        password: kdPassword,
      );
    } on KylinDriverError catch (failure) {
      throw _CaseFailure('$stage: ${failure.message}');
    }
  }

  void _disconnect(Provider provider) {
    try {
      provider.remove();
    } on KylinDriverError catch (failure) {
      throw _CaseFailure(
        'kd_provider_disconnect: expected KD_OK, got ${failure.name}',
      );
    }
  }

  void _expectOk(void Function() action, String what) {
    try {
      action();
    } on KylinDriverError catch (failure) {
      throw _CaseFailure('$what: expected KD_OK, got ${failure.name}');
    }
  }

  Uint8List _expectGet(Provider provider, String path) {
    try {
      return provider.get(path);
    } on KylinDriverError catch (failure) {
      throw _CaseFailure('get $path: expected KD_OK, got ${failure.name}');
    }
  }

  String _errorNameOf(void Function() action) {
    try {
      action();
      return 'KD_OK';
    } on KylinDriverError catch (failure) {
      return failure.name;
    }
  }

  bool _vaultEnabled(Provider provider, String what) {
    try {
      return provider.vaultStatus();
    } on KylinDriverError catch (failure) {
      throw _CaseFailure('$what: expected KD_OK, got ${failure.name}');
    }
  }

  List<String> _listPaths(Provider provider, String prefix) {
    try {
      return _paths(provider.list(prefix: prefix));
    } on KylinDriverError catch (failure) {
      throw _CaseFailure(
        "kd_list('$prefix'): expected KD_OK, got ${failure.name}",
      );
    }
  }

  Future<String> _putAndHash(Provider provider, String caseId) async {
    final entry = _opCaseById[caseId]!;
    final data = _payloadFor(entry);
    final path = entry['path'] as String;
    _expectOk(() => provider.put(path, data), 'put $path');
    await _waitFor(
      'remote $path',
      () async => _bytesEqual(await _remoteBytes(path), data),
    );
    _hashes[path] = _sha256(data);
    return path;
  }

  Future<String> _putAndHashRaw(
    _RawClient client,
    ffi.Pointer<ffi.Void> provider,
    String caseId,
  ) async {
    final entry = _opCaseById[caseId]!;
    final data = _payloadFor(entry);
    final path = entry['path'] as String;
    _expectCode(client.put(provider, path, data), raw.kdOk, 'put $path');
    await _waitFor(
      'remote $path',
      () async => _bytesEqual(await _remoteBytes(path), data),
    );
    _hashes[path] = _sha256(data);
    return path;
  }

  Future<void> _syncUntil(
    Provider provider,
    String what,
    Future<bool> Function() condition,
  ) async {
    final deadline = DateTime.now().add(const Duration(seconds: 30));
    while (DateTime.now().isBefore(deadline)) {
      _expectOk(() => provider.sync(), 'kd_sync');
      try {
        if (await condition()) return;
      } on KylinDriverError {
        // A just-synced item can briefly read as absent; poll again.
      }
      await Future<void>.delayed(const Duration(milliseconds: 200));
    }
    throw _CaseFailure('timed out waiting for $what');
  }

  Future<void> _waitFor(
    String what,
    Future<bool> Function() condition, {
    Duration timeout = const Duration(seconds: 20),
  }) async {
    final deadline = DateTime.now().add(timeout);
    while (DateTime.now().isBefore(deadline)) {
      if (await condition()) return;
      await Future<void>.delayed(const Duration(milliseconds: 200));
    }
    throw _CaseFailure('timed out waiting for $what');
  }

  Future<Uint8List?> _remoteBytes(String path) async {
    final response = await _controlRaw(
      '/bytes',
      Uint8List.fromList(utf8.encode(path)),
    );
    if (response.status == 404) return null;
    if (response.status != 200) {
      throw _CaseFailure('control /bytes returned ${response.status}');
    }
    return response.body;
  }

  Future<void> _control(String route, List<int> body) async {
    final response = await _controlRaw(route, body);
    if (response.status != 200) {
      throw _CaseFailure('control $route returned ${response.status}');
    }
  }

  Future<({int status, Uint8List body})> _controlRaw(
    String route,
    List<int> body,
  ) async {
    final http = HttpClient();
    try {
      final request = await http.postUrl(Uri.parse('$_controlUrl$route'));
      request.headers.contentType =
          ContentType('application', 'octet-stream');
      request.contentLength = body.length;
      request.add(body);
      final response = await request.close();
      final builder = BytesBuilder(copy: false);
      await response.forEach(builder.add);
      return (status: response.statusCode, body: builder.takeBytes());
    } on IOException catch (failure) {
      throw _CaseFailure('control $route failed: $failure');
    } finally {
      http.close(force: true);
    }
  }

  Future<({int exitCode, String stderr})> _runMissingLibraryProbe(
    String hidden,
  ) async {
    // Desktop/CI: relaunch this program with the library hidden, exactly as
    // the Java runner relaunches its own class. Mobile platforms cannot spawn
    // a Dart VM child, so the same probe runs in a fresh isolate there.
    if (!Platform.isIOS && !Platform.isAndroid) {
      try {
        final process = await Process.start(
          Platform.resolvedExecutable,
          _childArguments(),
          environment: <String, String>{'KYLINDRIVER_LIBRARY': hidden},
          includeParentEnvironment: true,
        );
        final stderrFuture = process.stderr.transform(utf8.decoder).join();
        final stdoutFuture = process.stdout.drain<void>();
        final exitCode = await process.exitCode.timeout(
          const Duration(seconds: 120),
          onTimeout: () {
            process.kill();
            return -1;
          },
        );
        final errors = await stderrFuture;
        await stdoutFuture;
        return (exitCode: exitCode, stderr: errors);
      } on ProcessException {
        // Fall through to the in-process probe.
      } on UnsupportedError {
        // Fall through to the in-process probe.
      }
    }
    return _isolateMissingLibraryProbe(hidden);
  }

  List<String> _childArguments() {
    final executable = Platform.resolvedExecutable.toLowerCase();
    final isDartVm = executable.endsWith('dart') ||
        executable.endsWith('dart.exe') ||
        executable.endsWith('dartaotruntime') ||
        executable.endsWith('dartaotruntime.exe');
    final script = Platform.script;
    if (isDartVm && script.scheme == 'file') {
      return <String>[script.toFilePath(), '--probe-missing-library'];
    }
    return <String>['--probe-missing-library'];
  }

  Future<({int exitCode, String stderr})> _isolateMissingLibraryProbe(
    String hidden,
  ) async {
    final port = ReceivePort();
    try {
      await Isolate.spawn<List<Object>>(
        _missingLibraryProbe,
        <Object>[port.sendPort, hidden],
      );
      final message = await port.first.timeout(const Duration(seconds: 120));
      final fields = message as List<Object?>;
      return (
        exitCode: fields[0]! as int,
        stderr: fields[1]! as String,
      );
    } on TimeoutException {
      throw _CaseFailure('the missing-library probe did not finish');
    } finally {
      port.close();
    }
  }

  Map<String, dynamic> _e2eCaseById(String id) {
    for (final entry in _e2eCases) {
      if (entry['id'] == id) return entry;
    }
    throw E2ESetupException('case $id missing from the corpus');
  }

  Map<String, dynamic> _expect(Map<String, dynamic> meta) =>
      _map(meta['expect']);
}

// -- top-level helpers ------------------------------------------------------

void _missingLibraryProbe(List<Object> args) {
  final port = args[0] as SendPort;
  final hidden = args[1] as String;
  try {
    raw.KdBindings.open(libraryPath: hidden);
    port.send(<Object?>[0, '']);
  } catch (failure) {
    port.send(<Object?>[2, '$failure']);
  }
}

void _expectCode(int code, int wanted, String what) {
  if (code != wanted) {
    throw _CaseFailure(
      '$what: expected ${KdCode.name(wanted)}, got ${KdCode.name(code)}',
    );
  }
}

Map<String, dynamic> _map(Object? value) {
  if (value is Map<Object?, Object?>) return value.cast<String, dynamic>();
  throw E2ESetupException('expected a JSON object, got $value');
}

List<Map<String, dynamic>> _mapList(Object? value) {
  if (value is List<Object?>) return value.map(_map).toList();
  throw E2ESetupException('expected a JSON array, got $value');
}

List<String> _strings(Object? value) {
  if (value is List<Object?>) {
    return value.map((item) => item as String).toList();
  }
  throw E2ESetupException('expected a JSON array, got $value');
}

List<int> _longs(Object? value) {
  if (value is List<Object?>) return value.map(_asLong).toList();
  throw E2ESetupException('expected a JSON array, got $value');
}

int _asLong(Object? value) {
  if (value is num) return value.toInt();
  throw E2ESetupException('expected a JSON number, got $value');
}

Uint8List _payloadFor(Map<String, dynamic> entry) {
  final text = entry['payload_utf8'];
  if (text is String) return Uint8List.fromList(utf8.encode(text));
  final encoded = entry['payload_base64'];
  if (encoded is String) return base64.decode(encoded);
  return Uint8List.fromList(<int>[0x78]);
}

List<String> _paths(Map<String, dynamic> page) {
  final items = page['items'];
  if (items is! List<Object?>) {
    throw _CaseFailure('kd_list returned no items array');
  }
  return items
      .map((item) => (item! as Map<Object?, Object?>)['path'] as String)
      .toList();
}

bool _bytesEqual(List<int>? left, List<int>? right) {
  if (left == null || right == null) return left == right;
  if (left.length != right.length) return false;
  for (var index = 0; index < left.length; index++) {
    if (left[index] != right[index]) return false;
  }
  return true;
}

bool _sameStrings(List<String> left, List<String> right) {
  if (left.length != right.length) return false;
  for (var index = 0; index < left.length; index++) {
    if (left[index] != right[index]) return false;
  }
  return true;
}

String _hex8(int value) =>
    value.toUnsigned(32).toRadixString(16).padLeft(8, '0');

String _statusKindName(int kind) => switch (kind) {
      raw.statusIdle => 'idle',
      raw.statusSyncing => 'syncing',
      raw.statusProgress => 'progress',
      raw.statusError => 'error',
      raw.statusAuthRequired => 'auth_required',
      _ => 'unknown',
    };

String _utcTimestamp(DateTime time) {
  String two(int value) => value.toString().padLeft(2, '0');
  return '${time.year.toString().padLeft(4, '0')}-${two(time.month)}-'
      '${two(time.day)}T${two(time.hour)}:${two(time.minute)}:'
      '${two(time.second)}Z';
}

Directory _scratch(String name) {
  final directory = Directory(
    '${Directory.systemTemp.path}/KylinDriver/dart-e2e/'
    '$name-$pid-${DateTime.now().microsecondsSinceEpoch}',
  );
  directory.createSync(recursive: true);
  return directory;
}

File _resolveCorpus(String path) {
  final direct = File(path);
  if (direct.existsSync()) return direct;
  // Samples run from their own folder; the documented default is relative to
  // the repository root, so walk up a few levels before giving up.
  var directory = Directory.current;
  for (var depth = 0; depth < 5; depth++) {
    final candidate = File('${directory.path}/test/case_lists/core.json');
    if (candidate.existsSync()) return candidate;
    final parent = directory.parent;
    if (parent.path == directory.path) break;
    directory = parent;
  }
  return direct;
}

/// A dependency-free SHA-256, matching the Rust/C runners' hex digest.
String _sha256(List<int> data) {
  const k = <int>[
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5,
    0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
    0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
    0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
    0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3,
    0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5,
    0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
  ];
  final state = <int>[
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
  ];

  final bitLength = data.length * 8;
  final paddedLength = ((data.length + 9 + 63) ~/ 64) * 64;
  final bytes = Uint8List(paddedLength);
  bytes.setRange(0, data.length, data);
  bytes[data.length] = 0x80;
  for (var index = 0; index < 8; index++) {
    bytes[paddedLength - 1 - index] = (bitLength >> (8 * index)) & 0xff;
  }

  final w = Uint32List(64);
  for (var offset = 0; offset < paddedLength; offset += 64) {
    for (var index = 0; index < 16; index++) {
      final at = offset + index * 4;
      w[index] = (bytes[at] << 24) |
          (bytes[at + 1] << 16) |
          (bytes[at + 2] << 8) |
          bytes[at + 3];
    }
    for (var index = 16; index < 64; index++) {
      final s0 = _rotr32(w[index - 15], 7) ^
          _rotr32(w[index - 15], 18) ^
          (w[index - 15] >> 3);
      final s1 = _rotr32(w[index - 2], 17) ^
          _rotr32(w[index - 2], 19) ^
          (w[index - 2] >> 10);
      w[index] = (w[index - 16] + s0 + w[index - 7] + s1) & 0xffffffff;
    }

    var a = state[0];
    var b = state[1];
    var c = state[2];
    var d = state[3];
    var e = state[4];
    var f = state[5];
    var g = state[6];
    var h = state[7];
    for (var index = 0; index < 64; index++) {
      final s1 =
          _rotr32(e, 6) ^ _rotr32(e, 11) ^ _rotr32(e, 25);
      final ch = (e & f) ^ ((~e) & g);
      final temp1 =
          (h + s1 + ch + k[index] + w[index]) & 0xffffffff;
      final s0 =
          _rotr32(a, 2) ^ _rotr32(a, 13) ^ _rotr32(a, 22);
      final maj = (a & b) ^ (a & c) ^ (b & c);
      final temp2 = (s0 + maj) & 0xffffffff;
      h = g;
      g = f;
      f = e;
      e = (d + temp1) & 0xffffffff;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) & 0xffffffff;
    }
    state[0] = (state[0] + a) & 0xffffffff;
    state[1] = (state[1] + b) & 0xffffffff;
    state[2] = (state[2] + c) & 0xffffffff;
    state[3] = (state[3] + d) & 0xffffffff;
    state[4] = (state[4] + e) & 0xffffffff;
    state[5] = (state[5] + f) & 0xffffffff;
    state[6] = (state[6] + g) & 0xffffffff;
    state[7] = (state[7] + h) & 0xffffffff;
  }

  final out = StringBuffer();
  for (final value in state) {
    out.write(value.toRadixString(16).padLeft(8, '0'));
  }
  return out.toString();
}

int _rotr32(int value, int count) =>
    ((value >> count) | (value << (32 - count))) & 0xffffffff;

// -- small value types ------------------------------------------------------

class _Result {
  const _Result(this.detail, this.code);

  final String detail;
  final String code;
}

class _CaseFailure implements Exception {
  _CaseFailure(this.message, [this.code]);

  final String message;
  final String? code;

  @override
  String toString() => message;
}

typedef _ProviderInfo = ({
  String kind,
  String label,
  String displayName,
  bool available,
});

typedef _RawGet = ({int code, int outLen, Uint8List? data});

/// Raw ABI access for the cases the public facade cannot express: the null
/// handles of XE-02/XE-12/XE-18, the registry rows of XE-03, and XE-09's
/// explicit-capacity reads. Mirrors `wrappers/java`'s `StorageClient`.
class _RawClient {
  _RawClient(this.bindings, this.handle);

  static _RawClient open(String dataDir, raw.KdBindings bindings) {
    final arena = Arena();
    try {
      final config = arena<raw.KdClientConfig>();
      config.ref.dataDir = dataDir.toNativeUtf8(allocator: arena);
      config.ref.intervalMs = 60000;
      config.ref.onReconnect = true;
      config.ref.meteredOk = true;
      config.ref.logLevel = 2;
      config.ref.logger = ffi.nullptr;
      config.ref.kvUser = ffi.nullptr;
      config.ref.kvGet = ffi.nullptr;
      config.ref.kvSet = ffi.nullptr;
      config.ref.kvDel = ffi.nullptr;
      config.ref.kvList = ffi.nullptr;
      final out = arena<ffi.Pointer<ffi.Void>>();
      final code = bindings.clientNew(config, out);
      if (code != raw.kdOk) {
        throw _rawError(bindings, code, 'kd_client_new');
      }
      return _RawClient(bindings, out.value);
    } finally {
      arena.releaseAll();
    }
  }

  final raw.KdBindings bindings;
  final ffi.Pointer<ffi.Void> handle;
  bool _closed = false;

  int providerCount() {
    final out = calloc<ffi.Uint32>();
    try {
      final code = bindings.providerCount(handle, out);
      if (code != raw.kdOk) {
        throw _rawError(bindings, code, 'kd_provider_count');
      }
      return out.value;
    } finally {
      calloc.free(out);
    }
  }

  _ProviderInfo providerInfo(int index) {
    final info = calloc<raw.KdProviderInfo>();
    try {
      final code = bindings.providerInfoGet(handle, index, info);
      if (code != raw.kdOk) {
        throw _rawError(
          bindings,
          code,
          'kd_provider_info_get($index)',
        );
      }
      return (
        kind: raw.readFixedUtf8(info.ref.kind),
        label: raw.readFixedUtf8(info.ref.label),
        displayName: raw.readFixedUtf8(info.ref.displayName),
        available: info.ref.available,
      );
    } finally {
      calloc.free(info);
    }
  }

  ffi.Pointer<ffi.Void> connect(String endpoint) {
    final arena = Arena();
    try {
      final request = arena<raw.KdConnectRequest>();
      request.ref.kind = 'webdav'.toNativeUtf8(allocator: arena);
      request.ref.label = 'webdav'.toNativeUtf8(allocator: arena);
      request.ref.endpoint = endpoint.toNativeUtf8(allocator: arena);
      request.ref.username = kdUser.toNativeUtf8(allocator: arena);
      request.ref.password = kdPassword.toNativeUtf8(allocator: arena);
      final out = arena<ffi.Pointer<ffi.Void>>();
      final code = bindings.providerConnect(handle, request, out);
      if (code != raw.kdOk) {
        throw _rawError(bindings, code, 'kd_provider_connect');
      }
      return out.value;
    } finally {
      arena.releaseAll();
    }
  }

  int disconnect(ffi.Pointer<ffi.Void> provider) =>
      bindings.providerDisconnect(handle, provider);

  void freeProvider(ffi.Pointer<ffi.Void> provider) =>
      bindings.providerFree(provider);

  int put(
    ffi.Pointer<ffi.Void> provider,
    String path,
    List<int> data,
  ) {
    final bytes = data is Uint8List ? data : Uint8List.fromList(data);
    final arena = Arena();
    try {
      ffi.Pointer<ffi.Uint8> buffer = ffi.nullptr;
      if (bytes.isNotEmpty) {
        buffer = arena<ffi.Uint8>(bytes.length);
        for (var index = 0; index < bytes.length; index++) {
          (buffer + index).value = bytes[index];
        }
      }
      return bindings.put(
        handle,
        provider,
        path.toNativeUtf8(allocator: arena),
        buffer,
        bytes.length,
      );
    } finally {
      arena.releaseAll();
    }
  }

  int putWithNullClient(
    ffi.Pointer<ffi.Void> provider,
    String path,
    ffi.Pointer<ffi.Uint8> buffer,
    int length,
  ) {
    final arena = Arena();
    try {
      return bindings.put(
        ffi.nullptr,
        provider,
        path.toNativeUtf8(allocator: arena),
        buffer,
        length,
      );
    } finally {
      arena.releaseAll();
    }
  }

  _RawGet get(
    ffi.Pointer<ffi.Void> provider,
    String path,
    int capacity,
  ) {
    final arena = Arena();
    try {
      ffi.Pointer<ffi.Uint8> buffer = ffi.nullptr;
      if (capacity > 0) {
        buffer = arena<ffi.Uint8>(capacity);
      }
      final needed = arena<ffi.Uint64>();
      final code = bindings.get(
        handle,
        provider,
        path.toNativeUtf8(allocator: arena),
        buffer,
        capacity,
        needed,
      );
      Uint8List? data;
      if (code == raw.kdOk) {
        final length =
            needed.value < capacity ? needed.value : capacity;
        data = Uint8List(length);
        for (var index = 0; index < length; index++) {
          data[index] = (buffer + index).value;
        }
      }
      return (code: code, outLen: needed.value, data: data);
    } finally {
      arena.releaseAll();
    }
  }

  int getNullOut(ffi.Pointer<ffi.Void> provider, String path) {
    final arena = Arena();
    try {
      final needed = arena<ffi.Uint64>();
      return bindings.get(
        handle,
        provider,
        path.toNativeUtf8(allocator: arena),
        ffi.nullptr,
        64,
        needed,
      );
    } finally {
      arena.releaseAll();
    }
  }

  void close() {
    if (_closed) return;
    _closed = true;
    bindings.clientFree(handle);
  }
}

KylinDriverError _rawError(
  raw.KdBindings bindings,
  int code,
  String operation,
) {
  final pointer = bindings.errorMessage(code);
  final message = pointer == ffi.nullptr ? '' : pointer.toDartString();
  return KylinDriverError(code, message, operation);
}
