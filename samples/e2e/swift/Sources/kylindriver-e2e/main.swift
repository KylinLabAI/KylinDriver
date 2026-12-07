// Desktop entry point for the shared Swift E2E runner.
//
//   kylindriver-e2e --self-test [--report <path>]
//   kylindriver-e2e --probe-missing-library
//
// Exit codes: 0 every case passed, 1 at least one case failed, 2 setup failure.
// `skip` is recorded in the report but does not fail the run: the mobile lane
// cannot spawn a child process, and a skip is excluded from `report.py diff`.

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
    guard let library = argument("--library"), !library.isEmpty else {
        FileHandle.standardError.write(Data("--library is required for --probe-missing-library\n".utf8))
        exit(2)
    }
    do {
        try probeMissingLibrary(libraryPath: library)
        exit(0)
    } catch {
        // The message names the path that was looked for (XE-20 asserts that).
        FileHandle.standardError.write(Data(("\(error)\n").utf8))
        exit(2)
    }
}

// `--self-test` is part of the sample contract; the corpus always runs.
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
