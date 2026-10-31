// KDICloudBridge.swift — CloudKit bridge for the iCloud connector.
//
// Compiled into Apple binaries only (`KYLINDRIVER_CARGO_FEATURES=icloud-bridge scripts/build.py build`)
// and linked into `libkylindriver` by `core/local/build.rs`. It owns transport and
// platform-auth code only: sync policy, conflict resolution and encryption stay in
// the Rust kernel (tech_design.md §3.6).
//
// Contract with the Rust side — one JSON request, one JSON reply:
//   request : {"op":"probe"} | {"op":"list","prefix":..,"cursor":..} |
//             {"op":"read","path":..} |
//             {"op":"write","path":..,"data":"<base64>","expect":..} |
//             {"op":"delete","path":..,"expect":..}
//   reply   : {"ok":true, ...} | {"ok":false,"code":<KD code>,"message":..}
// The numeric codes are the append-only table of tech_design.md §3.8.
//
// Storage model: one CKRecord of type `KDFile` per path in the app's private
// database. The record name is derived from the path, so resolving a path never
// depends on a query index (CloudKit query indexes update asynchronously).
// Fields: `path`, `size`, `mtimeMs`, `content` (CKAsset) — `path` must be
// Queryable + Sorts First in the container schema, see core/native/README.md.
//
// The version marker is "{serverModificationDateMs}|{recordChangeTag}". CloudKit
// documents `recordChangeTag` as an unordered token that only distinguishes two
// versions of one record, and the kernel ranks markers lexicographically
// (model.rs `Lww::decide`), so the ordering key must be the server-assigned
// timestamp. The tag is replayed as the optimistic guard only
// (`.ifServerRecordUnchanged` → KD_E_STALE).

import Foundation
import CloudKit
import CryptoKit
import Security

private let recordType = "KDFile"
private let containerEnv = "KD_ICLOUD_CONTAINER_ID"
private let containerEntitlement = "com.apple.developer.icloud-container-identifiers"
private let pageLimit = 200
/// CloudKit applies no deadline of its own. Without one, a stalled request pins
/// the calling thread forever — and `kd_client_free` joins that thread.
private let requestTimeout: TimeInterval = 30
private let replyTimeout: TimeInterval = 90
/// Bodies cross this boundary inline as base64 JSON. Large files belong to the
/// resumable-upload work, not to the bridge, so they are refused with a typed
/// error rather than risking an unbounded allocation.
private let maxInlineBytes = 16 * 1024 * 1024

// KD error codes (tech_design.md §3.8).
private enum KD {
    static let invalidArg: Int32 = 1
    static let notFound: Int32 = 3
    static let unavailable: Int32 = 4
    static let authRequired: Int32 = 5
    static let network: Int32 = 6
    static let stale: Int32 = 7
    static let storage: Int32 = 10
    static let unsupported: Int32 = 11
    static let internalError: Int32 = 12
}

private struct BridgeError: Error {
    let code: Int32
    let message: String
}

// MARK: - C entry points

/// Runs one bridge request. Returns 0 and a malloc'd UTF-8 reply (freed with
/// `kd_icloud_free`), or a non-zero status when no reply could be produced.
@_cdecl("kd_icloud_call")
public func kdICloudCall(
    _ requestPtr: UnsafePointer<UInt8>?,
    _ requestLen: Int,
    _ responsePtr: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ responseLen: UnsafeMutablePointer<Int>?
) -> Int32 {
    guard let requestPtr, let responsePtr, let responseLen, requestLen > 0 else {
        return 1
    }
    let request = Data(bytes: requestPtr, count: requestLen)
    let reply = ICloudBridge.handle(request)
    let bytes = Array(reply.utf8)
    guard let buffer = malloc(max(bytes.count, 1)) else { return 2 }
    bytes.withUnsafeBytes { raw in
        if let base = raw.baseAddress {
            memcpy(buffer, base, bytes.count)
        }
    }
    responsePtr.pointee = buffer.assumingMemoryBound(to: UInt8.self)
    responseLen.pointee = bytes.count
    return 0
}

@_cdecl("kd_icloud_free")
public func kdICloudFree(_ responsePtr: UnsafeMutablePointer<UInt8>?, _ responseLen: Int) {
    free(responsePtr)
}

// MARK: - Bridge

private enum ICloudBridge {
    static func handle(_ request: Data) -> String {
        guard let object = (try? JSONSerialization.jsonObject(with: request)) as? [String: Any],
              let op = object["op"] as? String
        else {
            return failure(code: KD.invalidArg, message: "malformed bridge request")
        }
        do {
            switch op {
            case "probe":
                return try probeReply()
            case "list":
                return try listReply(prefix: try string(object, "prefix"), cursor: object["cursor"] as? String)
            case "read":
                return try readReply(path: try string(object, "path"))
            case "write":
                return try writeReply(
                    path: try string(object, "path"),
                    data: try string(object, "data"),
                    expect: object["expect"] as? String
                )
            case "delete":
                return try deleteReply(path: try string(object, "path"), expect: object["expect"] as? String)
            default:
                return failure(code: KD.unsupported, message: "unsupported bridge operation: \(op)")
            }
        } catch let error as BridgeError {
            return failure(code: error.code, message: error.message)
        } catch {
            return failure(code: code(for: error), message: error.localizedDescription)
        }
    }

    // MARK: probe

    private static func probeReply() throws -> String {
        let identifier = try container()
        return reply([
            "ok": true,
            "available": true,
            "detail": "CloudKit container \(identifier) — this app's own iCloud space, not the user's iCloud Drive",
        ])
    }

    // MARK: list

    private static func listReply(prefix: String, cursor: String?) throws -> String {
        // `prefix` names a folder in the kernel's flat path space, so a child is
        // "the folder itself" or "anything under `<prefix>/`". A bare BEGINSWITH
        // would also match the sibling file "notes.txt" for the prefix "notes".
        let query: CKQuery
        if prefix.isEmpty {
            query = CKQuery(recordType: recordType, predicate: NSPredicate(value: true))
        } else {
            query = CKQuery(
                recordType: recordType,
                predicate: NSPredicate(
                    format: "path == %@ OR path BEGINSWITH %@",
                    prefix,
                    "\(prefix)/"
                )
            )
        }
        query.sortDescriptors = [NSSortDescriptor(key: "path", ascending: true)]
        let operation = CKQueryOperation(query: query)
        operation.resultsLimit = pageLimit
        if let cursor {
            guard let archived = Data(base64Encoded: cursor),
                  let decoded = try? NSKeyedUnarchiver.unarchivedObject(
                      ofClass: CKQueryOperation.Cursor.self, from: archived)
            else {
                throw BridgeError(code: KD.invalidArg, message: "the list cursor is not valid")
            }
            operation.cursor = decoded
        }

        var records: [CKRecord] = []
        var next: String?
        var failure: Error?
        let done = DispatchSemaphore(value: 0)
        operation.recordFetchedBlock = { records.append($0) }
        operation.queryCompletionBlock = { cursor, error in
            failure = error
            if let cursor,
               let archived = try? NSKeyedArchiver.archivedData(
                   withRootObject: cursor, requiringSecureCoding: true)
            {
                next = archived.base64EncodedString()
            }
            done.signal()
        }
        configure(operation)
        try database().add(operation)
        try finish(operation, done, "CloudKit list for \(prefix.isEmpty ? "/" : prefix)")
        if let failure { throw failure }

        var items: [[String: Any]] = []
        for record in records {
            guard let path = record["path"] as? String, !path.isEmpty else { continue }
            var item: [String: Any] = [
                "path": path,
                "size": (record["size"] as? Int64) ?? 0,
            ]
            if let mtime = record["mtimeMs"] as? Int64 {
                item["mtimeMs"] = mtime
            }
            if let marker = marker(of: record) {
                item["marker"] = marker
            }
            items.append(item)
        }
        var payload: [String: Any] = ["ok": true, "entries": items]
        if let next {
            payload["next"] = next
        }
        return reply(payload)
    }

    // MARK: read

    private static func readReply(path: String) throws -> String {
        let record = try fetchRecord(path: path)
        guard let record else {
            throw BridgeError(code: KD.notFound, message: "\(path): no such record")
        }
        guard let asset = record["content"] as? CKAsset, let url = asset.fileURL,
              let data = try? Data(contentsOf: url)
        else {
            // A record we cannot read content from is not a transient storage
            // fault: it means the container does not hold the KDFile schema this
            // bridge writes, so retrying it forever would never settle.
            throw BridgeError(
                code: KD.internalError,
                message: "\(path): the record carries no content asset (wrong container schema?)"
            )
        }
        guard data.count <= maxInlineBytes else {
            // Bound both directions of the boundary, not just the write side, so
            // a record written by any other client cannot spike the host's memory.
            throw BridgeError(
                code: KD.unsupported,
                message: "\(path): \(data.count) bytes exceeds the \(maxInlineBytes)-byte inline "
                    + "limit of the bridge; resumable CloudKit downloads are not implemented"
            )
        }
        return reply(["ok": true, "data": data.base64EncodedString()])
    }

    // MARK: write

    private static func writeReply(path: String, data: String, expect: String?) throws -> String {
        guard let content = Data(base64Encoded: data) else {
            throw BridgeError(code: KD.invalidArg, message: "\(path): content is not valid base64")
        }
        guard content.count <= maxInlineBytes else {
            throw BridgeError(
                code: KD.unsupported,
                message: "\(path): \(content.count) bytes exceeds the \(maxInlineBytes)-byte inline "
                    + "limit of the bridge; resumable CloudKit uploads are not implemented"
            )
        }
        let existing = try fetchRecord(path: path)
        if let expect {
            guard let existing else {
                throw BridgeError(code: KD.stale, message: "\(path): the record no longer exists")
            }
            guard existing.recordChangeTag == changeTag(of: expect) else {
                throw BridgeError(code: KD.stale, message: "\(path): the record changed on another device")
            }
        }

        // A record name derived from the path makes "one record per path" a
        // property of the store rather than of a query that may lag a write.
        let record = existing ?? CKRecord(
            recordType: recordType,
            recordID: CKRecord.ID(recordName: recordName(for: path))
        )
        record["path"] = path as CKRecordValue
        record["size"] = content.count as CKRecordValue
        record["mtimeMs"] = Int64(Date().timeIntervalSince1970 * 1000) as CKRecordValue

        let assetURL = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("kdicloud-\(UUID().uuidString)")
        // Register the cleanup before the write, so a failed write still removes
        // the half-written temp file instead of leaving it behind on every retry.
        defer { try? FileManager.default.removeItem(at: assetURL) }
        try content.write(to: assetURL)
        record["content"] = CKAsset(fileURL: assetURL)

        let saved = try save(record, conditional: expect != nil)
        guard let marker = marker(of: saved) else {
            throw BridgeError(
                code: KD.internalError,
                message: "\(path): CloudKit saved the record without a change tag"
            )
        }
        return reply(["ok": true, "marker": marker])
    }

    // MARK: delete

    /// The optimistic guard here is a client-side check-then-act (CloudKit
    /// defines no delete-time change token), unlike the write path's server-side
    /// `.ifServerRecordUnchanged`. A concurrent cross-device edit in the window
    /// between fetch and delete is therefore not detected — the record is gone
    /// either way, which is the requested end state.
    private static func deleteReply(path: String, expect: String?) throws -> String {
        guard let record = try fetchRecord(path: path) else {
            throw BridgeError(code: KD.notFound, message: "\(path): no such record")
        }
        if let expect, record.recordChangeTag != changeTag(of: expect) {
            throw BridgeError(code: KD.stale, message: "\(path): the record changed on another device")
        }
        try delete(record, conditional: expect != nil)
        return reply(["ok": true])
    }

    // MARK: CloudKit plumbing

    /// The entitlement array is the only container source a shipped app can rely
    /// on — a bundled process cannot set its own environment. The env var is an
    /// override for a host that holds several containers (and for tests).
    private static func configuredContainer() -> String? {
        if let raw = ProcessInfo.processInfo.environment[containerEnv]?
            .trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty
        {
            return raw
        }
        return entitledContainers().first
    }

    private static func entitledContainers() -> [String] {
        guard let task = SecTaskCreateFromSelf(nil),
              let value = SecTaskCopyValueForEntitlement(
                  task, containerEntitlement as CFString, nil)
        else {
            return []
        }
        return (value as? [String]) ?? []
    }

    /// A missing entitlement must surface as a typed "unavailable", never as a
    /// CloudKit exception, so the chooser can hide the row (tech_design.md §3.6).
    private static func hasEntitlement(_ identifier: String) -> Bool {
        entitledContainers().contains(identifier)
    }

    /// Resolves and validates the container once per request.
    private static func container() throws -> String {
        guard let identifier = configuredContainer() else {
            throw BridgeError(
                code: KD.unavailable,
                message: "no CloudKit container: add \(containerEntitlement) to the app's entitlements "
                    + "or set \(containerEnv)"
            )
        }
        guard hasEntitlement(identifier) else {
            throw BridgeError(
                code: KD.unavailable,
                message: "the app is not entitled to CloudKit container \(identifier)"
            )
        }
        return identifier
    }

    private static func database() throws -> CKDatabase {
        return CKContainer(identifier: try container()).privateCloudDatabase
    }

    /// Fetches by the derived record name, which is strongly consistent. A query
    /// here would read a lagging index: a freshly written path could come back
    /// "not found" and the kernel would honour that as a real remote deletion.
    private static func fetchRecord(path: String) throws -> CKRecord? {
        let operation = CKFetchRecordsOperation(recordIDs: [CKRecord.ID(recordName: recordName(for: path))])
        var found: CKRecord?
        var failure: Error?
        let done = DispatchSemaphore(value: 0)
        operation.fetchRecordsCompletionBlock = { records, error in
            found = records?.values.first
            // `unknownItem` is the "no such record" answer, not a fault.
            if let ck = error as? CKError, ck.code == .unknownItem {
                failure = nil
            } else {
                failure = error
            }
            done.signal()
        }
        configure(operation)
        try database().add(operation)
        try finish(operation, done, "CloudKit fetch of \(path)")
        if let failure { throw failure }
        return found
    }

    /// `savePolicy` is the optimistic guard: `.ifServerRecordUnchanged` makes the
    /// server reject a record whose change tag moved, which becomes KD_E_STALE.
    private static func save(_ record: CKRecord, conditional: Bool) throws -> CKRecord {
        let operation = CKModifyRecordsOperation(recordsToSave: [record], recordIDsToDelete: nil)
        operation.savePolicy = conditional ? .ifServerRecordUnchanged : .changedKeys
        var saved: CKRecord?
        var failure: Error?
        let done = DispatchSemaphore(value: 0)
        operation.modifyRecordsCompletionBlock = { records, _, error in
            saved = records?.first
            failure = error
            done.signal()
        }
        configure(operation)
        try database().add(operation)
        try finish(operation, done, "CloudKit save of \(record.recordID.recordName)")
        if let failure { throw failure }
        guard let saved else {
            throw BridgeError(
                code: KD.internalError,
                message: "CloudKit saved nothing for \(record.recordID.recordName)"
            )
        }
        return saved
    }

    private static func delete(_ record: CKRecord, conditional: Bool) throws {
        let operation = CKModifyRecordsOperation(recordsToSave: nil, recordIDsToDelete: [record.recordID])
        operation.savePolicy = conditional ? .ifServerRecordUnchanged : .changedKeys
        var failure: Error?
        let done = DispatchSemaphore(value: 0)
        operation.modifyRecordsCompletionBlock = { _, _, error in
            failure = error
            done.signal()
        }
        configure(operation)
        try database().add(operation)
        try finish(operation, done, "CloudKit delete of \(record.recordID.recordName)")
        if let failure { throw failure }
    }

    // MARK: operation plumbing

    /// CloudKit never gives up on its own, so every operation carries a deadline.
    private static func configure(_ operation: CKOperation) {
        let config = CKOperation.Configuration()
        config.timeoutIntervalForRequest = requestTimeout
        config.timeoutIntervalForResource = replyTimeout
        operation.configuration = config
    }

    /// Waits for a completion block that may never fire. On a timeout the
    /// operation is cancelled so its session is released, and the caller gets a
    /// retryable typed error instead of a thread pinned for the life of the
    /// process — `kd_client_free` joins the sync worker that is calling us.
    private static func finish(
        _ operation: CKOperation,
        _ done: DispatchSemaphore,
        _ what: String
    ) throws {
        // Give CloudKit's own resource timeout (replyTimeout) a few seconds of
        // headroom so its more specific error wins before the wall deadline fires.
        if done.wait(timeout: .now() + replyTimeout + 5) == .timedOut {
            operation.cancel()
            throw BridgeError(
                code: KD.network,
                message: "\(what): CloudKit did not answer within \(Int(replyTimeout))s"
            )
        }
    }

    /// CloudKit-legal record name (`[A-Za-z0-9._-]{1,255}`) as a pure function of
    /// the path, so a write to a known path can never mint a second record.
    private static func recordName(for path: String) -> String {
        SHA256.hash(data: Data(path.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    /// "{serverModificationDateMs}|{recordChangeTag}" — see the header comment.
    /// The server clock is used because a client clock is exactly what the
    /// kernel's clock-skew rule refuses to trust.
    private static func marker(of record: CKRecord) -> String? {
        guard let tag = record.recordChangeTag, !tag.isEmpty else { return nil }
        let stamp = record.modificationDate.map { Int64($0.timeIntervalSince1970 * 1000) }
            ?? (record["mtimeMs"] as? Int64)
            ?? 0
        // The kernel ranks markers by the pre-`|` key lexicographically, so the
        // ordering key is fixed-width: an unpadded decimal would sort
        // "999999999999" above "1762000000000" the moment the digit width differed.
        return "\(String(format: "%013lld", stamp))|\(tag)"
    }

    /// The kernel replays the whole marker; only the part after the first `|` is
    /// CloudKit's change tag. A marker with no `|` is treated as a bare tag.
    private static func changeTag(of marker: String) -> String {
        String(marker.split(separator: "|", maxSplits: 1, omittingEmptySubsequences: false).last ?? "")
    }

    // MARK: helpers

    private static func string(_ object: [String: Any], _ key: String) throws -> String {
        guard let value = object[key] as? String else {
            throw BridgeError(code: KD.invalidArg, message: "the bridge request is missing '\(key)'")
        }
        return value
    }

    private static func reply(_ object: [String: Any]) -> String {
        guard let data = try? JSONSerialization.data(withJSONObject: object),
              let text = String(data: data, encoding: .utf8)
        else {
            return "{\"ok\":false,\"code\":\(KD.internalError),\"message\":\"the bridge could not encode its reply\"}"
        }
        return text
    }

    private static func failure(code: Int32, message: String) -> String {
        reply(["ok": false, "code": Int(code), "message": message])
    }

    private static func code(for error: Error) -> Int32 {
        guard let ckError = error as? CKError else { return KD.internalError }
        switch ckError.code {
        case .notAuthenticated:
            return KD.authRequired
        case .networkUnavailable, .networkFailure, .serviceUnavailable, .requestRateLimited, .zoneBusy:
            // CloudKit reports an operation that exceeded configure()'s request /
            // resource deadline as `.networkFailure` (there is no dedicated
            // timeout case in CKError.Code), so the transient timeout is already
            // retryable here and never reaches the internal default.
            return KD.network
        case .serverRecordChanged:
            return KD.stale
        case .unknownItem:
            return KD.notFound
        case .missingEntitlement, .badContainer, .permissionFailure:
            return KD.unavailable
        case .quotaExceeded, .partialFailure, .internalError, .serverResponseLost:
            return KD.storage
        case .invalidArguments, .badDatabase:
            return KD.invalidArg
        case .operationCancelled:
            // Cancellation is always ours (a bridge deadline), so it is transient.
            return KD.network
        default:
            return KD.internalError
        }
    }
}
