// Command-line entry point for the iOS sample. It delegates to the shared
// runner so a simulator (or a macOS host) can write the frozen report without
// the SwiftUI screen.
//
//   sample-ios-test --self-test [--report <path>]
//   sample-ios-test --probe-missing-library --library <hidden path>
//
// Exit codes: 0 every case passed, 1 at least one case failed, 2 setup failure.

import Foundation
import KylinDriverE2E

let arguments = CommandLine.arguments

func argument(_ name: String) -> String? {
    guard let index = arguments.firstIndex(of: name), index + 1 < arguments.count else {
        return nil
    }
    return arguments[index + 1]
}

if arguments.contains("--probe-missing-library") {
    guard let hiddenPath = argument("--library") else {
        FileHandle.standardError.write(Data("--probe-missing-library requires --library <path>\n".utf8))
        exit(2)
    }
    do {
        try probeMissingLibrary(libraryPath: hiddenPath)
        exit(0)
    } catch {
        FileHandle.standardError.write(Data(("\(error)\n").utf8))
        exit(2)
    }
}

do {
    let runner = try E2ERunner()
    let report = try runner.run()
    let requested = argument("--report")
        ?? "build/reports/report-\(report.platform)-\(report.language).json"
    let target = URL(fileURLWithPath: requested).standardizedFileURL
    try report.write(to: target)

    let failed = report.cases.filter { $0.status == "fail" }.count
    print("sample \(report.language): \(report.cases.count) cases, \(failed) failed -> \(target.path)")
    for entry in report.cases where entry.status != "pass" {
        print("  \(entry.status) \(entry.id): \(entry.detail)")
    }
    exit(failed == 0 ? 0 : 1)
} catch {
    FileHandle.standardError.write(Data(("setup failed: \(error)\n").utf8))
    exit(2)
}
