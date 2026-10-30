// The StorageStatusCard inline persistent indicator (ui_design.md §4.6) as a
// SwiftUI view. It renders the four states — caught up / syncing (with pending
// count) / problem (with a Try again affordance) / sign-in needed — plus the
// lock glyph when the privacy lock is on, and an expandable detail row. It
// never reports the user's data as lost (§4.6 wording rule).
//
// All copy lives in `StatusCardText` so the §4.6 wording is testable without a
// UI host; the view is a thin skin over it.

import Foundation

#if canImport(SwiftUI)
import SwiftUI
#endif

/// The three strings one card state renders: glyph, headline, subtitle.
public struct StatusCardText: Equatable, Sendable {
    public let glyph: String
    public let headline: String
    public let subtitle: String

    public init(glyph: String, headline: String, subtitle: String) {
        self.glyph = glyph
        self.headline = headline
        self.subtitle = subtitle
    }

    public static func make(_ snapshot: StorageSnapshot) -> StatusCardText {
        let glyph: String
        let headline: String
        switch snapshot.status {
        case .idle:
            glyph = "✓"
            headline = "All caught up"
        case .syncing:
            glyph = "⇄"
            headline = "Syncing…"
        case .problem:
            glyph = "⚠"
            headline = "Problem syncing"
        case .signInNeeded:
            glyph = "🔑"
            headline = "Sign-in needed"
        }

        let subtitle: String
        switch snapshot.status {
        case .idle:
            subtitle = snapshot.targetName.map { "Saved to \($0)" } ?? "Saved"
        case .syncing:
            // A pass announces itself before it knows how much is queued, so a
            // zero count must not read as "0 items waiting".
            if snapshot.pending == 0 {
                subtitle = "Checking for changes…"
            } else {
                let noun = snapshot.pending == 1 ? "item" : "items"
                subtitle = "\(snapshot.pending) \(noun) waiting"
            }
        case .problem:
            subtitle = snapshot.detail ?? "Couldn't reach the drive."
        case .signInNeeded:
            subtitle = snapshot.detail ?? "Please sign in again."
        }
        return StatusCardText(glyph: glyph, headline: headline, subtitle: subtitle)
    }
}

/// `HH:mm:ss` in the user's local time zone, for the expanded row.
public func formatSyncTime(_ date: Date) -> String {
    let formatter = DateFormatter()
    formatter.locale = Locale(identifier: "en_US_POSIX")
    formatter.dateFormat = "HH:mm:ss"
    return formatter.string(from: date)
}

#if canImport(SwiftUI)

/// A compact status card bound to a `StorageStatusController`.
public struct StorageStatusCard: View {
    @ObservedObject private var controller: StorageStatusController
    @State private var expanded = false

    public init(controller: StorageStatusController) {
        self.controller = controller
    }

    public var body: some View {
        let snapshot = controller.snapshot
        let text = StatusCardText.make(snapshot)

        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Text(text.glyph).font(.title3)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(text.headline)
                            .accessibilityIdentifier("status-headline")
                        // Lock glyph: the privacy lock is on (§4.5 / §4.6).
                        if snapshot.vaultOn {
                            Image(systemName: "lock.fill")
                                .font(.caption)
                                .accessibilityIdentifier("lock-glyph")
                        }
                    }
                    Text(text.subtitle)
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .accessibilityIdentifier("status-subtitle")
                }
                Spacer()
                // "Try again" runs a sync pass; "Sign in" starts the sign-in
                // flow. They are separate actions — a retry cannot fix an
                // expired token (§4.6).
                switch snapshot.status {
                case .problem:
                    Button("Try again") {
                        Task { await controller.retry() }
                    }
                    .disabled(controller.onRetry == nil)
                    .accessibilityIdentifier("try-again")
                case .signInNeeded:
                    Button("Sign in") {
                        if let signIn = controller.onSignIn {
                            Task { try? await signIn() }
                        }
                    }
                    .disabled(controller.onSignIn == nil)
                    .accessibilityIdentifier("sign-in")
                case .idle, .syncing:
                    EmptyView()
                }
                Button {
                    expanded.toggle()
                } label: {
                    Image(systemName: expanded ? "chevron.up" : "chevron.down")
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("status-disclosure")
            }

            if expanded {
                VStack(alignment: .leading, spacing: 2) {
                    if let target = snapshot.targetName { Text("Target: \(target)") }
                    Text("Pending: \(snapshot.pending)")
                    if let last = snapshot.lastSyncTime { Text("Last sync: \(formatSyncTime(last))") }
                    if let detail = snapshot.detail { Text(detail) }
                    // The core's own message is technical, so it stays below
                    // the plain line (§4.6) instead of becoming the subtitle.
                    if let diagnostic = snapshot.diagnostic {
                        Text(diagnostic)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .accessibilityIdentifier("status-diagnostic")
                    }
                }
                .font(.callout)
                .padding(.leading, 32)
            }
        }
        .padding(.vertical, 6)
    }
}

#endif
