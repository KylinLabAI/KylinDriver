// The shared Swift corpus runner: the 11 op cases plus `XE-01` … `XE-20`.
//
// It mirrors `samples/e2e/java/.../E2ERunner.java` and `test/e2e/e2e_report.py`:
// one frozen report document, so `test/runners/report.py diff` can prove the
// Swift binding observes exactly what every other language observes.
//
// Desktop (macOS) runs the whole corpus against the loopback WebDAV fixture.
// iOS links the static XCFramework slice and has no child process, so `XE-20`
// records `skip` there instead of claiming a pass.
//
// Everything goes through the public `KylinDriver` facade; the wrapper
// deliberately hides raw client/provider handles and buffers, so the few
// assertions that would need them (null handles, raw `kd_get` capacities) are
// stated in the case detail rather than faked.

import CryptoKit
import Foundation
import KylinDriver

// MARK: - Public value types

/// A setup problem: the corpus cannot run at all (no fixture, no case list).
public enum E2ESetupFailure: Error, CustomStringConvertible {
    case message(String)

    public var description: String {
        switch self {
        case .message(let text): return text
        }
    }
}

/// One row of the report's `cases` array.
public struct E2ECaseResult: Sendable {
    public let id: String
    public let status: String
    public let detail: String
    public let code: String?

    public init(id: String, status: String, detail: String, code: String? = nil) {
        self.id = id
        self.status = status
        self.detail = detail
        self.code = code
    }
}

/// The frozen report document (`test/runners/report.py` owns the schema).
public struct E2EReport: Sendable {
    public let schema: Int
    public let platform: String
    public let language: String
    public let wrapperVersion: String
    public let coreVersion: String
    public let abiVersion: Int
    public let generatedAt: String
    public let cases: [E2ECaseResult]
    public let hashes: [String: String]
    public let listOrder: [String]
    public let errorCodes: [String: String]

    public init(schema: Int, platform: String, language: String, wrapperVersion: String,
                coreVersion: String, abiVersion: Int, generatedAt: String,
                cases: [E2ECaseResult], hashes: [String: String], listOrder: [String],
                errorCodes: [String: String]) {
        self.schema = schema
        self.platform = platform
        self.language = language
        self.wrapperVersion = wrapperVersion
        self.coreVersion = coreVersion
        self.abiVersion = abiVersion
        self.generatedAt = generatedAt
        self.cases = cases
        self.hashes = hashes
        self.listOrder = listOrder
        self.errorCodes = errorCodes
    }

    /// Pretty-printed with sorted keys, so two runs of the same corpus produce
    /// a byte-stable document (apart from `generated_at`).
    public var json: String {
        var caseNodes: [JSONNode] = []
        for entry in cases {
            var pairs: [(String, JSONNode)] = [
                ("id", .string(entry.id)),
                ("status", .string(entry.status)),
                ("detail", .string(entry.detail)),
            ]
            if let code = entry.code {
                pairs.append(("code", .string(code)))
            }
            caseNodes.append(.object(pairs))
        }
        let hashPairs: [(String, JSONNode)] = hashes.keys.sorted().map { ($0, .string(hashes[$0]!)) }
        let errorPairs: [(String, JSONNode)] = errorCodes.keys.sorted().map { ($0, .string(errorCodes[$0]!)) }
        let root: [(String, JSONNode)] = [
            ("schema", .int(schema)),
            ("platform", .string(platform)),
            ("language", .string(language)),
            ("wrapper_version", .string(wrapperVersion)),
            ("core_version", .string(coreVersion)),
            ("abi_version", .int(abiVersion)),
            ("generated_at", .string(generatedAt)),
            ("cases", .array(caseNodes)),
            ("hashes", .object(hashPairs)),
            ("list_order", .array(listOrder.map { JSONNode.string($0) })),
            ("error_codes", .object(errorPairs)),
        ]
        return JSONNode.object(root).render()
    }

    public func write(to url: URL) throws {
        let target = url.standardizedFileURL
        try FileManager.default.createDirectory(at: target.deletingLastPathComponent(),
                                                withIntermediateDirectories: true)
        try Data(json.utf8).write(to: target, options: .atomic)
    }
}

/// `XE-20`'s child process: force one exclusive explicit-path load and report
/// the failure. The message must name the path that was looked for.
public func probeMissingLibrary(libraryPath: String) throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("KylinDriver/xe20-probe-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    let client = try StorageClient(StorageClient.Configuration(
        dataDir: dir.path, intervalMs: 0, libraryPath: libraryPath))
    _ = client.coreVersion()
}

// MARK: - Runner

public final class E2ERunner {

    public static let user = "alice"
    public static let password = "app-password"
    public static let schemaVersion = 1

    public private(set) var stubUrl = ""
    public private(set) var controlUrl = ""
    public private(set) var platform = ""
    public private(set) var language = "swift"
    public private(set) var coreVersionSetting = "unknown"

    private var opCases: [[String: Any]] = []
    private var e2eCases: [[String: Any]] = []
    private var opCaseById: [String: [String: Any]] = [:]
    private var rootListing: [String] = []
    private var notesListing: [String] = []

    private var hashes: [String: String] = [:]
    private var errorCodes: [String: String] = [:]
    private var listOrder: [String] = []

    /// The corpus is read once, at init, so a missing fixture or case list is a
    /// setup failure (exit 2) instead of a report full of failures.
    public init(environment: [String: String] = ProcessInfo.processInfo.environment) throws {
        let stub = environment["KYLINDRIVER_E2E_STUB"] ?? ""
        let control = environment["KYLINDRIVER_E2E_CONTROL"] ?? ""
        guard !stub.isEmpty, !control.isEmpty else {
            throw E2ESetupFailure.message(
                "KYLINDRIVER_E2E_STUB and KYLINDRIVER_E2E_CONTROL must point at "
                    + "`python test/e2e/sample_stub.py --json`")
        }

        if environment["KYLINDRIVER_CRED_STORE"] == nil {
            let warning = "warning: KYLINDRIVER_CRED_STORE is not memory; the core may use "
                + "the OS credential store\n"
            FileHandle.standardError.write(Data(warning.utf8))
        }

        let caseList = environment["KYLINDRIVER_CASE_LIST"] ?? E2ERunner.defaultCaseList()
        let corpusURL = URL(fileURLWithPath: caseList)
        guard FileManager.default.fileExists(atPath: corpusURL.path) else {
            throw E2ESetupFailure.message(
                "case list not found: \(corpusURL.standardizedFileURL.path)")
        }
        let corpusData = try Data(contentsOf: corpusURL)
        guard let corpus = try JSONSerialization.jsonObject(with: corpusData) as? [String: Any] else {
            throw E2ESetupFailure.message("case list is not a JSON object: \(caseList)")
        }
        guard let cases = corpus["cases"] as? [[String: Any]] else {
            throw E2ESetupFailure.message("case list has no `cases` array: \(caseList)")
        }
        guard let e2e = corpus["e2e"] as? [String: Any],
              let behavioural = e2e["cases"] as? [[String: Any]] else {
            throw E2ESetupFailure.message("case list has no `e2e.cases` array: \(caseList)")
        }

        stubUrl = stub
        controlUrl = control
        platform = environment["KYLINDRIVER_PLATFORM"] ?? E2ERunner.hostPlatform()
        language = environment["KYLINDRIVER_SAMPLE_LANGUAGE"] ?? "swift"
        coreVersionSetting = environment["KYLINDRIVER_CORE_VERSION"] ?? "unknown"
        opCases = cases
        e2eCases = behavioural
        for entry in cases {
            if let id = entry["id"] as? String { opCaseById[id] = entry }
        }
        rootListing = E2ERunner.strings(opCaseById["XLANG-LIST-1"]?["expected_paths"])
        notesListing = E2ERunner.strings(opCaseById["XLANG-LIST-2"]?["expected_paths"])
    }

    // MARK: - Report

    /// Execute the op corpus, then `XE-01` … `XE-20`, one reset per case.
    public func run() throws -> E2EReport {
        hashes = [:]
        errorCodes = [:]
        listOrder = []
        var cases: [E2ECaseResult] = []

        try control("/reset", Data())
        do {
            let client = try makeClient("op-corpus")
            defer { try? client.close() }
            let provider = try client.connect(kind: "webdav", label: "webdav",
                                              endpoint: stubUrl, username: E2ERunner.user,
                                              password: E2ERunner.password)
            for entry in opCases {
                cases.append(try runOpCase(entry, provider: provider))
            }
        }

        for meta in e2eCases {
            let caseId = E2ERunner.string(meta["id"])
            try control("/reset", Data())
            cases.append(runE2ECase(caseId, meta))
        }

        let abiVersion = Int(try KylinDriver.coreVersion())
        return E2EReport(
            schema: E2ERunner.schemaVersion,
            platform: platform,
            language: language,
            wrapperVersion: "n/a",
            coreVersion: coreVersionSetting,
            abiVersion: abiVersion,
            generatedAt: E2ERunner.timestamp(),
            cases: cases,
            hashes: hashes,
            listOrder: listOrder,
            errorCodes: errorCodes
        )
    }

    // MARK: - Op corpus

    private func runOpCase(_ entry: [String: Any], provider: Provider) throws -> E2ECaseResult {
        let id = E2ERunner.string(entry["id"])
        let op = E2ERunner.string(entry["op"])
        let path = E2ERunner.string(entry["path"])
        let expectError: String? = entry["expect_error"] as? String
        var produced: Data?
        var paths: [String]?

        do {
            switch op {
            case "put":
                let payload = E2ERunner.payload(of: entry)
                try provider.put(path, payload)
                produced = payload
            case "get":
                produced = try provider.get(path)
            case "list":
                paths = try provider.list(path).items.map { $0.path }
            case "delete":
                try provider.delete(path)
            default:
                throw E2ESetupFailure.message("unknown op \(op)")
            }
        } catch let failure as KylinDriverError {
            guard let expected = expectError else {
                throw E2ECaseFailure("unexpected \(failure.name) (\(failure.description))")
            }
            if expected != failure.name {
                throw E2ECaseFailure("expected \(expected), got \(failure.name)")
            }
            return E2ECaseResult(id: id, status: "pass", detail: "typed error matched",
                                 code: failure.name)
        }

        if let expected = expectError {
            throw E2ECaseFailure("expected \(expected), operation succeeded")
        }

        if op == "put" || op == "get" {
            let data = produced ?? Data()
            let digest = E2ERunner.sha256(data)
            if op == "get", let wanted = entry["sha256"] as? String, wanted != digest {
                throw E2ECaseFailure("sha256 \(digest) != \(wanted)")
            }
            hashes[path] = digest
        } else if op == "list" {
            let listed = paths ?? []
            if entry["expected_paths"] != nil {
                let wanted = E2ERunner.strings(entry["expected_paths"])
                if wanted != listed {
                    throw E2ECaseFailure("paths \(listed) != \(wanted)")
                }
            }
            // An empty prefix is the root listing the report carries verbatim.
            if path.isEmpty { listOrder = listed }
        }
        return E2ECaseResult(id: id, status: "pass", detail: "operation matched the corpus")
    }

    // MARK: - XE dispatch

    private func runE2ECase(_ caseId: String, _ meta: [String: Any]) -> E2ECaseResult {
        do {
            let outcome = try dispatch(caseId, meta)
            return E2ECaseResult(id: caseId, status: "pass", detail: outcome.detail,
                                 code: outcome.code.isEmpty ? nil : outcome.code)
        } catch let skip as E2ESkip {
            return E2ECaseResult(id: caseId, status: "skip", detail: skip.message)
        } catch let failure as E2ECaseFailure {
            return E2ECaseResult(id: caseId, status: "fail", detail: failure.message)
        } catch {
            return E2ECaseResult(id: caseId, status: "fail",
                                 detail: "\(type(of: error)): \(error)")
        }
    }

    private func dispatch(_ caseId: String, _ meta: [String: Any]) throws -> E2EOutcome {
        switch caseId {
        case "XE-01": return try xe01(meta)
        case "XE-02": return try xe02(meta)
        case "XE-03": return try xe03(meta)
        case "XE-04": return try xe04(meta)
        case "XE-05": return try xe05(meta)
        case "XE-06": return try storageCase(put: "XLANG-PUT-1", sha: "XLANG-GET-1")
        case "XE-07": return try storageCase(put: "XLANG-PUT-2", sha: "XLANG-GET-2")
        case "XE-08": return try storageCase(put: "XLANG-PUT-3", sha: "XLANG-PUT-3")
        case "XE-09": return try xe09(meta)
        case "XE-10": return try xe10(meta)
        case "XE-11": return try xe11(meta)
        case "XE-12": return try xe12(meta)
        case "XE-13": return try xe13(meta)
        case "XE-14": return try xe14(meta)
        case "XE-15": return try xe15(meta)
        case "XE-16": return try xe16(meta)
        case "XE-17": return try xe17(meta)
        case "XE-18": return try xe18(meta)
        case "XE-19": return try xe19(meta)
        case "XE-20": return try xe20(meta)
        default: throw E2ESetupFailure.message("unknown case id \(caseId)")
        }
    }

    // MARK: - XE cases

    private func xe01(_ meta: [String: Any]) throws -> E2EOutcome {
        let version = try KylinDriver.coreVersion()
        let wanted = E2ERunner.long(E2ERunner.expectation(meta)["abi_version"])
        if Int(version) != wanted {
            throw E2ECaseFailure(String(format: "kd_version is 0x%08x, expected 0x%08x",
                                        version, UInt32(wanted)))
        }
        // Loading the facade's symbol table already resolved every required
        // entry point or threw; this loop covers the documented result codes.
        var messages: [String: String] = [:]
        for code in 0...12 {
            let message = try KylinDriver.errorMessage(Int32(code))
            if message.isEmpty {
                throw E2ECaseFailure("kd_error_message(\(code)) is empty")
            }
            messages[E2ERunner.errorName(Int32(code))] = message
        }
        errorCodes.merge(messages) { _, new in new }
        return E2EOutcome(
            detail: String(format: "abi 0x%08x, 24 required symbols, 13 error texts", version),
            code: "KD_OK")
    }

    private func xe02(_ meta: [String: Any]) throws -> E2EOutcome {
        let directory = try scratch("xe02")
        let client = try StorageClient(StorageClient.Configuration(dataDir: directory.path))
        var isDirectory: ObjCBool = false
        let exists = FileManager.default.fileExists(atPath: directory.path,
                                                   isDirectory: &isDirectory)
        if !exists || !isDirectory.boolValue {
            throw E2ECaseFailure("kd_client_new did not create the data dir")
        }
        try client.close()
        // A repeated free must be a no-op, not a double free.
        try client.close()
        do {
            _ = try client.providers()
            throw E2ECaseFailure("a freed client still answered")
        } catch let error as KylinDriverError {
            if error.code?.name != "KD_E_INVALID_ARG" {
                throw E2ECaseFailure("a freed client answered with \(error.name)")
            }
        }
        return E2EOutcome(
            detail: "create/free ok; free twice safe; use after free typed INVALID_ARG; "
                + "a null config is not expressible through the Swift facade",
            code: "KD_OK")
    }

    private func xe03(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe03")
        defer { try? client.close() }
        // `providers()` is the chooser surface: it lists the rows this build can
        // actually use, so the compiled-in registry count is not observable here.
        let rows = try client.providers()
        if rows.isEmpty {
            throw E2ECaseFailure("the chooser lists no usable provider")
        }
        var kinds: [String] = []
        for (index, row) in rows.enumerated() {
            if row.kind.isEmpty || row.label.isEmpty || row.displayName.isEmpty {
                throw E2ECaseFailure("provider \(index) has an empty kind/label/display name")
            }
            kinds.append(row.kind)
            if row.kind == "webdav" && !row.available {
                throw E2ECaseFailure("webdav is compiled in but reported unavailable")
            }
        }
        let required = E2ERunner.strings(E2ERunner.expectation(meta)["available"])
        for kind in required where !kinds.contains(kind) {
            throw E2ECaseFailure("required provider '\(kind)' is missing from \(kinds)")
        }
        return E2EOutcome(
            detail: "\(rows.count) usable providers (the compiled-in count is not exposed): "
                + "\(kinds.sorted())",
            code: "KD_OK")
    }

    private func xe04(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe04")
        defer { try? client.close() }
        let probe = try client.probe(kind: "webdav")
        if !probe.available {
            throw E2ECaseFailure("webdav probe reported unavailable: \(probe.detail)")
        }
        var unknown = ""
        do {
            _ = try client.probe(kind: "not-a-provider")
            throw E2ECaseFailure("an unknown provider kind probed successfully")
        } catch let error as KylinDriverError {
            unknown = error.name
        }
        let typed = E2ERunner.strings(E2ERunner.expectation(meta)["typed_errors"])
        if !typed.contains(unknown) {
            throw E2ECaseFailure("unknown provider returned \(unknown), expected one of \(typed)")
        }
        return E2EOutcome(detail: "webdav available; unknown kind -> \(unknown)", code: "KD_OK")
    }

    private func xe05(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe05")
        defer { try? client.close() }
        let provider = try connectStub(client, "connect")
        try expectCode("kd_provider_disconnect", { try provider.remove() }, wanted: .ok)

        var wrongName = ""
        var wrongProvider: Provider?
        do {
            wrongProvider = try client.connect(kind: "webdav", label: "webdav",
                                               endpoint: stubUrl, username: E2ERunner.user,
                                               password: "wrong-password")
        } catch let error as KylinDriverError {
            wrongName = error.name
        }
        try wrongProvider?.close()

        let expected = E2ERunner.string(E2ERunner.expectation(meta)["error"])
        if wrongName != expected {
            throw E2ECaseFailure("wrong credentials returned \(wrongName), expected \(expected)")
        }
        if try remoteBytes("notes/hello.txt") != nil {
            throw E2ECaseFailure("wrong credentials still wrote to the provider")
        }
        _ = try connectStub(client, "reconnect")
        return E2EOutcome(
            detail: "verified connect/disconnect ok; wrong password typed; nothing persisted",
            code: "KD_OK")
    }

    private func xe09(_ meta: [String: Any]) throws -> E2EOutcome {
        throw E2ESkip(
            "the Swift facade performs the cap-0 probe and the exact-capacity read inside "
                + "every get(), but it does not expose raw kd_get buffers, so the padded and "
                + "short-buffer branches are not observable from Swift; the C, Rust and Java "
                + "suites cover them")
    }

    private func xe10(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe10")
        defer { try? client.close() }
        let provider = try connectStub(client, "connect")
        for caseId in ["XLANG-PUT-1", "XLANG-PUT-2", "XLANG-PUT-3"] {
            _ = try putAndHash(provider, caseId)
        }
        let paths = try listPaths(provider, "")
        if paths != rootListing {
            throw E2ECaseFailure("root listing is \(paths), expected \(rootListing)")
        }
        let notes = try listPaths(provider, "notes")
        if notes != notesListing {
            throw E2ECaseFailure("notes listing is \(notes), expected \(notesListing)")
        }
        listOrder = rootListing
        return E2EOutcome(detail: "root \(rootListing); notes \(notesListing)", code: "KD_OK")
    }

    private func xe11(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe11")
        defer { try? client.close() }
        let provider = try connectStub(client, "connect")
        let blob = E2ERunner.string(opCaseById["XLANG-DELETE-1"]?["path"])
        let missing = E2ERunner.string(opCaseById["XLANG-ERR-1"]?["path"])
        for caseId in ["XLANG-PUT-1", "XLANG-PUT-2", "XLANG-PUT-3"] {
            _ = try putAndHash(provider, caseId)
        }
        try expectCode("delete \(blob)", { try provider.delete(blob) }, wanted: .ok)
        try waitFor("remote delete \(blob)") { try self.remoteBytes(blob) == nil }
        try expectCode("get after delete", { _ = try provider.get(blob) }, wanted: .notFound)
        try expectCode("get missing", { _ = try provider.get(missing) }, wanted: .notFound)
        if try listPaths(provider, "").contains(blob) {
            throw E2ECaseFailure("deleted object is still listed")
        }
        return E2EOutcome(
            detail: "delete ok; post-delete and missing reads NOT_FOUND; list clean",
            code: "KD_E_NOT_FOUND")
    }

    private func xe12(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe12")
        defer { try? client.close() }
        let provider = try connectStub(client, "connect")
        let traversal = E2ERunner.string(opCaseById["XLANG-ERR-2"]?["path"])
        let emptyPath = E2ERunner.string(opCaseById["XLANG-ERR-3"]?["path"])

        try expectCode("put traversal", { try provider.put(traversal, Data("x".utf8)) },
                       wanted: .invalidArgument)
        try expectCode("get empty path", { _ = try provider.get(emptyPath) },
                       wanted: .invalidArgument)
        // A null out-buffer and a null client handle are not expressible through
        // the Swift facade; the C, Rust and Java suites cover those two calls.

        let path = try putAndHash(provider, "XLANG-PUT-1")
        let got = try provider.get(path)
        if got != payload("XLANG-PUT-1") {
            throw E2ECaseFailure("client reuse returned the wrong bytes")
        }
        return E2EOutcome(
            detail: "traversal/empty typed; client still usable; null out/client are not "
                + "expressible through the Swift facade",
            code: "KD_E_INVALID_ARG")
    }

    private func xe13(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe13")
        defer { try? client.close() }
        let provider = try connectStub(client, "connect")
        try control("/offline", Data())

        guard let entry = opCaseById["XLANG-PUT-1"] else {
            throw E2ECaseFailure("case XLANG-PUT-1 missing from the corpus")
        }
        let path = E2ERunner.string(entry["path"])
        let data = E2ERunner.payload(of: entry)
        try provider.put(path, data)
        let stats = try client.queueStats()
        let minPending = E2ERunner.long(E2ERunner.expectation(meta)["min_pending"])
        if Int(stats.pending) < minPending {
            throw E2ECaseFailure("offline put queued \(stats.pending) writes, expected >="
                + "\(minPending)")
        }

        try control("/online", Data())
        try expectCode("kd_sync after reconnect", { try provider.sync(restoreProbe: true) },
                       wanted: .ok)
        try waitFor("queue drain") { try client.queueStats().pending == 0 }
        if try remoteBytes(path) != data {
            throw E2ECaseFailure("queued write never reached the provider")
        }
        hashes[path] = E2ERunner.sha256(data)
        return E2EOutcome(
            detail: "queued \(stats.pending) while offline; flushed after reconnect",
            code: "KD_OK")
    }

    private func xe14(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe14")
        defer { try? client.close() }
        let provider = try connectStub(client, "connect")

        // The facade maps the core's NOT_FOUND to `nil` here, which is the same
        // "no event yet" observation the Java runner checks by code.
        if let earlier = try client.lastStatus() {
            throw E2ECaseFailure("status_last before events returned \(earlier.state)")
        }
        let sink = StatusSink()
        try client.onStatus { event in sink.append(event) }

        guard let entry = opCaseById["XLANG-PUT-1"] else {
            throw E2ECaseFailure("case XLANG-PUT-1 missing from the corpus")
        }
        try provider.put(E2ERunner.string(entry["path"]), E2ERunner.payload(of: entry))
        try provider.sync()
        try waitFor("status events") { sink.count > 0 }

        let expected = E2ERunner.strings(E2ERunner.expectation(meta)["event_kinds"])
        if !sink.snapshot.contains(where: { expected.contains(statusName(for: $0.kind)) }) {
            throw E2ECaseFailure("sync emitted no expected status kind \(expected)")
        }
        guard let last = try client.lastStatus() else {
            throw E2ECaseFailure("kd_status_last did not retain a sync lifecycle event")
        }
        if !expected.contains(statusName(for: last.kind)) {
            throw E2ECaseFailure("kd_status_last did not retain a sync lifecycle event")
        }
        try expectCode("kd_status_unsubscribe", { try client.offStatus() }, wanted: .ok)
        let delivered = sink.count
        try provider.sync()
        Thread.sleep(forTimeInterval: 0.5)
        if sink.count != delivered {
            throw E2ECaseFailure("events were delivered after unsubscribe")
        }
        return E2EOutcome(detail: "unsubscribe stopped delivery at \(delivered)", code: "KD_OK")
    }

    private func xe15(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe15")
        defer { try? client.close() }
        let provider = try connectStub(client, "connect")
        let vaultWasEnabled = try provider.vaultStatus()
        if vaultWasEnabled {
            throw E2ECaseFailure("vault reported enabled before enable")
        }
        try expectCode("kd_vault_enable",
                       { try provider.vaultEnable(passphrase: E2ERunner.password) }, wanted: .ok)
        let vaultEnabled = try provider.vaultStatus()
        if !vaultEnabled {
            throw E2ECaseFailure("vault did not report enabled")
        }

        guard let entry = opCaseById["XLANG-PUT-1"] else {
            throw E2ECaseFailure("case XLANG-PUT-1 missing from the corpus")
        }
        let path = E2ERunner.string(entry["path"])
        let data = E2ERunner.payload(of: entry)
        try provider.put(path, data)
        try expectCode("kd_sync under vault", { try provider.sync() }, wanted: .ok)
        try waitFor("sealed upload") { try self.remoteBytes(path) != nil }
        guard let remote = try remoteBytes(path) else {
            throw E2ECaseFailure("the sealed object never reached the provider")
        }
        if remote == data || String(decoding: remote, as: UTF8.self).contains("KylinDriver") {
            throw E2ECaseFailure("remote bytes are plaintext while the vault is enabled")
        }

        let got = try provider.get(path)
        if got != data {
            throw E2ECaseFailure("vault roundtrip bytes differ")
        }
        hashes[path] = E2ERunner.sha256(got)

        try expectCode("kd_vault_disable",
                       { try provider.vaultDisable(passphrase: E2ERunner.password) }, wanted: .ok)
        if try provider.vaultStatus() {
            throw E2ECaseFailure("vault still reports enabled after disable")
        }
        try syncUntil(provider, "plaintext upload after disable") {
            try self.remoteBytes(path) == data
        }
        return E2EOutcome(
            detail: "ciphertext \(remote.count) bytes, roundtrip exact, disable restored plaintext",
            code: "KD_OK")
    }

    private func xe16(_ meta: [String: Any]) throws -> E2EOutcome {
        let path = "shared/notes.md"
        let alpha = Data("alpha".utf8)
        let beta = Data("beta".utf8)
        let gamma = Data("gamma".utf8)
        let first = try makeClient("xe16-a")
        defer { try? first.close() }
        let second = try makeClient("xe16-b")
        defer { try? second.close() }
        let a = try connectStub(first, "connect A")
        let b = try connectStub(second, "connect B")

        try a.put(path, alpha)
        try syncUntil(a, "A's upload") { try self.remoteBytes(path) == alpha }
        try b.put(path, beta)
        try syncUntil(b, "B's upload") { try self.remoteBytes(path) == beta }
        try syncUntil(a, "A pull") { (try? a.get(path)) == Optional(beta) }

        try a.put(path, gamma)
        try syncUntil(a, "A's second upload") { try self.remoteBytes(path) == gamma }
        try syncUntil(b, "B pull") { (try? b.get(path)) == Optional(gamma) }
        hashes[path] = E2ERunner.sha256(gamma)
        return E2EOutcome(detail: "newer marker won in both directions", code: "KD_OK")
    }

    private func xe17(_ meta: [String: Any]) throws -> E2EOutcome {
        let directory = try scratch("xe17")
        let path = E2ERunner.string(opCaseById["XLANG-PUT-1"]?["path"])
        let queuedPath = "notes/queued.txt"
        let data = E2ERunner.payload(of: opCaseById["XLANG-PUT-1"] ?? [:])
        let queued = Data("queued after restart\n".utf8)

        // Phase 1: a synced object on a live provider.
        let first = try StorageClient(StorageClient.Configuration(dataDir: directory.path))
        let firstProvider = try connectStub(first, "initial connect")
        try firstProvider.put(path, data)
        try syncUntil(firstProvider, "initial sync") { try self.remoteBytes(path) == data }
        try first.close()

        // Phase 2: restart while the provider is unreachable.
        try control("/offline", Data())
        let second = try StorageClient(StorageClient.Configuration(dataDir: directory.path))
        let secondProvider = try connectStub(second, "reconnect while offline")
        let got = try secondProvider.get(path)
        if got != data {
            throw E2ECaseFailure("offline read after restart did not return the synced bytes")
        }
        try secondProvider.put(queuedPath, queued)
        if try second.queueStats().pending < 1 {
            throw E2ECaseFailure("offline put after restart did not queue")
        }
        try second.close()

        // Phase 3: another restart once the provider is back.
        try control("/online", Data())
        let third = try StorageClient(StorageClient.Configuration(dataDir: directory.path))
        defer { try? third.close() }
        let thirdProvider = try connectStub(third, "reconnect after recovery")
        try syncUntil(thirdProvider, "queue drain after restart") {
            let pending = try third.queueStats().pending
            let remote = try self.remoteBytes(queuedPath)
            return pending == 0 && remote == queued
        }
        hashes[queuedPath] = E2ERunner.sha256(queued)
        return E2EOutcome(
            detail: "offline read exact; queued write survived restart and flushed",
            code: "KD_OK")
    }

    private func xe18(_ meta: [String: Any]) throws -> E2EOutcome {
        let client = try makeClient("xe18")
        defer { try? client.close() }
        let before = try client.providers().count
        let handle = try connectStub(client, "connect")
        try expectCode("kd_provider_disconnect", { try handle.remove() }, wanted: .ok)
        // Freeing a fresh handle without touching the configuration.
        let fresh = try connectStub(client, "reconnect")
        try fresh.close()
        let after = try client.providers().count
        if after != before {
            throw E2ECaseFailure(
                "provider registry count changed after handle free (\(before) -> \(after))")
        }
        return E2EOutcome(
            detail: "disconnect + fresh-free safe; chooser count stable at \(after); "
                + "free(null) is not expressible through the Swift facade",
            code: "KD_OK")
    }

    private func xe19(_ meta: [String: Any]) throws -> E2EOutcome {
        var messages: [String: String] = [:]
        for code in E2ERunner.longs(E2ERunner.expectation(meta)["codes"]) {
            let first = try KylinDriver.errorMessage(Int32(code))
            let second = try KylinDriver.errorMessage(Int32(code))
            if first.isEmpty {
                throw E2ECaseFailure("kd_error_message(\(code)) is empty")
            }
            if first != second {
                throw E2ECaseFailure("kd_error_message(\(code)) is not stable")
            }
            messages[E2ERunner.errorName(Int32(code))] = first
        }
        // An unknown code must survive; the facade answers with a placeholder.
        _ = try KylinDriver.errorMessage(99)
        errorCodes.merge(messages) { _, new in new }
        return E2EOutcome(detail: "\(messages.count) stable texts; unknown code survived",
                          code: "KD_OK")
    }

    private func xe20(_ meta: [String: Any]) throws -> E2EOutcome {
        #if os(macOS)
        let hidden = try scratch("xe20").appendingPathComponent("libkylindriver-not-there")
        let executable = Bundle.main.executablePath ?? CommandLine.arguments[0]
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = ["--probe-missing-library", "--library", hidden.path]
        let stderrPipe = Pipe()
        process.standardError = stderrPipe
        process.standardOutput = Pipe()

        // The child only prints one line, so the pipe cannot fill up; a bounded
        // wait keeps a wedged process from hanging the lane (the Java runner
        // waits 120s for the same reason).
        let finished = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in finished.signal() }
        do {
            try process.run()
        } catch {
            throw E2ECaseFailure("could not launch the missing-library child: \(error)")
        }
        if finished.wait(timeout: .now() + 120) == .timedOut {
            process.terminate()
            throw E2ECaseFailure("the missing-library child did not exit within 120s")
        }
        let stderr = stderrPipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        let status = process.terminationStatus
        let text = String(decoding: stderr, as: UTF8.self)
        let wanted = Int32(E2ERunner.long(E2ERunner.expectation(meta)["exit_code"]))
        if status != wanted {
            throw E2ECaseFailure("hiding the library exited \(status), expected \(wanted): "
                + text.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        if !text.contains(hidden.path) {
            throw E2ECaseFailure("the failure message did not name the library it looked for")
        }
        let parent = hidden.deletingLastPathComponent().path
        if FileManager.default.fileExists(atPath: parent) {
            let contents = (try? FileManager.default.contentsOfDirectory(atPath: parent)) ?? []
            if !contents.isEmpty {
                throw E2ECaseFailure("a missing-library process still wrote content")
            }
        }
        return E2EOutcome(detail: "exit \(wanted); message names the hidden path", code: "KD_OK")
        #else
        throw E2ESkip(
            "iOS links the static XCFramework slice into the app binary: there is no dylib path "
                + "to hide and no child process to spawn, so XE-20 is covered by the desktop suites")
        #endif
    }

    // MARK: - Shared case helpers

    private func storageCase(put putRef: String, sha shaRef: String) throws -> E2EOutcome {
        let client = try makeClient("storage-\(putRef.lowercased())")
        defer { try? client.close() }
        let provider = try connectStub(client, "connect")
        guard let shaEntry = opCaseById[shaRef] else {
            throw E2ECaseFailure("case \(shaRef) missing from the corpus")
        }
        let path = try putAndHash(provider, putRef)
        let got = try provider.get(path)
        let expected = payload(putRef)
        if got != expected {
            throw E2ECaseFailure("roundtrip bytes differ for \(path)")
        }
        let size = E2ERunner.long(opCaseById[putRef]?["size"])
        if got.count != size {
            throw E2ECaseFailure("get reported \(got.count) bytes, expected \(size)")
        }
        if E2ERunner.sha256(got) != E2ERunner.string(shaEntry["sha256"]) {
            throw E2ECaseFailure("sha256 mismatch for \(path)")
        }
        if try remoteBytes(path) != expected {
            throw E2ECaseFailure("provider did not store \(path) byte-identically")
        }
        return E2EOutcome(detail: "\(path): \(got.count) bytes, sha256 ok", code: "KD_OK")
    }

    private func putAndHash(_ provider: Provider, _ caseId: String) throws -> String {
        guard let entry = opCaseById[caseId] else {
            throw E2ECaseFailure("case \(caseId) missing from the corpus")
        }
        let data = E2ERunner.payload(of: entry)
        let path = E2ERunner.string(entry["path"])
        try provider.put(path, data)
        try waitFor("remote \(path)") { try self.remoteBytes(path) == data }
        hashes[path] = E2ERunner.sha256(data)
        return path
    }

    private func listPaths(_ provider: Provider, _ prefix: String) throws -> [String] {
        try provider.list(prefix).items.map { $0.path }
    }

    private func expectCode(_ what: String, _ body: () throws -> Void,
                            wanted: KdCode) throws {
        do {
            try body()
        } catch let error as KylinDriverError {
            if error.code != Optional(wanted) {
                throw E2ECaseFailure("\(what): expected \(wanted.name), got \(error.name)")
            }
            return
        }
        if wanted == .ok { return }
        throw E2ECaseFailure("\(what): expected \(wanted.name), operation succeeded")
    }

    private func makeClient(_ name: String) throws -> StorageClient {
        let directory = try scratch(name)
        return try StorageClient(StorageClient.Configuration(dataDir: directory.path))
    }

    private func connectStub(_ client: StorageClient, _ stage: String) throws -> Provider {
        do {
            return try client.connect(kind: "webdav", label: "webdav", endpoint: stubUrl,
                                      username: E2ERunner.user, password: E2ERunner.password)
        } catch let failure as KylinDriverError {
            throw E2ECaseFailure("\(stage): \(failure.description)")
        }
    }

    private func scratch(_ name: String) throws -> URL {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("KylinDriver", isDirectory: true)
            .appendingPathComponent("swift-e2e", isDirectory: true)
            .appendingPathComponent(
                "\(name)-\(ProcessInfo.processInfo.processIdentifier)-\(UUID().uuidString.prefix(8))",
                isDirectory: true)
        try FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
        return base
    }

    // MARK: - Fixture control channel

    private func control(_ route: String, _ body: Data) throws {
        let (status, _) = try controlRaw(route, body)
        if status != 200 {
            throw E2ECaseFailure("control \(route) returned \(status)")
        }
    }

    /// The stored object bytes, or `nil` for 404. The body is the raw path.
    private func remoteBytes(_ path: String) throws -> Data? {
        let (status, body) = try controlRaw("/bytes", Data(path.utf8))
        if status == 404 { return nil }
        if status != 200 {
            throw E2ECaseFailure("control /bytes returned \(status)")
        }
        return body
    }

    private func controlRaw(_ route: String, _ body: Data) throws -> (status: Int, body: Data) {
        guard let url = URL(string: controlUrl + route) else {
            throw E2ECaseFailure("control \(route): invalid URL")
        }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("application/octet-stream", forHTTPHeaderField: "Content-Type")
        request.setValue("\(body.count)", forHTTPHeaderField: "Content-Length")
        request.httpBody = body

        let box = HTTPBox()
        let done = DispatchSemaphore(value: 0)
        URLSession.shared.dataTask(with: request) { data, response, error in
            box.error = error
            box.status = (response as? HTTPURLResponse)?.statusCode ?? 0
            box.body = data ?? Data()
            done.signal()
        }.resume()
        done.wait()
        if let error = box.error {
            throw E2ECaseFailure("control \(route) failed: \(error.localizedDescription)")
        }
        return (box.status, box.body)
    }

    private func waitFor(_ what: String, timeout: TimeInterval = 20,
                         _ condition: () throws -> Bool) throws {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if try condition() { return }
            Thread.sleep(forTimeInterval: 0.2)
        }
        throw E2ECaseFailure("timed out waiting for \(what)")
    }

    private func syncUntil(_ provider: Provider, _ what: String,
                           _ condition: () throws -> Bool) throws {
        let deadline = Date().addingTimeInterval(30)
        while Date() < deadline {
            try expectCode("kd_sync", { try provider.sync() }, wanted: .ok)
            if try condition() { return }
            Thread.sleep(forTimeInterval: 0.2)
        }
        throw E2ECaseFailure("timed out waiting for \(what)")
    }

    // MARK: - Corpus helpers

    static func defaultCaseList() -> String {
        let environment = ProcessInfo.processInfo.environment
        if let explicit = environment["KYLINDRIVER_CASE_LIST"], !explicit.isEmpty {
            return explicit
        }
        let relative = "test/case_lists/core.json"
        if FileManager.default.fileExists(atPath: relative) { return relative }
        // A simulator/app process starts in "/", so fall back to the checkout
        // this module was compiled from.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // KylinDriverE2E
            .deletingLastPathComponent()   // Sources
            .deletingLastPathComponent()   // swift
            .deletingLastPathComponent()   // e2e
            .deletingLastPathComponent()   // samples
            .deletingLastPathComponent()   // repo root
        return root.appendingPathComponent(relative).path
    }

    static func hostPlatform() -> String {
        #if os(iOS)
        let name = "ios"
        #elseif os(macOS)
        let name = "darwin"
        #elseif os(Linux)
        let name = "linux"
        #elseif os(Windows)
        let name = "windows"
        #else
        let name = "unknown"
        #endif
        #if arch(arm64)
        let bits = "arm64"
        #elseif arch(x86_64)
        let bits = "x64"
        #else
        let bits = "unknown"
        #endif
        return "\(name)-\(bits)"
    }

    private static func timestamp() -> String {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(secondsFromGMT: 0)
        formatter.dateFormat = "yyyy-MM-dd'T'HH:mm:ss'Z'"
        return formatter.string(from: Date())
    }

    private func payload(_ caseId: String) -> Data {
        guard let entry = opCaseById[caseId] else { return Data("x".utf8) }
        return E2ERunner.payload(of: entry)
    }

    private static func payload(of entry: [String: Any]) -> Data {
        if let text = entry["payload_utf8"] as? String { return Data(text.utf8) }
        if let base64 = entry["payload_base64"] as? String,
           let data = Data(base64Encoded: base64) {
            return data
        }
        return Data("x".utf8)
    }

    private static func sha256(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    private static func expectation(_ meta: [String: Any]) -> [String: Any] {
        meta["expect"] as? [String: Any] ?? [:]
    }

    private static func strings(_ value: Any?) -> [String] {
        guard let list = value as? [Any] else { return [] }
        return list.map { E2ERunner.string($0) }
    }

    private static func longs(_ value: Any?) -> [Int] {
        guard let list = value as? [Any] else { return [] }
        return list.map { E2ERunner.long($0) }
    }

    private static func long(_ value: Any?) -> Int {
        if let number = value as? NSNumber { return number.intValue }
        if let text = value as? String, let parsed = Int(text) { return parsed }
        return 0
    }

    private static func string(_ value: Any?) -> String {
        guard let value else { return "" }
        if let text = value as? String { return text }
        return String(describing: value)
    }

    private static func errorName(_ code: Int32) -> String {
        KdCode(rawValue: code)?.name ?? "KD_UNKNOWN_\(code)"
    }
}

// MARK: - Small value types

private struct E2EOutcome {
    let detail: String
    let code: String
}

private struct E2ECaseFailure: Error, CustomStringConvertible {
    let message: String

    init(_ message: String) { self.message = message }

    var description: String { message }
}

private struct E2ESkip: Error, CustomStringConvertible {
    let message: String

    init(_ message: String) { self.message = message }

    var description: String { message }
}

/// Status events arrive on the core's sync worker, so the sink locks.
private final class StatusSink: @unchecked Sendable {
    private let lock = NSLock()
    private var items: [StatusEvent] = []

    func append(_ event: StatusEvent) {
        lock.lock()
        items.append(event)
        lock.unlock()
    }

    var count: Int {
        lock.lock()
        defer { lock.unlock() }
        return items.count
    }

    var snapshot: [StatusEvent] {
        lock.lock()
        defer { lock.unlock() }
        return items
    }
}

private final class HTTPBox: @unchecked Sendable {
    var status = 0
    var body = Data()
    var error: Error?
}

// MARK: - Deterministic JSON writer

/// Minimal writer: two-space indent, `"key": value`, insertion order for
/// objects. Mirrors the Java runner's writer so reports compare byte for byte.
private enum JSONNode {
    case null
    case bool(Bool)
    case int(Int)
    case double(Double)
    case string(String)
    case array([JSONNode])
    case object([(String, JSONNode)])

    func render() -> String {
        var out = ""
        write(into: &out, depth: 0)
        out += "\n"
        return out
    }

    private func write(into out: inout String, depth: Int) {
        switch self {
        case .null:
            out += "null"
        case .bool(let value):
            out += value ? "true" : "false"
        case .int(let value):
            out += String(value)
        case .double(let value):
            out += String(value)
        case .string(let value):
            JSONNode.writeString(value, into: &out)
        case .array(let items):
            out += "["
            for (index, item) in items.enumerated() {
                if index > 0 { out += "," }
                out += "\n" + String(repeating: "  ", count: depth + 1)
                item.write(into: &out, depth: depth + 1)
            }
            if !items.isEmpty { out += "\n" + String(repeating: "  ", count: depth) }
            out += "]"
        case .object(let pairs):
            out += "{"
            for (index, pair) in pairs.enumerated() {
                if index > 0 { out += "," }
                out += "\n" + String(repeating: "  ", count: depth + 1)
                JSONNode.writeString(pair.0, into: &out)
                out += ": "
                pair.1.write(into: &out, depth: depth + 1)
            }
            if !pairs.isEmpty { out += "\n" + String(repeating: "  ", count: depth) }
            out += "}"
        }
    }

    private static func writeString(_ text: String, into out: inout String) {
        out += "\""
        for scalar in text.unicodeScalars {
            switch scalar.value {
            case 0x22: out += "\\\""
            case 0x5C: out += "\\\\"
            case 0x0A: out += "\\n"
            case 0x0D: out += "\\r"
            case 0x09: out += "\\t"
            default:
                if scalar.value < 0x20 {
                    out += String(format: "\\u%04x", scalar.value)
                } else {
                    out.unicodeScalars.append(scalar)
                }
            }
        }
        out += "\""
    }
}
