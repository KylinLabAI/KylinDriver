// The pickProvider() storage chooser (ui_design.md §4.1) as a SwiftUI view.
//
// It renders exactly the compiled-in provider rows the core returns — absent
// connectors are simply not listed. The iCloud row uses the honest,
// container-scoped wording required by §3.12; the previously chosen row shows
// a "currently saving here" badge.
//
// The selection rules live in `PickProviderModel` so they are testable without
// a UI host; the view is a thin skin over it.

import Foundation

#if canImport(SwiftUI)
import SwiftUI
#endif

/// A short, honest description line per provider kind (§4.1). Keys match the
/// core's `KINDS` table (`webdav`, `google_drive`, `onedrive`, `huawei_drive`,
/// `icloud`); an unknown kind yields an empty line rather than a guess.
public func providerDescriptor(_ kind: String) -> String {
    switch kind {
    case "webdav": return "Synology · QNAP · TrueNAS · Jianguoyun · …"
    case "google_drive": return "Sign in with your Google account"
    case "onedrive": return "Sign in with Microsoft"
    case "huawei_drive": return "Sign in with your HUAWEI ID"
    // §3.12: never imply access to the rest of the user's iCloud Drive.
    case "icloud": return "No access to the rest of iCloud Drive"
    default: return ""
    }
}

/// The user-facing title for a chooser row. The iCloud row is labelled with the
/// honest, container-scoped phrase (§3.12) rather than the core's internal
/// display name ("iCloud Drive (CloudKit container)"), which would imply
/// whole-Drive access.
public func providerTitle(_ row: ProviderRow) -> String {
    row.kind == "icloud" ? "This app's space in your iCloud" : row.displayName
}

/// Selection rules for the chooser. Pure value type — no UI, no native handle.
public struct PickProviderModel: Equatable {
    public let rows: [ProviderRow]
    public let currentKind: String?
    public private(set) var selectedKind: String?

    public init(rows: [ProviderRow], currentKind: String? = nil, selectedKind: String? = nil) {
        self.rows = rows
        self.currentKind = currentKind
        self.selectedKind = selectedKind
    }

    /// The "Continue" button is enabled only once a usable row is picked.
    public var canContinue: Bool { selection != nil }

    public var selection: ProviderRow? {
        guard let selectedKind else { return nil }
        return rows.first { $0.kind == selectedKind && $0.available }
    }

    /// Selects a row. Returns `false` when the row is unavailable — an absent
    /// connector cannot be picked, because connecting could only fail.
    @discardableResult
    public mutating func select(_ row: ProviderRow) -> Bool {
        guard row.available else { return false }
        selectedKind = row.kind
        return true
    }

    public func isSelected(_ row: ProviderRow) -> Bool { selectedKind == row.kind }

    public func isCurrent(_ row: ProviderRow) -> Bool { row.kind == currentKind }
}

#if canImport(SwiftUI)

/// The chooser body. Embed it in a `.sheet` and dismiss from `onPick` /
/// `onCancel`; there is no built-in "await a dialog" idiom in SwiftUI, so the
/// result is delivered through a closure.
public struct PickProviderView: View {
    @State private var model: PickProviderModel

    private let onPick: (ProviderRow) -> Void
    private let onCancel: () -> Void

    public init(rows: [ProviderRow], currentKind: String? = nil,
                onPick: @escaping (ProviderRow) -> Void,
                onCancel: @escaping () -> Void) {
        _model = State(initialValue: PickProviderModel(rows: rows, currentKind: currentKind))
        self.onPick = onPick
        self.onCancel = onCancel
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Choose where your data is saved").font(.headline)
            Text("This app will store its data in the place you pick. You can change it anytime.")
                .font(.callout)
                .foregroundStyle(.secondary)

            List(model.rows, id: \.kind) { row in
                Button {
                    model.select(row)
                } label: {
                    HStack(alignment: .top, spacing: 8) {
                        Image(systemName: model.isSelected(row) ? "largecircle.fill.circle" : "circle")
                            .foregroundStyle(row.available ? .primary : .secondary)
                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: 8) {
                                Text(providerTitle(row))
                                if model.isCurrent(row) {
                                    Text("currently saving here").font(.caption)
                                        .accessibilityIdentifier("current-badge")
                                }
                            }
                            Text(providerDescriptor(row.kind))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .accessibilityIdentifier("descriptor-\(row.kind)")
                        }
                    }
                }
                .buttonStyle(.plain)
                .disabled(!row.available)
                .accessibilityAddTraits(model.isSelected(row) ? .isSelected : [])
            }

            HStack {
                Spacer()
                Button("Cancel", action: onCancel)
                Button("Continue") {
                    if let picked = model.selection { onPick(picked) }
                }
                .keyboardShortcut(.defaultAction)
                .disabled(!model.canContinue)
                .accessibilityIdentifier("continue")
            }
        }
        .padding(20)
        .frame(minWidth: 420)
    }
}

#endif
