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
//             {"op":"delete","path":..,"expect":..} |
//             {"op":"readBegin","path":..} |
//             {"op":"readPart","path":..,"part":..} |
//             {"op":"writeBegin","path":..,"total":..,"count":..,"chunkSize":..,"expect":..} |
//             {"op":"writePart","path":..,"session":..,"part":..,"data":"<base64>"} |
//             {"op":"writeCommit","path":..,"session":..,"count":..,"total":..,"chunkSize":..,"expect":..} |
//             {"op":"writeAbort","path":..,"session":..}
//   reply   : {"ok":true, ...} | {"ok":false,"code":<KD code>,"message":..}
// The numeric codes are the append-only table of tech_design.md §3.8.
//
// Storage model: one CKRecord of type `KDFile` per path in the app's private
// database. The record name is derived from the path, so resolving a path never
// depends on a query index (CloudKit query indexes update asynchronously).
// Fields: `path`, `size`, `mtimeMs`, `content` (CKAsset) — `path` must be
// Queryable + Sorts First in the container schema, see core/native/README.md.
// Files uploaded through the chunked ops are stored as `chunked = 1` metadata
// plus one `KDFilePart` record per part (record name `<file>.<index>`, fields
// `path`, `session`, `part`, `content`); `KDFile` then carries no asset. Parts
// carry the upload session token so a commit can prove it is assembling its own
// parts and a read can reject leftovers from an abandoned session. Because the
// part names are a pure function of (path, index), a replayed part overwrites
// the earlier bytes instead of minting a second record — which is what makes
// `write_chunk` idempotent.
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
private let partRecordType = "KDFilePart"
private let containerEnv = "KD_ICLOUD_CONTAINER_ID"
private let containerEntitlement = "com.apple.developer.icloud-container-identifiers"
private let pageLimit = 200
/// CloudKit applies no deadline of its own. Without one, a stalled request pins
/// the calling thread forever — and `kd_client_free` joins that thread.
private let requestTimeout: TimeInterval = 30
private let replyTimeout: TimeInterval = 90
/// Bodies cross this boundary inline as base64 JSON. Anything larger travels as
/// parts: at most 16 MiB per request, so neither the host's memory nor the reply
/// buffer grows with the file.
private let maxInlineBytes = 16 * 1024 * 1024
/// Default part size for reads of a file another client wrote inline. Chunked
/// uploads carry their own `chunkSize` in the metadata record.
private let partBytes = 16 * 1024 * 1024
/// Fields a request needs without paying for the asset download.
private let metadataKeys = [
    "path", "size", "mtimeMs", "chunked", "chunkCount", "chunkSize", "chunkSession",
]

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
            case "readBegin":
                return try readBeginReply(path: try string(object, "path"))
            case "readPart":
                return try readPartReply(
                    path: try string(object, "path"),
                    part: try integer(object, "part")
                )
            case "writeBegin":
                return try writeBeginReply(
                    path: try string(object, "path"),
                    total: try integer(object, "total"),
                    count: try integer(object, "count"),
                    chunkSize: try integer(object, "chunkSize"),
                    expect: object["expect"] as? String
                )
            case "writePart":
                return try writePartReply(
                    path: try string(object, "path"),
                    session: try string(object, "session"),
                    part: try integer(object, "part"),
                    data: try string(object, "data")
                )
            case "writeCommit":
                return try writeCommitReply(
                    path: try string(object, "path"),
                    session: try string(object, "session"),
                    count: try integer(object, "count"),
                    total: try integer(object, "total"),
                    chunkSize: try integer(object, "chunkSize"),
                    expect: object["expect"] as? String
                )
            case "writeAbort":
                return try writeAbortReply(
                    path: try string(object, "path"),
                    session: try string(object, "session")
                )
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
            // The inline op has a hard memory bound in both directions, so a
            // larger body must travel through `readBegin` / `readPart`.
            throw BridgeError(
                code: KD.unsupported,
                message: "\(path): \(data.count) bytes exceeds the \(maxInlineBytes)-byte inline "
                    + "limit of the bridge; use readBegin/readPart for chunked reads"
            )
        }
        return reply(["ok": true, "data": data.base64EncodedString()])
    }

    // MARK: chunked read

    /// Metadata the caller needs to plan a bounded read: the size, whether the
    /// file is stored as parts, and the part geometry that produced it.
    private static func readBeginReply(path: String) throws -> String {
        guard let record = try fetchRecord(path: path, content: false) else {
            throw BridgeError(code: KD.notFound, message: "\(path): no such record")
        }
        let size = (record["size"] as? Int64) ?? 0
        let chunked = isChunked(record)
        let chunkSize = declaredChunkSize(record)
        let count = chunked
            ? ((record["chunkCount"] as? Int64) ?? 0)
            : partCount(total: size, chunkSize: chunkSize)
        var payload: [String: Any] = [
            "ok": true,
            "size": size,
            "chunked": chunked,
            "count": count,
            "chunkSize": chunkSize,
        ]
        if let marker = marker(of: record) {
            payload["marker"] = marker
        }
        return reply(payload)
    }

    /// One bounded slice of a file. A chunked file reads its part record; an
    /// inline file is sliced out of its asset, which CloudKit has already
    /// materialised on disk, so neither branch loads the whole file into memory.
    private static func readPartReply(path: String, part: Int64) throws -> String {
        guard part >= 0 else {
            throw BridgeError(code: KD.invalidArg, message: "\(path): part \(part) is negative")
        }
        guard let metadata = try fetchRecord(path: path, content: false) else {
            throw BridgeError(code: KD.notFound, message: "\(path): no such record")
        }
        let size = (metadata["size"] as? Int64) ?? 0
        let chunked = isChunked(metadata)
        let chunkSize = declaredChunkSize(metadata)
        let count = chunked
            ? ((metadata["chunkCount"] as? Int64) ?? 0)
            : partCount(total: size, chunkSize: chunkSize)
        guard part < count else {
            throw BridgeError(
                code: KD.invalidArg,
                message: "\(path): part \(part) is outside 0..<\(count)"
            )
        }
        let expected = expectedPartBytes(total: size, chunkSize: chunkSize, part: part)

        if chunked {
            guard let session = metadata["chunkSession"] as? String, !session.isEmpty else {
                throw BridgeError(
                    code: KD.internalError,
                    message: "\(path): the metadata names no upload session (wrong container schema?)"
                )
            }
            let name = partRecordName(path: path, session: session, part: part)
            let parts = try fetchRecords(
                [CKRecord.ID(recordName: name)], desiredKeys: ["path", "session", "part", "content"])
            guard let stored = parts[name], let asset = stored["content"] as? CKAsset,
                  let url = asset.fileURL
            else {
                throw BridgeError(
                    code: KD.internalError,
                    message: "\(path): part \(part) is missing from the committed upload"
                )
            }
            // With session-scoped names this is a schema regression, not a
            // normal race: a part of this session always carries this token.
            guard (stored["session"] as? String) == session else {
                throw BridgeError(
                    code: KD.internalError,
                    message: "\(path): part \(part) carries the wrong upload session"
                )
            }
            let data = try Data(contentsOf: url)
            guard data.count == Int(expected) else {
                throw BridgeError(
                    code: KD.internalError,
                    message: "\(path): part \(part) holds \(data.count) of \(expected) bytes"
                )
            }
            return reply(["ok": true, "data": data.base64EncodedString()])
        }

        // Inline file: CloudKit already downloaded the whole asset to disk, so a
        // seek + bounded read is enough even though the file exceeds 16 MiB.
        guard let record = try fetchRecord(path: path, content: true),
              let asset = record["content"] as? CKAsset, let url = asset.fileURL
        else {
            throw BridgeError(
                code: KD.internalError,
                message: "\(path): the record carries no content asset (wrong container schema?)"
            )
        }
        let start = part * chunkSize
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        try handle.seek(toOffset: UInt64(start))
        guard let data = try handle.read(upToCount: Int(expected)), data.count == Int(expected) else {
            throw BridgeError(
                code: KD.internalError,
                message: "\(path): part \(part) could not be read from the asset"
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
                    + "limit of the bridge; use writeBegin/writePart/writeCommit for large files"
            )
        }
        let existing = try fetchRecord(path: path, content: false)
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
        // An inline write supersedes any chunked upload of this path: clear the
        // part geometry so reads take the inline branch again.
        record["chunked"] = Int64(0) as CKRecordValue
        record["chunkCount"] = Int64(0) as CKRecordValue
        record["chunkSize"] = Int64(0) as CKRecordValue
        record["chunkSession"] = nil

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
        // Bytes staged by an abandoned chunked upload are unreachable now.
        try? cleanupParts(path: path, keepingSession: nil, count: 0)
        return reply(["ok": true, "marker": marker])
    }

    // MARK: chunked write

    /// Opens a resumable upload. The geometry is planned by the Rust kernel; the
    /// bridge validates it and mints the session token every part carries.
    /// `expect` is the same optimistic guard as the inline write, so a session
    /// never starts on top of a version a peer already changed.
    private static func writeBeginReply(
        path: String,
        total: Int64,
        count: Int64,
        chunkSize: Int64,
        expect: String?
    ) throws -> String {
        guard total > 0, chunkSize > 0, chunkSize <= Int64(partBytes),
              count == partCount(total: total, chunkSize: chunkSize)
        else {
            throw BridgeError(
                code: KD.invalidArg,
                message: "\(path): \(total) bytes do not fit \(count) parts of \(chunkSize)"
            )
        }
        let existing = try fetchRecord(path: path, content: false)
        if let expect {
            guard let existing else {
                throw BridgeError(code: KD.stale, message: "\(path): the record no longer exists")
            }
            guard existing.recordChangeTag == changeTag(of: expect) else {
                throw BridgeError(code: KD.stale, message: "\(path): the record changed on another device")
            }
        }
        return reply(["ok": true, "session": UUID().uuidString])
    }

    /// One idempotent part upload. The record name is a pure function of
    /// (path, session, part), so replaying an acknowledged part overwrites its
    /// own bytes instead of minting a second record or corrupting the object.
    private static func writePartReply(
        path: String,
        session: String,
        part: Int64,
        data: String
    ) throws -> String {
        guard part >= 0, !session.isEmpty else {
            throw BridgeError(code: KD.invalidArg, message: "\(path): invalid part request")
        }
        guard let content = Data(base64Encoded: data) else {
            throw BridgeError(code: KD.invalidArg, message: "\(path): part \(part) is not valid base64")
        }
        guard content.count <= partBytes else {
            throw BridgeError(
                code: KD.invalidArg,
                message: "\(path): part \(part) is \(content.count) bytes, above the "
                    + "\(partBytes)-byte part limit"
            )
        }
        let record = CKRecord(
            recordType: partRecordType,
            recordID: CKRecord.ID(recordName: partRecordName(path: path, session: session, part: part))
        )
        record["path"] = path as CKRecordValue
        record["session"] = session as CKRecordValue
        record["part"] = part as CKRecordValue
        record["mtimeMs"] = Int64(Date().timeIntervalSince1970 * 1000) as CKRecordValue
        let assetURL = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("kdicloud-part-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: assetURL) }
        try content.write(to: assetURL)
        record["content"] = CKAsset(fileURL: assetURL)
        _ = try save(record, conditional: false)
        return reply(["ok": true])
    }

    /// Commits the upload: proves every part of this session landed, then writes
    /// the metadata record that makes the file visible. The parts stay in the
    /// container as the file's bytes, so a large file never becomes one oversized
    /// CloudKit asset and a read can fetch it part by part.
    private static func writeCommitReply(
        path: String,
        session: String,
        count: Int64,
        total: Int64,
        chunkSize: Int64,
        expect: String?
    ) throws -> String {
        guard count > 0, total > 0, chunkSize > 0, chunkSize <= Int64(partBytes),
              count == partCount(total: total, chunkSize: chunkSize)
        else {
            throw BridgeError(
                code: KD.invalidArg,
                message: "\(path): \(total) bytes do not fit \(count) parts of \(chunkSize)"
            )
        }
        let existing = try fetchRecord(path: path, content: false)
        if let expect {
            guard let existing else {
                throw BridgeError(code: KD.stale, message: "\(path): the record no longer exists")
            }
            guard existing.recordChangeTag == changeTag(of: expect) else {
                throw BridgeError(code: KD.stale, message: "\(path): the record changed on another device")
            }
        }
        try verifyParts(path: path, session: session, count: count)

        let record = existing ?? CKRecord(
            recordType: recordType,
            recordID: CKRecord.ID(recordName: recordName(for: path))
        )
        record["path"] = path as CKRecordValue
        record["size"] = total as CKRecordValue
        record["mtimeMs"] = Int64(Date().timeIntervalSince1970 * 1000) as CKRecordValue
        record["chunked"] = Int64(1) as CKRecordValue
        record["chunkCount"] = count as CKRecordValue
        record["chunkSize"] = chunkSize as CKRecordValue
        record["chunkSession"] = session as CKRecordValue
        record["content"] = nil
        let saved = try save(record, conditional: expect != nil)
        guard let marker = marker(of: saved) else {
            throw BridgeError(
                code: KD.internalError,
                message: "\(path): CloudKit saved the record without a change tag"
            )
        }
        // Parts of an earlier session (or indices above the new geometry) are
        // unreachable garbage; drop them best effort so they stop holding the
        // user's quota.
        try? cleanupParts(path: path, keepingSession: session, count: count)
        return reply(["ok": true, "marker": marker])
    }

    /// Drops this session's parts after a failed or abandoned upload. A session
    /// that is already committed is left alone: its parts are the live file, and
    /// a caller retrying an upload whose commit acknowledgement was lost may
    /// abort the very session that succeeded.
    private static func writeAbortReply(path: String, session: String) throws -> String {
        guard !session.isEmpty else {
            throw BridgeError(code: KD.invalidArg, message: "\(path): invalid abort request")
        }
        if let record = try fetchRecord(path: path, content: false),
           isChunked(record),
           (record["chunkSession"] as? String) == session
        {
            return reply(["ok": true])
        }
        if let stale = try? queryParts(path: path) {
            try? deleteRecords(
                stale.filter { ($0["session"] as? String) == session }.map { $0.recordID })
        }
        return reply(["ok": true])
    }

    // MARK: delete

    /// The optimistic guard here is a client-side check-then-act (CloudKit
    /// defines no delete-time change token), unlike the write path's server-side
    /// `.ifServerRecordUnchanged`. A concurrent cross-device edit in the window
    /// between fetch and delete is therefore not detected — the record is gone
    /// either way, which is the requested end state.
    private static func deleteReply(path: String, expect: String?) throws -> String {
        guard let record = try fetchRecord(path: path, content: false) else {
            throw BridgeError(code: KD.notFound, message: "\(path): no such record")
        }
        if let expect, record.recordChangeTag != changeTag(of: expect) {
            throw BridgeError(code: KD.stale, message: "\(path): the record changed on another device")
        }
        try delete(record, conditional: expect != nil)
        // The parts are the file's bytes for a chunked upload, so they must go
        // with the metadata record. A leftover part is garbage, never content.
        try? cleanupParts(path: path, keepingSession: nil, count: 0)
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
        #if os(macOS)
        guard let task = SecTaskCreateFromSelf(nil),
              let value = SecTaskCopyValueForEntitlement(
                  task, containerEntitlement as CFString, nil)
        else {
            return []
        }
        return (value as? [String]) ?? []
        #else
        // iOS does not expose the process's own entitlements to user code. A host
        // that knows its container sets `KD_ICLOUD_CONTAINER_ID`; otherwise CloudKit
        // enforces the entitlement when the container is opened.
        return []
        #endif
    }

    /// A missing entitlement must surface as a typed "unavailable", never as a
    /// CloudKit exception, so the chooser can hide the row (tech_design.md §3.6).
    private static func hasEntitlement(_ identifier: String) -> Bool {
        #if os(macOS)
        return entitledContainers().contains(identifier)
        #else
        // The process cannot read its own entitlements on iOS, so CloudKit is the
        // authority: an unauthorized container fails when it is opened.
        return true
        #endif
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
    /// `content: false` asks only for the metadata keys, so a request that never
    /// reads the bytes does not download the asset.
    private static func fetchRecord(path: String, content: Bool = true) throws -> CKRecord? {
        let id = CKRecord.ID(recordName: recordName(for: path))
        let found = try fetchRecords([id], desiredKeys: content ? nil : metadataKeys)
        return found[id.recordName]
    }

    /// Batched, strongly consistent record fetch. Missing records are answered
    /// as "absent" (`unknownItem`), never as a transient fault.
    private static func fetchRecords(
        _ ids: [CKRecord.ID],
        desiredKeys: [String]?
    ) throws -> [String: CKRecord] {
        var found: [String: CKRecord] = [:]
        var start = 0
        while start < ids.count {
            let end = min(start + pageLimit, ids.count)
            let batch = Array(ids[start..<end])
            let operation = CKFetchRecordsOperation(recordIDs: batch)
            operation.desiredKeys = desiredKeys
            var failure: Error?
            var recordFailure: Error?
            let done = DispatchSemaphore(value: 0)
            operation.perRecordCompletionBlock = { record, _, error in
                if let record {
                    found[record.recordID.recordName] = record
                } else if let error = error as? CKError, error.code == .unknownItem {
                    // Absent is an answer, not a fault.
                } else if let error {
                    // Any other per-record error (network, auth) must not be
                    // mistaken for a missing record: a caller would treat that
                    // as "part lost" or "file deleted".
                    recordFailure = error
                }
            }
            operation.fetchRecordsCompletionBlock = { _, error in
                failure = error
                done.signal()
            }
            configure(operation)
            try database().add(operation)
            try finish(operation, done, "CloudKit fetch of \(batch.count) record(s)")
            if let error = failure as? CKError,
               error.code == .unknownItem || error.code == .partialFailure
            {
                // `.partialFailure` is the aggregate; the per-record blocks carry
                // the detail, and `recordFailure` re-raises anything that is not
                // a genuine absence.
                failure = nil
            }
            if let failure { throw failure }
            if let failure = recordFailure { throw failure }
            start = end
        }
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

    // MARK: part records

    /// True when this file's bytes live in `KDFilePart` records rather than in
    /// the metadata record's own asset.
    private static func isChunked(_ record: CKRecord) -> Bool {
        ((record["chunked"] as? Int64) ?? 0) != 0
    }

    private static func declaredChunkSize(_ record: CKRecord) -> Int64 {
        if let size = record["chunkSize"] as? Int64, size > 0 {
            return size
        }
        return Int64(partBytes)
    }

    private static func partCount(total: Int64, chunkSize: Int64) -> Int64 {
        guard total > 0, chunkSize > 0 else { return 0 }
        return (total + chunkSize - 1) / chunkSize
    }

    /// Bytes in one part; the last part is short by the file's remainder.
    private static func expectedPartBytes(total: Int64, chunkSize: Int64, part: Int64) -> Int64 {
        min(chunkSize, total - part * chunkSize)
    }

    private static func partRecordName(path: String, session: String, part: Int64) -> String {
        // Session-scoped on purpose: an overwrite stages its parts beside the
        // committed file's parts instead of replacing them in place, so a failed
        // or aborted re-upload can never corrupt the version still being served.
        "\(recordName(for: path)).\(session).p\(part)"
    }

    /// Every part of `session` must be present before the metadata record may
    /// become visible: a commit that skipped a part would publish a truncated
    /// file as a complete one.
    private static func verifyParts(path: String, session: String, count: Int64) throws {
        let ids = (0..<count).map {
            CKRecord.ID(recordName: partRecordName(path: path, session: session, part: $0))
        }
        let found = try fetchRecords(ids, desiredKeys: ["path", "session", "part"])
        var missing: [Int64] = []
        for index in 0..<count {
            let name = partRecordName(path: path, session: session, part: index)
            guard let record = found[name], (record["session"] as? String) == session else {
                missing.append(index)
                continue
            }
        }
        if let first = missing.first {
            // Every part was acknowledged before the caller reached commit, so a
            // gap is lost state, not a transient fault: retrying the same commit
            // can never fill it.
            throw BridgeError(
                code: KD.internalError,
                message: "\(path): \(missing.count) part(s) of this upload are missing "
                    + "(from part \(first)); restart the upload"
            )
        }
    }

    /// All part records of one path, paging the query cursor. Only cleanup uses
    /// this: reads and commits resolve parts by their derived names, so they do
    /// not depend on the (asynchronously updated) `path` query index.
    private static func queryParts(path: String) throws -> [CKRecord] {
        var collected: [CKRecord] = []
        var pageCursor: CKQueryOperation.Cursor?
        repeat {
            let operation: CKQueryOperation
            if let pageCursor {
                operation = CKQueryOperation(cursor: pageCursor)
            } else {
                operation = CKQueryOperation(query: CKQuery(
                    recordType: partRecordType,
                    predicate: NSPredicate(format: "path == %@", path)))
            }
            operation.resultsLimit = pageLimit
            operation.desiredKeys = ["path", "session", "part"]
            var records: [CKRecord] = []
            var next: CKQueryOperation.Cursor?
            var failure: Error?
            let done = DispatchSemaphore(value: 0)
            operation.recordFetchedBlock = { records.append($0) }
            operation.queryCompletionBlock = { cursor, error in
                next = cursor
                failure = error
                done.signal()
            }
            configure(operation)
            try database().add(operation)
            try finish(operation, done, "CloudKit part query for \(path)")
            if let failure { throw failure }
            collected.append(contentsOf: records)
            pageCursor = next
        } while pageCursor != nil
        return collected
    }

    /// Best-effort removal of parts that can no longer be read: everything when
    /// `keepingSession` is nil (inline write or delete), and outside the
    /// committed geometry otherwise.
    private static func cleanupParts(
        path: String,
        keepingSession: String?,
        count: Int64
    ) throws {
        let parts = try queryParts(path: path)
        let stale = parts.filter { record in
            guard let keepingSession else { return true }
            let index = (record["part"] as? Int64) ?? -1
            return (record["session"] as? String) != keepingSession || index < 0 || index >= count
        }
        try deleteRecords(stale.map { $0.recordID })
    }

    private static func deleteRecords(_ ids: [CKRecord.ID]) throws {
        var start = 0
        while start < ids.count {
            let end = min(start + pageLimit, ids.count)
            let batch = Array(ids[start..<end])
            let operation = CKModifyRecordsOperation(recordsToSave: nil, recordIDsToDelete: batch)
            var failure: Error?
            var recordFailure: Error?
            let done = DispatchSemaphore(value: 0)
            if #available(macOS 12.0, iOS 15.0, *) {
                operation.perRecordDeleteBlock = { _, result in
                    guard case let .failure(error) = result else { return }
                    if let error = error as? CKError, error.code == .unknownItem {
                        // Already gone is the requested end state.
                        return
                    }
                    recordFailure = error
                }
            }
            operation.modifyRecordsCompletionBlock = { _, _, error in
                failure = error
                done.signal()
            }
            configure(operation)
            try database().add(operation)
            try finish(operation, done, "CloudKit cleanup of \(batch.count) part(s)")
            if let error = failure as? CKError,
               error.code == .partialFailure || error.code == .unknownItem
            {
                failure = nil
            }
            if let failure { throw failure }
            if let failure = recordFailure { throw failure }
            start = end
        }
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

    private static func integer(_ object: [String: Any], _ key: String) throws -> Int64 {
        guard let value = object[key] as? NSNumber else {
            throw BridgeError(code: KD.invalidArg, message: "the bridge request is missing '\(key)'")
        }
        return value.int64Value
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
