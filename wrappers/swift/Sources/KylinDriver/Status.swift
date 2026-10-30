// Bridges the core's raw status events (tech_design.md §3.10) to the
// StorageStatusCard presentation states (ui_design.md §4.6).
//
// The mapping is a pure function (`applyEvent`) so tests can drive every state
// without a loaded native library; `attach` only wires the real callback.

import Combine
import Foundation

/// The four UI states of the status card (§4.6): caught up / syncing /
/// problem / sign-in needed. `progress` events fold into `.syncing`.
public enum StorageUiStatus: String, Sendable, CaseIterable {
    case idle
    case syncing
    case problem
    case signInNeeded
}

/// An immutable snapshot the card renders from.
public struct StorageSnapshot: Equatable, Sendable {
    /// Caught up / syncing / problem / sign-in needed.
    public var status: StorageUiStatus
    /// Display name of the storage the app saves to ("Saved to Google Drive").
    public var targetName: String?
    /// Items waiting in the queue (shown while `.syncing`).
    public var pending: Int
    /// Plain-language last-error line; never raw core text (§4.6).
    public var detail: String?
    /// The core's own technical message, shown only in the expanded row.
    public var diagnostic: String?
    public var lastSyncTime: Date?
    /// Lock glyph when the privacy lock is on (§4.5 / §4.6).
    public var vaultOn: Bool

    public init(status: StorageUiStatus = .idle, targetName: String? = nil,
                pending: Int = 0, detail: String? = nil, diagnostic: String? = nil,
                lastSyncTime: Date? = nil, vaultOn: Bool = false) {
        self.status = status
        self.targetName = targetName
        self.pending = pending
        self.detail = detail
        self.diagnostic = diagnostic
        self.lastSyncTime = lastSyncTime
        self.vaultOn = vaultOn
    }
}

/// Plain §4.6 wording for a core failure. The core's own message (URLs, "access
/// token expired", …) is technical, so it only ever reaches the expandable
/// detail row — never the card's headline or subtitle.
public func plainStatusDetail(kind: Int32, code: Int32) -> String {
    if kind == statusAuthRequired || code == KdCode.authRequired.rawValue {
        return "Please sign in again."
    }
    switch KdCode(rawValue: code) {
    case .network:
        return "Couldn't reach the drive."
    case .storage:
        return "Couldn't save on this device."
    case .vault:
        return "Your privacy passphrase is needed."
    case .queueFull:
        return "This device is busy. We'll retry shortly."
    default:
        return "Something went wrong. We'll try again."
    }
}

/// Maps §3.10 status kinds to §4.6 UI states and publishes the result.
///
/// Main-actor bound because it feeds SwiftUI: the core delivers events on its
/// sync worker thread, so `attach` hops before touching the snapshot.
@MainActor
public final class StorageStatusController: ObservableObject {
    @Published public private(set) var snapshot: StorageSnapshot

    /// The app-supplied "Try again" action, if wired (typically a sync pass).
    public private(set) var onRetry: (() async throws -> Void)?
    /// The app-supplied "Sign in" action, if wired (OAuth start/complete).
    /// Kept separate from `onRetry`: signing in and retrying are different
    /// actions, and a sync pass can only fail again with `auth_required`.
    public private(set) var onSignIn: (() async throws -> Void)?

    private weak var client: StorageClient?
    private var subscribed = false

    public init(snapshot: StorageSnapshot = StorageSnapshot(),
                onRetry: (() async throws -> Void)? = nil,
                onSignIn: (() async throws -> Void)? = nil) {
        self.snapshot = snapshot
        self.onRetry = onRetry
        self.onSignIn = onSignIn
    }

    /// Attaches to a live client: subscribes to status events and remembers how
    /// to trigger a manual sync pass for the "Try again" affordance.
    public func attach(_ client: StorageClient,
                       targetName: String? = nil,
                       onRetry: (() async throws -> Void)? = nil,
                       onSignIn: (() async throws -> Void)? = nil) throws {
        self.client = client
        self.onRetry = onRetry
        self.onSignIn = onSignIn
        if let targetName { snapshot.targetName = targetName }
        try client.onStatus { [weak self] event in
            Task { @MainActor [weak self] in self?.applyEvent(event) }
        }
        subscribed = true
        // Subscribing is edge-triggered, so an error raised before this view
        // existed would otherwise render as "All caught up". Seed from the
        // event the hub already retained; repeating one that just arrived is
        // harmless.
        applyRetained(try? client.lastStatus())
    }

    /// Seeds the snapshot from the hub's retained event (see `attach`).
    /// `nil` and `idle` are already the default state, so they are ignored.
    public func applyRetained(_ event: StatusEvent?) {
        guard let event, event.kind != statusIdle else { return }
        applyEvent(event)
    }

    /// Applies one decoded event. Pure of native handles.
    public func applyEvent(_ event: StatusEvent) {
        // An auth failure is a sign-in problem whichever kind carries it: the
        // queue flush reports it as `error` with KD_E_AUTH_REQUIRED.
        let ui: StorageUiStatus
        if event.errorCode == KdCode.authRequired.rawValue {
            ui = .signInNeeded
        } else {
            switch event.kind {
            case statusIdle: ui = .idle
            case statusSyncing, statusProgress: ui = .syncing
            case statusError: ui = .problem
            case statusAuthRequired: ui = .signInNeeded
            default: ui = .problem
            }
        }
        let errorish = ui == .problem || ui == .signInNeeded
        // Build a fresh snapshot (not a field-by-field mutation) so a stale
        // error detail is dropped when the card returns to idle/syncing.
        snapshot = StorageSnapshot(
            status: ui,
            targetName: snapshot.targetName,
            pending: Int(event.pending),
            detail: errorish ? plainStatusDetail(kind: event.kind, code: event.errorCode) : nil,
            diagnostic: errorish && !event.message.isEmpty ? event.message : nil,
            lastSyncTime: ui == .idle ? Date() : snapshot.lastSyncTime,
            vaultOn: snapshot.vaultOn
        )
    }

    /// Reflects the current privacy-lock state on the card's lock glyph.
    public func setVaultOn(_ enabled: Bool) {
        guard snapshot.vaultOn != enabled else { return }
        snapshot.vaultOn = enabled
    }

    /// Sets the "Saved to <name>" target label (chooser/commit updates this).
    public func setTargetName(_ name: String) {
        guard snapshot.targetName != name else { return }
        snapshot.targetName = name
    }

    /// Runs the app-supplied retry (typically `provider.sync()`), if wired.
    /// A failing retry reverts the card to the problem state instead of
    /// wedging it on "Syncing…" forever.
    public func retry() async {
        guard let onRetry else { return }
        // Fresh snapshot: a retry must not keep showing the previous error text
        // or count under a "Syncing…" headline.
        snapshot = StorageSnapshot(
            status: .syncing,
            targetName: snapshot.targetName,
            pending: snapshot.pending,
            lastSyncTime: snapshot.lastSyncTime,
            vaultOn: snapshot.vaultOn
        )
        do {
            try await onRetry()
        } catch {
            let driverError = error as? KylinDriverError
            snapshot = StorageSnapshot(
                status: .problem,
                targetName: snapshot.targetName,
                pending: snapshot.pending,
                detail: driverError.map {
                    plainStatusDetail(kind: statusError, code: $0.rawCode)
                } ?? "Something went wrong. We'll try again.",
                diagnostic: driverError?.message ?? "\(error)",
                lastSyncTime: snapshot.lastSyncTime,
                vaultOn: snapshot.vaultOn
            )
        }
    }

    /// Stops delivering events. The trampoline itself stays alive until the
    /// client is closed (see `Provider`/`StorageClient` lifetime notes).
    public func detach() {
        guard subscribed, let client else { return }
        subscribed = false
        try? client.offStatus()
    }
}
