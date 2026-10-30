// `kd_result` (tech_design §3.8) and the typed error a Swift host catches.
//
// The wrapper adds no policy: it translates a result code into a throw and
// keeps the core's static message verbatim.

import CDriver
import Foundation

/// The 13 documented result codes. `rawValue` is the ABI value.
public enum KdCode: Int32, Sendable, CaseIterable {
    case ok = 0
    case invalidArgument = 1
    case bufferTooSmall = 2
    case notFound = 3
    case providerUnavailable = 4
    case authRequired = 5
    case network = 6
    case stale = 7
    case vault = 8
    case queueFull = 9
    case storage = 10
    case unsupported = 11
    case internalError = 12

    /// Stable identifier matching the C macro (`KD_E_NETWORK`, …).
    public var name: String {
        switch self {
        case .ok: return "KD_OK"
        case .invalidArgument: return "KD_E_INVALID_ARG"
        case .bufferTooSmall: return "KD_E_BUFFER_TOO_SMALL"
        case .notFound: return "KD_E_NOT_FOUND"
        case .providerUnavailable: return "KD_E_PROVIDER_UNAVAILABLE"
        case .authRequired: return "KD_E_AUTH_REQUIRED"
        case .network: return "KD_E_NETWORK"
        case .stale: return "KD_E_STALE"
        case .vault: return "KD_E_VAULT"
        case .queueFull: return "KD_E_QUEUE_FULL"
        case .storage: return "KD_E_STORAGE"
        case .unsupported: return "KD_E_UNSUPPORTED"
        case .internalError: return "KD_E_INTERNAL"
        }
    }
}

/// A typed core failure. `code` is `nil` only for a code this wrapper does not
/// know (a newer core); `rawCode` always holds the value that was returned.
public struct KylinDriverError: Error, CustomStringConvertible, Sendable {
    public let rawCode: Int32
    public let message: String
    public let operation: String?

    public var code: KdCode? { KdCode(rawValue: rawCode) }
    public var name: String { code?.name ?? "KD_UNKNOWN_\(rawCode)" }

    public init(code: KdCode, message: String, operation: String? = nil) {
        self.rawCode = code.rawValue
        self.message = message
        self.operation = operation
    }

    public init(rawCode: Int32, message: String, operation: String? = nil) {
        self.rawCode = rawCode
        self.message = message
        self.operation = operation
    }

    public var description: String {
        let where_ = operation.map { " during \($0)" } ?? ""
        return "\(name)\(where_): \(message)"
    }
}

/// The static core message for a result code.
///
/// Prefers the library this process loaded first, because a free function has no
/// client to ask. A host that talks to a specific binary should use
/// `StorageClient.errorMessage(_:)` instead, which answers from that client's own
/// library.
public func errorMessage(_ code: Int32) throws -> String {
    let table = try AbiTable.loaded ?? KdLibrary.table()
    guard let message = table.errorMessage(code) else { return "unknown error \(code)" }
    return String(cString: message)
}

/// Packed core version (`0x00MMmmpp`) of the library this process loaded first.
public func coreVersion() throws -> UInt32 {
    try (AbiTable.loaded ?? KdLibrary.table()).version()
}

/// Build a typed error from a result code, asking the core for the message.
func kdThrow(_ rawCode: Int32, operation: String) throws -> Never {
    let text = (try? errorMessage(rawCode)) ?? "unknown error \(rawCode)"
    throw KylinDriverError(rawCode: rawCode, message: text, operation: operation)
}

/// Throw unless the call succeeded.
func kdCheck(_ rawCode: Int32, _ operation: String) throws {
    if rawCode != KdCode.ok.rawValue {
        try kdThrow(rawCode, operation: operation)
    }
}

/// One status event (tech_design §3.10), decoded into Swift values.
public struct StatusEvent: Sendable, Equatable {
    public let kind: Int32
    public let providerId: String
    public let pending: UInt32
    public let total: UInt32
    public let errorCode: Int32
    public let message: String

    public var state: String { statusName(for: kind) }

    init(_ raw: kd_status_event) {
        self.kind = raw.kind
        self.providerId = kdString(raw.provider_id)
        self.pending = raw.pending
        self.total = raw.total
        self.errorCode = raw.error_code
        self.message = kdString(raw.message)
    }

    /// Exposed for tests and for hosts that map their own events.
    public init(kind: Int32, providerId: String, pending: UInt32, total: UInt32,
                errorCode: Int32, message: String) {
        self.kind = kind
        self.providerId = providerId
        self.pending = pending
        self.total = total
        self.errorCode = errorCode
        self.message = message
    }
}

/// Status kinds from tech_design §3.10.
public let statusIdle: Int32 = 0
public let statusSyncing: Int32 = 1
public let statusProgress: Int32 = 2
public let statusError: Int32 = 3
public let statusAuthRequired: Int32 = 4

/// Human-readable status kind, for logs and tests.
public func statusName(for kind: Int32) -> String {
    switch kind {
    case statusIdle: return "idle"
    case statusSyncing: return "syncing"
    case statusProgress: return "progress"
    case statusError: return "error"
    case statusAuthRequired: return "auth_required"
    default: return "unknown_\(kind)"
    }
}
