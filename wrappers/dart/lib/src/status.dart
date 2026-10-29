// Bridges the core's raw status events (tech_design.md §3.10) to the
// StorageStatusCard presentation states (ui_design.md §4.6). The mapping is a
// pure function ([StorageStatusController.applyEvent]) so widget tests can
// drive it without a loaded native library; [attach] wires the real callback.

import 'package:flutter/foundation.dart';

import 'bindings.dart';
import 'client.dart';
import 'error.dart';

/// The four UI states of the status card (§4.6): caught up / syncing /
/// problem / sign-in needed. `progress` events fold into [syncing].
enum StorageUiStatus { idle, syncing, problem, signInNeeded }

/// An immutable snapshot the card renders from.
@immutable
class StorageSnapshot {
  const StorageSnapshot({
    this.status = StorageUiStatus.idle,
    this.targetName,
    this.pending = 0,
    this.detail,
    this.diagnostic,
    this.lastSyncTime,
    this.vaultOn = false,
  });

  final StorageUiStatus status;

  /// Display name of the storage the app saves to ("Saved to Google Drive").
  final String? targetName;

  /// Items waiting in the queue (shown while [StorageUiStatus.syncing]).
  final int pending;

  /// Plain-language last-error line; never raw core text (§4.6).
  final String? detail;

  /// The core's own technical message, shown only in the expanded row.
  final String? diagnostic;

  final DateTime? lastSyncTime;

  /// Lock glyph when the privacy lock is on (§4.5 / §4.6).
  final bool vaultOn;

  StorageSnapshot copyWith({
    StorageUiStatus? status,
    String? targetName,
    int? pending,
    String? detail,
    String? diagnostic,
    DateTime? lastSyncTime,
    bool? vaultOn,
  }) =>
      StorageSnapshot(
        status: status ?? this.status,
        targetName: targetName ?? this.targetName,
        pending: pending ?? this.pending,
        detail: detail ?? this.detail,
        diagnostic: diagnostic ?? this.diagnostic,
        lastSyncTime: lastSyncTime ?? this.lastSyncTime,
        vaultOn: vaultOn ?? this.vaultOn,
      );
}

/// Plain §4.6 wording for a core failure. The core's own message (URLs, "access
/// token expired", …) is technical, so it only ever reaches the expandable
/// detail row — never the card's headline or subtitle.
String plainStatusDetail({required int kind, required int code}) {
  if (kind == statusAuthRequired || code == KdCode.authRequired) {
    return 'Please sign in again.';
  }
  return switch (code) {
    KdCode.network => "Couldn't reach the drive.",
    KdCode.storage => "Couldn't save on this device.",
    KdCode.vault => 'Your privacy passphrase is needed.',
    KdCode.queueFull => "This device is busy. We'll retry shortly.",
    _ => "Something went wrong. We'll try again.",
  };
}

/// Maps §3.10 status kinds to §4.6 UI states and notifies listeners.
class StorageStatusController extends ChangeNotifier {
  StorageStatusController({
    StorageSnapshot snapshot = const StorageSnapshot(),
    Future<void> Function()? onRetry,
    Future<void> Function()? onSignIn,
  })  : _snapshot = snapshot,
        _onRetry = onRetry,
        _onSignIn = onSignIn;

  StorageSnapshot _snapshot;
  StorageClient? _client;
  Future<void> Function()? _onRetry;
  Future<void> Function()? _onSignIn;

  StorageSnapshot get snapshot => _snapshot;

  /// The app-supplied "Try again" action, if wired (typically a sync pass).
  Future<void> Function()? get onRetry => _onRetry;

  /// The app-supplied "Sign in" action, if wired (OAuth start/complete).
  /// Kept separate from [onRetry]: signing in and retrying are different
  /// actions, and a sync pass can only fail again with `auth_required`.
  Future<void> Function()? get onSignIn => _onSignIn;

  /// Attaches to a live client: subscribes to status events and remembers how
  /// to trigger a manual sync pass for the "Try again" affordance.
  void attach(
    StorageClient client, {
    String? targetName,
    Future<void> Function()? onRetry,
    Future<void> Function()? onSignIn,
  }) {
    _client = client;
    _onRetry = onRetry;
    _onSignIn = onSignIn;
    if (targetName != null) {
      _snapshot = _snapshot.copyWith(targetName: targetName);
    }
    client.onStatus(applyEvent);
    // Subscribing is edge-triggered, so an error raised before this widget
    // existed would otherwise render as "All caught up". Seed from the event
    // the hub already retained; repeating one that just arrived is harmless.
    applyRetained(client.lastStatus());
  }

  /// Seeds the snapshot from the hub's retained event (see [attach]).
  /// `null` and `idle` are already the default state, so they are ignored.
  void applyRetained(StatusEvent? event) {
    if (event == null || event.kind == statusIdle) return;
    applyEvent(event);
  }

  /// Applies one decoded event and notifies. Pure of native handles.
  void applyEvent(StatusEvent event) {
    // An auth failure is a sign-in problem whichever kind carries it: the
    // queue flush reports it as `error` with KD_E_AUTH_REQUIRED.
    final ui = event.errorCode == KdCode.authRequired
        ? StorageUiStatus.signInNeeded
        : switch (event.kind) {
            statusIdle => StorageUiStatus.idle,
            statusSyncing => StorageUiStatus.syncing,
            statusProgress => StorageUiStatus.syncing,
            statusError => StorageUiStatus.problem,
            statusAuthRequired => StorageUiStatus.signInNeeded,
            _ => StorageUiStatus.problem,
          };
    final errorish = ui == StorageUiStatus.problem || ui == StorageUiStatus.signInNeeded;
    // Build a fresh snapshot (not copyWith, whose null means "keep") so a
    // stale error detail is dropped when the card returns to idle/syncing.
    _snapshot = StorageSnapshot(
      status: ui,
      targetName: _snapshot.targetName,
      pending: event.pending,
      detail: errorish
          ? plainStatusDetail(kind: event.kind, code: event.errorCode)
          : null,
      diagnostic: errorish && event.message.isNotEmpty ? event.message : null,
      lastSyncTime:
          ui == StorageUiStatus.idle ? DateTime.now() : _snapshot.lastSyncTime,
      vaultOn: _snapshot.vaultOn,
    );
    notifyListeners();
  }

  /// Reflects the current privacy-lock state on the card's lock glyph.
  void setVaultOn(bool enabled) {
    if (_snapshot.vaultOn == enabled) return;
    _snapshot = _snapshot.copyWith(vaultOn: enabled);
    notifyListeners();
  }

  /// Sets the "Saved to <name>" target label (chooser/commit updates this).
  void setTargetName(String name) {
    if (_snapshot.targetName == name) return;
    _snapshot = _snapshot.copyWith(targetName: name);
    notifyListeners();
  }

  /// Runs the app-supplied retry (typically `provider.sync()`), if wired.
  /// A failing retry reverts the card to the problem state instead of wedging
  /// it on "Syncing…" forever.
  Future<void> retry() async {
    final fn = _onRetry;
    if (fn == null) return;
    // Fresh snapshot: a retry must not keep showing the previous error text or
    // count under a "Syncing…" headline (copyWith cannot clear them).
    _snapshot = StorageSnapshot(
      status: StorageUiStatus.syncing,
      targetName: _snapshot.targetName,
      pending: _snapshot.pending,
      lastSyncTime: _snapshot.lastSyncTime,
      vaultOn: _snapshot.vaultOn,
    );
    notifyListeners();
    try {
      await fn();
    } catch (err) {
      _snapshot = StorageSnapshot(
        status: StorageUiStatus.problem,
        targetName: _snapshot.targetName,
        pending: _snapshot.pending,
        detail: err is KylinDriverError
            ? plainStatusDetail(kind: statusError, code: err.code)
            : "Something went wrong. We'll try again.",
        diagnostic: err is KylinDriverError ? err.message : '$err',
        lastSyncTime: _snapshot.lastSyncTime,
        vaultOn: _snapshot.vaultOn,
      );
      notifyListeners();
    }
  }

  @override
  void dispose() {
    _client?.offStatus();
    _client = null;
    super.dispose();
  }
}
