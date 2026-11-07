import Foundation
import KylinDriverE2E
import SwiftUI

/// One rendered case row.
public struct E2ECaseRow: Identifiable {
    public let id: String
    public let status: String
    public let detail: String

    public init(id: String, status: String, detail: String) {
        self.id = id
        self.status = status
        self.detail = detail
    }
}

/// Runs the shared corpus off the main thread and publishes the rows.
///
/// The runner reads its fixture URLs from the process environment, so the
/// simulator must be launched with `simctl --setenv` (see the README). Without
/// a fixture the view model shows the setup failure instead of crashing.
public final class E2EViewModel: ObservableObject {
    @Published public private(set) var rows: [E2ECaseRow] = []
    @Published public private(set) var summary = "Press Run E2E to execute the shared corpus."
    @Published public private(set) var running = false

    public init() {}

    public func run() {
        guard !running else { return }
        running = true
        summary = "Running the corpus…"
        rows = []

        DispatchQueue.global(qos: .userInitiated).async {
            var produced: [E2ECaseRow] = []
            var line: String
            do {
                let runner = try E2ERunner()
                let report = try runner.run()
                produced = report.cases.map {
                    E2ECaseRow(id: $0.id, status: $0.status, detail: $0.detail)
                }
                let failed = report.cases.filter { $0.status == "fail" }.count
                let skipped = report.cases.filter { $0.status == "skip" }.count
                // The app sandbox cannot write into the checkout, so the report
                // goes to Documents where `simctl get_app_container` can find it.
                let folder = FileManager.default
                    .urls(for: .documentDirectory, in: .userDomainMask).first
                    ?? FileManager.default.temporaryDirectory
                let target = folder.appendingPathComponent(
                    "report-\(report.platform)-\(report.language).json")
                try report.write(to: target)
                line = "\(report.cases.count) cases, \(failed) failed, \(skipped) skipped "
                    + "-> \(target.path)"
            } catch {
                line = "setup failed: \(error)"
            }
            DispatchQueue.main.async {
                self.rows = produced
                self.summary = line
                self.running = false
            }
        }
    }
}

public struct ContentView: View {
    @StateObject private var model = E2EViewModel()

    public init() {}

    public var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 12) {
                    Button("Run E2E") { model.run() }
                        .buttonStyle(.borderedProminent)
                        .disabled(model.running)
                    if model.running {
                        ProgressView()
                    }
                }
                Text(model.summary)
                    .font(.footnote)
                    .foregroundColor(.secondary)
                    .textSelection(.enabled)
                List(model.rows) { row in
                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            Text(row.id)
                                .font(.system(.body, design: .monospaced))
                            Spacer()
                            Text(row.status)
                                .font(.caption).bold()
                                .foregroundColor(color(for: row.status))
                        }
                        Text(row.detail)
                            .font(.caption)
                            .foregroundColor(.secondary)
                    }
                }
                .listStyle(.plain)
            }
            .padding()
            .navigationTitle("KylinDriver E2E")
        }
    }

    private func color(for status: String) -> Color {
        switch status {
        case "pass": return .green
        case "fail": return .red
        default: return .orange
        }
    }
}
