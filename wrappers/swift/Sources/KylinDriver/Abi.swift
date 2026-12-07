// Runtime binding to `libkylindriver`.
//
// The C header is imported for its *types* only (Sources/CDriver/module.modulemap).
// Every function is resolved with `dlsym` at run time, which keeps the package
// free of linker flags (`unsafeFlags` would make it unusable as a dependency)
// and lets a host swap the prebuilt binary without relinking. This mirrors the
// Dart (`dart:ffi`) and Python (`ctypes`) wrappers.
//
// Two resolution lanes: desktop macOS `dlopen`s a dylib, while iOS has no
// downloadable image — the app links the static XCFramework slice, so the
// entry points are resolved from the process-wide symbol scope (`RTLD_DEFAULT`).

import CDriver
import Foundation

/// One table of resolved entry points. Constructed once per process.
struct AbiTable {
    typealias Result = Int32

    let clientNew: @convention(c) (UnsafePointer<kd_client_config>?, UnsafeMutablePointer<OpaquePointer?>?) -> Result
    let clientFree: @convention(c) (OpaquePointer?) -> Void

    let providerCount: @convention(c) (OpaquePointer?, UnsafeMutablePointer<UInt32>?) -> Result
    let providerInfoGet: @convention(c) (OpaquePointer?, UInt32, UnsafeMutablePointer<kd_provider_info>?) -> Result
    let providerProbe: @convention(c) (OpaquePointer?, UnsafePointer<CChar>?, UnsafeMutablePointer<kd_probe_result>?) -> Result
    let providerConnect: @convention(c) (OpaquePointer?, UnsafePointer<kd_connect_request>?, UnsafeMutablePointer<OpaquePointer?>?) -> Result
    let providerDisconnect: @convention(c) (OpaquePointer?, OpaquePointer?) -> Result
    let providerFree: @convention(c) (OpaquePointer?) -> Void

    let oauthStart: @convention(c) (OpaquePointer?, UnsafePointer<CChar>?, UnsafeMutablePointer<CChar>?, UInt32, UnsafeMutablePointer<UInt32>?) -> Result
    let oauthComplete: @convention(c) (OpaquePointer?, UnsafePointer<CChar>?) -> Result

    let put: @convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?, UnsafePointer<UInt8>?, UInt64) -> Result
    let get: @convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?, UnsafeMutablePointer<UInt8>?, UInt64, UnsafeMutablePointer<UInt64>?) -> Result
    let list: @convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?, UnsafeMutablePointer<kd_list_page>?, UnsafeMutablePointer<CChar>?, UInt32, UnsafeMutablePointer<UInt32>?) -> Result
    let delete: @convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?) -> Result
    let sync: @convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<kd_sync_options>?) -> Result

    let queueStats: @convention(c) (OpaquePointer?, UnsafeMutablePointer<UInt32>?, UnsafeMutablePointer<UInt64>?) -> Result
    let vaultEnable: @convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?) -> Result
    let vaultDisable: @convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?) -> Result
    let vaultStatus: @convention(c) (OpaquePointer?, OpaquePointer?, UnsafeMutablePointer<Bool>?) -> Result

    let statusSubscribe: @convention(c) (OpaquePointer?, kd_status_cb, UnsafeMutableRawPointer?) -> Result
    let statusUnsubscribe: @convention(c) (OpaquePointer?) -> Result
    let statusLast: @convention(c) (OpaquePointer?, UnsafeMutablePointer<kd_status_event>?) -> Result

    let errorMessage: @convention(c) (Int32) -> UnsafePointer<CChar>?
    let version: @convention(c) () -> UInt32

    /// Symbols the wrapper cannot work without. Kept as one list so a missing
    /// symbol fails once, with the symbol name, instead of on first use.
    private static let required = [
        "kd_client_new", "kd_client_free", "kd_provider_count", "kd_provider_info_get",
        "kd_provider_probe", "kd_provider_connect", "kd_provider_disconnect", "kd_provider_free",
        "kd_provider_oauth_start", "kd_provider_oauth_complete", "kd_put", "kd_get", "kd_list",
        "kd_delete", "kd_sync", "kd_queue_stats", "kd_vault_enable", "kd_vault_disable",
        "kd_vault_status", "kd_status_subscribe", "kd_status_unsubscribe", "kd_status_last",
        "kd_error_message", "kd_version",
    ]

    /// The first table this process loaded. The free helpers (`errorMessage`,
    /// `coreVersion`) have no client to ask, so they need one; everything that
    /// *does* have a client uses that client's own table instead, which is what
    /// keeps two `libraryPath` values from answering for each other.
    private static let primaryLock = NSLock()
    private static var firstLoaded: AbiTable?

    static var loaded: AbiTable? {
        primaryLock.lock()
        defer { primaryLock.unlock() }
        return firstLoaded
    }

    /// Claim the process slot if nothing has claimed it yet. Write-once, so a
    /// later `dlopen` of a second binary cannot silently retarget the free
    /// helpers while earlier callers still hold a table.
    private func claimPrimary() {
        AbiTable.primaryLock.lock()
        if AbiTable.firstLoaded == nil { AbiTable.firstLoaded = self }
        AbiTable.primaryLock.unlock()
    }

    /// `RTLD_DEFAULT` — the process-wide symbol scope. On iOS the XCFramework's
    /// static slice is linked into the app binary, so the entry points are not
    /// in a loadable image (Apple forbids loading downloaded code as a library).
    private static let processScope = UnsafeMutableRawPointer(bitPattern: -2)

    /// Desktop lane: `dlopen` the dylib the host ships or the build produced.
    static func load(path: String) throws -> AbiTable {
        guard let handle = dlopen(path, RTLD_NOW | RTLD_LOCAL) else {
            let reason = dlerror().map { String(cString: $0) } ?? "unknown dlopen failure"
            throw KylinDriverError(
                code: KdCode.providerUnavailable,
                message: "cannot load libkylindriver at \(path): \(reason)",
                operation: "dlopen"
            )
        }
        return try table(lookup: { dlsym(handle, $0) },
                         origin: "libkylindriver at \(path)")
    }

    /// iOS lane: the static XCFramework slice is already part of the process
    /// image, so every entry point resolves from the global symbol scope.
    static func loadStatic() throws -> AbiTable {
        return try table(lookup: { dlsym(AbiTable.processScope, $0) },
                         origin: "the statically linked KylinDriver XCFramework")
    }

    /// Resolve the whole table from one symbol scope. A missing symbol fails
    /// once, with its name, instead of on first use.
    private static func table(lookup: (String) -> UnsafeMutableRawPointer?,
                              origin: String) throws -> AbiTable {
        for symbol in required where lookup(symbol) == nil {
            throw KylinDriverError(
                code: KdCode.providerUnavailable,
                message: "\(origin) is missing \(symbol) — rebuild with scripts/build.py",
                operation: "dlsym"
            )
        }

        func symbol<T>(_ name: String, _ type: T.Type) -> T {
            // Every name in `required` resolved above, so the force-cast is
            // safe; a stale binary fails earlier with an actionable message.
            unsafeBitCast(lookup(name)!, to: T.self)
        }

        let resolved = AbiTable(
            clientNew: symbol("kd_client_new", (@convention(c) (UnsafePointer<kd_client_config>?, UnsafeMutablePointer<OpaquePointer?>?) -> Int32).self),
            clientFree: symbol("kd_client_free", (@convention(c) (OpaquePointer?) -> Void).self),
            providerCount: symbol("kd_provider_count", (@convention(c) (OpaquePointer?, UnsafeMutablePointer<UInt32>?) -> Int32).self),
            providerInfoGet: symbol("kd_provider_info_get", (@convention(c) (OpaquePointer?, UInt32, UnsafeMutablePointer<kd_provider_info>?) -> Int32).self),
            providerProbe: symbol("kd_provider_probe", (@convention(c) (OpaquePointer?, UnsafePointer<CChar>?, UnsafeMutablePointer<kd_probe_result>?) -> Int32).self),
            providerConnect: symbol("kd_provider_connect", (@convention(c) (OpaquePointer?, UnsafePointer<kd_connect_request>?, UnsafeMutablePointer<OpaquePointer?>?) -> Int32).self),
            providerDisconnect: symbol("kd_provider_disconnect", (@convention(c) (OpaquePointer?, OpaquePointer?) -> Int32).self),
            providerFree: symbol("kd_provider_free", (@convention(c) (OpaquePointer?) -> Void).self),
            oauthStart: symbol("kd_provider_oauth_start", (@convention(c) (OpaquePointer?, UnsafePointer<CChar>?, UnsafeMutablePointer<CChar>?, UInt32, UnsafeMutablePointer<UInt32>?) -> Int32).self),
            oauthComplete: symbol("kd_provider_oauth_complete", (@convention(c) (OpaquePointer?, UnsafePointer<CChar>?) -> Int32).self),
            put: symbol("kd_put", (@convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?, UnsafePointer<UInt8>?, UInt64) -> Int32).self),
            get: symbol("kd_get", (@convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?, UnsafeMutablePointer<UInt8>?, UInt64, UnsafeMutablePointer<UInt64>?) -> Int32).self),
            list: symbol("kd_list", (@convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?, UnsafeMutablePointer<kd_list_page>?, UnsafeMutablePointer<CChar>?, UInt32, UnsafeMutablePointer<UInt32>?) -> Int32).self),
            delete: symbol("kd_delete", (@convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?) -> Int32).self),
            sync: symbol("kd_sync", (@convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<kd_sync_options>?) -> Int32).self),
            queueStats: symbol("kd_queue_stats", (@convention(c) (OpaquePointer?, UnsafeMutablePointer<UInt32>?, UnsafeMutablePointer<UInt64>?) -> Int32).self),
            vaultEnable: symbol("kd_vault_enable", (@convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?) -> Int32).self),
            vaultDisable: symbol("kd_vault_disable", (@convention(c) (OpaquePointer?, OpaquePointer?, UnsafePointer<CChar>?) -> Int32).self),
            vaultStatus: symbol("kd_vault_status", (@convention(c) (OpaquePointer?, OpaquePointer?, UnsafeMutablePointer<Bool>?) -> Int32).self),
            statusSubscribe: symbol("kd_status_subscribe", (@convention(c) (OpaquePointer?, kd_status_cb, UnsafeMutableRawPointer?) -> Int32).self),
            statusUnsubscribe: symbol("kd_status_unsubscribe", (@convention(c) (OpaquePointer?) -> Int32).self),
            statusLast: symbol("kd_status_last", (@convention(c) (OpaquePointer?, UnsafeMutablePointer<kd_status_event>?) -> Int32).self),
            errorMessage: symbol("kd_error_message", (@convention(c) (Int32) -> UnsafePointer<CChar>?).self),
            version: symbol("kd_version", (@convention(c) () -> UInt32).self)
        )
        resolved.claimPrimary()
        return resolved
    }

    /// Library discovery from app-owned build/package paths only. An explicit
    /// path supplied by the caller is handled by `KdLibrary.table(libraryPath:)`.
    static func libraryPath() throws -> String {
        let name = "libkylindriver.dylib"
        var searched: [String] = []
        let cwd = FileManager.default.currentDirectoryPath
        for root in [cwd, rootPath()] {
            for profile in ["release", "debug"] {
                let candidate = root + "/target/\(profile)/" + name
                searched.append(candidate)
                if FileManager.default.fileExists(atPath: candidate) { return candidate }
            }
            let buildRoot = root + "/build"
            let dirs = (try? FileManager.default.contentsOfDirectory(atPath: buildRoot))?
                .sorted() ?? []
            for dir in dirs {
                for profile in ["release", "debug"] {
                    let nested = buildRoot + "/" + dir + "/" + profile + "/lib/" + name
                    searched.append(nested)
                    if FileManager.default.fileExists(atPath: nested) { return nested }
                }
                let candidate = buildRoot + "/" + dir + "/" + name
                searched.append(candidate)
                if FileManager.default.fileExists(atPath: candidate) { return candidate }
            }
        }
        // A shipped app embeds the dylib in its own Frameworks directory; dyld
        // does not search there for a bare name.
        for base in [Bundle.main.privateFrameworksURL, Bundle.main.bundleURL.appendingPathComponent("Contents/Frameworks")] {
            if let candidate = base?.appendingPathComponent(name).path {
                searched.append(candidate)
                if FileManager.default.fileExists(atPath: candidate) { return candidate }
            }
        }
        throw KylinDriverError(
            code: KdCode.providerUnavailable,
            message: "native module kylindriver-core (\(name)) was not found in the app-owned "
                + "bundle. Searched: " + searched.joined(separator: ", "),
            operation: "module-contract"
        )
    }

    /// Two levels above the package root (`wrappers/swift`), i.e. the repo root
    /// that owns `target/` and `build/`.
    private static func rootPath() -> String {
        let here = URL(fileURLWithPath: #filePath)          // …/wrappers/swift/Sources/KylinDriver/Abi.swift
        return here
            .deletingLastPathComponent()                     // KylinDriver
            .deletingLastPathComponent()                     // Sources
            .deletingLastPathComponent()                     // swift
            .deletingLastPathComponent()                     // wrappers
            .deletingLastPathComponent()                     // repo root
            .path
    }
}

enum KdLibrary {
    private static let lock = NSLock()
    private static var cached: [String: Result<AbiTable, Error>] = [:]

    /// One `dlopen` per distinct path (empty key = the shared lookup), so a host
    /// that passes an explicit library path does not disturb another one.
    static func table(libraryPath: String? = nil) throws -> AbiTable {
        #if os(iOS)
        // The static XCFramework slice is linked in; there is no path to open.
        let key = "<static>"
        #else
        let key = libraryPath ?? ""
        #endif
        lock.lock()
        if let existing = cached[key] {
            lock.unlock()
            return try existing.get()
        }
        lock.unlock()

        #if os(iOS)
        let result = Result { try AbiTable.loadStatic() }
        #else
        let result = Result { try AbiTable.load(path: key.isEmpty ? try AbiTable.libraryPath() : key) }

        #endif
        lock.lock()
        cached[key] = result
        lock.unlock()
        return try result.get()
    }
}

/// Decode one of the ABI's fixed-size `char[N]` fields.
func kdString<T>(_ value: T) -> String {
    var copy = value
    return withUnsafeBytes(of: &copy) { raw in
        guard let base = raw.baseAddress?.assumingMemoryBound(to: CChar.self) else { return "" }
        return String(cString: base)
    }
}
