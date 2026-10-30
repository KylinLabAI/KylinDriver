// `StorageClient` / `Provider` — the Swift twin of `wrappers/python/kylindriver`
// and `wrappers/dart`. Argument marshalling and error translation only; every
// storage, sync, conflict and crypto decision stays in the Rust core.
//
// HANDLE OWNERSHIP
//
// Both classes are used from several threads (a host may call `put` from a
// background task while the main actor closes the client, and the core calls
// back on its sync worker). A raw `kd_client`/`kd_provider` pointer therefore
// must never escape a scope in which it can be freed underneath the caller — a
// freed `Box` turns into a use-after-free in `kd_put`, not a clean error.
//
// So each object keeps an in-flight count under an `NSCondition`, every native
// call runs inside that count, and `close()`/`remove()` wait for the count to
// drain before freeing anything. The lock is *not* held across the native call
// itself: `kd_client_free` joins the sync worker, whose status trampoline takes
// this same lock, so holding it there would deadlock the join.
//
// Lock order is always client → provider (a provider call acquires the client
// slot first). No path acquires them in the opposite order, so the two gates
// cannot deadlock against each other.
//
// The gates do not cover the core's own worker thread: `kd_client_free` skips the
// join when it runs there, so no free may happen on it. `SyncWorkerThread`
// recognises that thread, `close()`/`remove()` refuse on it, and `deinit` — which
// cannot refuse — unsubscribes and hands the release to another thread.

import CDriver
import Darwin
import Foundation

/// The thread the core delivers status events on, recorded on the first event.
///
/// `kd_client_free` joins the sync worker, but `SyncEngine::shutdown` skips that
/// join when it is called *on* the worker — so a teardown started there returns
/// with the sync pass still running over freed state. Comparing
/// `pthread_self()` with the thread the first event arrived on catches that on
/// the whole worker thread, not only inside the handler: the last reference to a
/// client is often released just *after* the handler returns, still on it.
/// Foundation's `Thread.current` is not dependable on a thread the Rust worker
/// created, hence the raw `pthread` identity.
private final class SyncWorkerThread {
    private let lock = NSLock()
    private var thread: pthread_t?

    func record() {
        lock.lock()
        if thread == nil { thread = pthread_self() }
        lock.unlock()
    }

    /// True when the caller is that thread.
    var isCurrent: Bool {
        lock.lock()
        defer { lock.unlock() }
        guard let thread else { return false }
        return pthread_equal(thread, pthread_self()) != 0
    }
}

/// Native handles detached from a client that is already deinitialising, for a
/// release that has to happen on another thread. Holds no reference to the
/// client — only the ABI table and raw pointers. The status sink is already
/// unsubscribed by the time this runs, so nothing can reach the trampoline.
private struct DeferredTeardown {
    let abi: AbiTable
    let client: OpaquePointer?
    let providers: [OpaquePointer]

    func run() {
        // `kd_provider_free` needs nothing but the pointer, so providers go
        // first; `kd_client_free` then joins the sync worker, which is the whole
        // point of running this off the worker thread.
        for provider in providers { abi.providerFree(provider) }
        if let client { abi.clientFree(client) }
    }
}

/// One row of the provider chooser (§4.1). `available` reflects what this
/// binary can actually connect to, so the UI never offers a dead row.
public struct ProviderRow: Sendable, Equatable {
    public let kind: String
    public let label: String
    public let displayName: String
    public let available: Bool
}

/// Result of probing one provider kind.
public struct ProbeResult: Sendable, Equatable {
    public let available: Bool
    public let detail: String
}

/// One listing entry. Mirrors the core's `ListItem` JSON (api.rs).
public struct ListItem: Decodable, Sendable, Equatable {
    public let path: String
    public let size: Int64
    public let state: String
    public let marker: String?
    public let local: Bool
}

/// One page of a listing. `next` is an opaque cursor owned by the core.
public struct ListPage: Decodable, Sendable, Equatable {
    public let items: [ListItem]
    public let next: String?
}

/// One local-first storage client. Close it (or use `withClient`) to release
/// the native handle; closing also joins the sync worker.
public final class StorageClient {
    public struct Configuration {
        public var dataDir: String
        public var intervalMs: UInt64
        public var onReconnect: Bool
        public var meteredOK: Bool
        public var logLevel: Int32
        /// Explicit path to `libkylindriver`. Leave `nil` to use the shared
        /// lookup (see `AbiTable.libraryPath`) — a shipped app that bundles the
        /// dylib in its frameworks directory should pass the path here, because
        /// `dlopen` does not search an app bundle for a bare library name.
        public var libraryPath: String?

        public init(dataDir: String, intervalMs: UInt64 = 60_000,
                    onReconnect: Bool = true, meteredOK: Bool = true, logLevel: Int32 = 2,
                    libraryPath: String? = nil) {
            self.dataDir = dataDir
            self.intervalMs = intervalMs
            self.onReconnect = onReconnect
            self.meteredOK = meteredOK
            self.logLevel = logLevel
            self.libraryPath = libraryPath
        }
    }

    let abi: AbiTable
    /// Guards `handle`, `closing`, `inFlight`, `liveProviders`, `statusHandler`.
    private let state = NSCondition()
    /// The thread the core delivers status events on (see `SyncWorkerThread`).
    private let worker = SyncWorkerThread()
    private var handle: OpaquePointer?
    private var liveProviders: [ObjectIdentifier: Provider] = [:]
    private var statusHandler: ((StatusEvent) -> Void)?
    private var closing = false
    private var closed = false
    private var inFlight = 0
    /// First failure of the winning `close()`, rethrown to concurrent callers so
    /// a second closer cannot report success while the first one failed.
    private var closeError: Error?
    /// Test seam: called once a call has entered the gate and its slot is
    /// counted, so a test can hold a call inside the gate while `close()` runs.
    /// Internal and unused in production.
    var gateHook: (() -> Void)?
    /// Test seam: called by the teardown that `deinit` hands to another thread,
    /// which is otherwise not observable. Internal and unused in production.
    var teardownHook: (() -> Void)?
    /// Test seam: overrides the "is this the sync worker?" decision in `deinit`,
    /// so the deferred-teardown path can be exercised without depending on where
    /// ARC happens to release the last reference. Internal and unused in
    /// production.
    var deinitOnWorkerHook: (() -> Bool)?

    public init(_ configuration: Configuration) throws {
        self.abi = try KdLibrary.table(libraryPath: configuration.libraryPath)

        var clientHandle: OpaquePointer?
        var config = kd_client_config()
        config.interval_ms = configuration.intervalMs
        config.on_reconnect = configuration.onReconnect
        config.metered_ok = configuration.meteredOK
        config.log_level = configuration.logLevel
        // Credentials live in the OS secure store; the ABI's key-value hooks
        // are the wasm metadata backend and stay unused on native targets.
        config.logger = nil
        config.kv_user = nil
        config.kv_get = nil
        config.kv_set = nil
        config.kv_del = nil
        config.kv_list = nil

        let code = configuration.dataDir.withCString { dataDir in
            config.data_dir = dataDir
            return abi.clientNew(&config, &clientHandle)
        }
        try kdCheck(code, "client_new")
        guard let clientHandle else {
            throw KylinDriverError(code: .internalError, message: "core returned no client handle", operation: "client_new")
        }
        self.handle = clientHandle
    }

    /// Convenience for `dataDir` plus defaults.
    public convenience init(dataDir: String) throws {
        try self.init(Configuration(dataDir: dataDir))
    }

    deinit {
        guard !(deinitOnWorkerHook?() ?? worker.isCurrent) else {
            // The last reference went away on the sync worker itself, where a
            // synchronous `kd_client_free` would skip the join and return into
            // a sync pass that is still using the freed client. Hand the release
            // to another thread instead: there the join blocks until the pass is
            // over, and nothing leaks.
            let teardown = abandon()
            let hook = teardownHook
            DispatchQueue.global().async {
                teardown.run()
                hook?()
            }
            return
        }
        try? close()
    }

    /// Detach every native handle without releasing it (see `deinit`).
    ///
    /// The status sink is unsubscribed here rather than in the deferred step:
    /// the hub clones its sink and drops that lock before calling out, so this is
    /// safe on the worker, and it guarantees no further event can reach the
    /// trampoline — whose `userData` still points at this object — before the
    /// client is finally freed.
    private func abandon() -> DeferredTeardown {
        state.lock()
        closing = true
        closed = true
        let live = Array(liveProviders.values)
        liveProviders.removeAll()
        statusHandler = nil
        let clientHandle = handle
        handle = nil
        state.broadcast()
        state.unlock()

        if let clientHandle { _ = abi.statusUnsubscribe(clientHandle) }
        let providers = live.compactMap { $0.takeHandleForTeardown() }
        return DeferredTeardown(abi: abi, client: clientHandle, providers: providers)
    }

    /// Refuses a teardown that would run inside the sync pass.
    func checkNotOnSyncWorker(_ operation: String) throws {
        guard worker.isCurrent else { return }
        throw KylinDriverError(
            code: .invalidArgument,
            message: "close()/remove() must not run on the status worker thread; hop to the main actor first",
            operation: operation
        )
    }

    // MARK: - Lifecycle

    /// Release the native handle. Providers are closed first; the first failure
    /// is rethrown after everything else has been released.
    ///
    /// Never call this (or `Provider.remove()`) from the sync worker thread:
    /// the core skips the worker join when it is called *on* that worker, so the
    /// sync pass would continue over a freed client. Hop to the main actor
    /// first, which is what `StorageStatusController` does.
    public func close() throws {
        try checkNotOnSyncWorker("client_free")
        state.lock()
        if closing {
            // A concurrent close is already draining and joining the worker.
            // Wait for it: returning early would hand the caller a "closed"
            // client whose sync worker is still writing.
            while !closed { state.wait() }
            let error = closeError
            state.unlock()
            if let error { throw error }
            return
        }
        closing = true
        // Let every native call that already started finish first.
        while inFlight > 0 { state.wait() }
        let live = Array(liveProviders.values)
        liveProviders.removeAll()
        statusHandler = nil
        let clientHandle = handle
        handle = nil
        state.unlock()

        defer {
            state.lock()
            closed = true
            state.broadcast()
            state.unlock()
        }

        var firstError: Error?
        for provider in live {
            do { try provider.close() } catch { firstError = firstError ?? error }
        }
        if let clientHandle {
            _ = abi.statusUnsubscribe(clientHandle)
            // Joins the sync worker, so no native call can still be inside the
            // status trampoline when this returns.
            abi.clientFree(clientHandle)
        }
        if let firstError {
            state.lock()
            closeError = firstError
            state.unlock()
            throw firstError
        }
    }

    /// Runs `body` with a client handle that cannot be freed underneath it.
    ///
    /// Internal on purpose: it is the only supported way to reach the ABI from
    /// this module (see HANDLE OWNERSHIP above).
    func withClientHandle<T>(_ operation: String,
                             _ body: (StorageClient, OpaquePointer) throws -> T) throws -> T {
        state.lock()
        guard !closing, let handle else {
            state.unlock()
            throw KylinDriverError(code: .invalidArgument, message: "client is closed",
                                   operation: operation)
        }
        inFlight += 1
        let hook = gateHook
        state.unlock()
        hook?()

        defer {
            state.lock()
            inFlight -= 1
            if inFlight == 0 { state.broadcast() }
            state.unlock()
        }
        return try body(self, handle)
    }

    // MARK: - Core introspection

    /// The core's static message for a result code, read from the library *this*
    /// client loaded. The free `errorMessage(_:)` function can only answer for
    /// the first library the process opened.
    public func errorMessage(_ code: Int32) -> String {
        guard let message = abi.errorMessage(code) else { return "unknown error \(code)" }
        return String(cString: message)
    }

    /// Packed core version of the library this client loaded.
    public func coreVersion() -> UInt32 { abi.version() }

    // MARK: - Provider chooser

    /// The rows to render, filtered like the Dart chooser: a connector outside
    /// this build is not offered at all (§4.1).
    public func providers() throws -> [ProviderRow] {
        try withClientHandle("provider_count") { client, clientHandle in
            var rows: [ProviderRow] = []
            var count: UInt32 = 0
            try kdCheck(client.abi.providerCount(clientHandle, &count), "provider_count")
            for index in 0..<count {
                var info = kd_provider_info()
                try kdCheck(client.abi.providerInfoGet(clientHandle, index, &info), "provider_info")
                let row = ProviderRow(
                    kind: kdString(info.kind),
                    label: kdString(info.label),
                    displayName: kdString(info.display_name),
                    available: info.available
                )
                if row.available { rows.append(row) }
            }
            return rows
        }
    }

    public func probe(kind: String) throws -> ProbeResult {
        try withClientHandle("provider_probe") { client, clientHandle in
            var result = kd_probe_result()
            let code = kind.withCString { client.abi.providerProbe(clientHandle, $0, &result) }
            try kdCheck(code, "provider_probe")
            return ProbeResult(available: result.available, detail: kdString(result.detail))
        }
    }

    // MARK: - Connect

    public func connect(kind: String, label: String? = nil, endpoint: String? = nil,
                        username: String? = nil, password: String? = nil) throws -> Provider {
        // The wrapper is registered inside the gated body on purpose: if it were
        // registered after the slot was released, a concurrent `close()` could
        // drain an empty table, free the client, and then watch a new provider
        // appear inside a closed client.
        try withClientHandle("provider_connect") { client, clientHandle in
            var out: OpaquePointer?
            let code: Int32 = kind.withCString { kindPtr in
                withOptionalCString(label) { labelPtr in
                    withOptionalCString(endpoint) { endpointPtr in
                        withOptionalCString(username) { usernamePtr in
                            withOptionalCString(password) { passwordPtr in
                                var request = kd_connect_request()
                                request.kind = kindPtr
                                request.label = labelPtr
                                request.endpoint = endpointPtr
                                request.username = usernamePtr
                                request.password = passwordPtr
                                return client.abi.providerConnect(clientHandle, &request, &out)
                            }
                        }
                    }
                }
            }
            try kdCheck(code, "provider_connect")
            guard let out else {
                throw KylinDriverError(code: .internalError, message: "core returned no provider handle",
                                       operation: "provider_connect")
            }

            let provider = Provider(client: client, handle: out)
            client.state.lock()
            client.liveProviders[ObjectIdentifier(provider)] = provider
            client.state.unlock()
            return provider
        }
    }

    /// PKCE authorize URL for an OAuth provider (`google_drive`, `onedrive`,
    /// `huawei_drive`). The host opens it in the system browser.
    public func oauthStart(kind: String) throws -> String {
        try withClientHandle("oauth_start") { client, clientHandle in
            var needed: UInt32 = 0
            let probeCode = kind.withCString {
                client.abi.oauthStart(clientHandle, $0, nil, 0, &needed)
            }
            if probeCode != KdCode.bufferTooSmall.rawValue {
                try kdCheck(probeCode, "oauth_start")
            }
            var buffer = [CChar](repeating: 0, count: max(1, Int(needed)))
            let code = kind.withCString {
                client.abi.oauthStart(clientHandle, $0, &buffer, UInt32(buffer.count), &needed)
            }
            try kdCheck(code, "oauth_start")
            return String(bytes: buffer.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, encoding: .utf8) ?? ""
        }
    }

    public func oauthComplete(redirectURL: String) throws {
        try withClientHandle("oauth_complete") { client, clientHandle in
            let code = redirectURL.withCString { client.abi.oauthComplete(clientHandle, $0) }
            try kdCheck(code, "oauth_complete")
        }
    }

    // MARK: - Queue / status

    /// Pending queue depth and, when non-zero, the oldest queued item's
    /// timestamp (absolute epoch milliseconds, not a duration).
    public func queueStats() throws -> (pending: UInt32, oldestTimestampMs: UInt64?) {
        try withClientHandle("queue_stats") { client, clientHandle in
            var pending: UInt32 = 0
            var oldest: UInt64 = 0
            try kdCheck(client.abi.queueStats(clientHandle, &pending, &oldest), "queue_stats")
            return (pending, pending == 0 ? nil : oldest)
        }
    }

    /// Subscribe to status events. The handler runs on the core's sync worker
    /// thread. Do not call `close()`/`remove()` from it (see `close`).
    public func onStatus(_ handler: @escaping (StatusEvent) -> Void) throws {
        try withClientHandle("status_subscribe") { client, clientHandle in
            client.state.lock()
            client.statusHandler = handler
            client.state.unlock()

            let userData = Unmanaged.passUnretained(client).toOpaque()
            let code = client.abi.statusSubscribe(clientHandle, kdStatusTrampoline, userData)
            if code != KdCode.ok.rawValue {
                client.state.lock()
                client.statusHandler = nil
                client.state.unlock()
            }
            try kdCheck(code, "status_subscribe")
        }
    }

    /// Stop delivering events. The trampoline stays valid until `close()`:
    /// unsubscribing can return while an emit is still in flight.
    public func offStatus() throws {
        try withClientHandle("status_unsubscribe") { client, clientHandle in
            client.state.lock()
            let hadHandler = client.statusHandler != nil
            client.statusHandler = nil
            client.state.unlock()
            if hadHandler {
                try kdCheck(client.abi.statusUnsubscribe(clientHandle), "status_unsubscribe")
            }
        }
    }

    /// The hub's retained event, or `nil` before any event has fired (or after
    /// the client is closed). Lets a status card that appears *after* a failure
    /// render the real state.
    public func lastStatus() throws -> StatusEvent? {
        do {
            return try withClientHandle("status_last") { client, clientHandle in
                var raw = kd_status_event()
                let code = client.abi.statusLast(clientHandle, &raw)
                if code == KdCode.notFound.rawValue { return nil }
                try kdCheck(code, "status_last")
                return StatusEvent(raw)
            }
        } catch let error as KylinDriverError where error.code == .invalidArgument {
            return nil
        }
    }

    /// Called from the C trampoline on the sync worker thread.
    nonisolated func deliver(_ raw: kd_status_event) {
        let event = StatusEvent(raw)   // copy while the pointer is still valid
        state.lock()
        let handler = statusHandler
        state.unlock()
        // Mark the worker thread; it is the one a teardown has to avoid.
        worker.record()
        guard let handler else { return }
        handler(event)
    }

    func forget(_ provider: Provider) {
        state.lock()
        liveProviders.removeValue(forKey: ObjectIdentifier(provider))
        state.unlock()
    }
}

/// One connected provider. `close()` releases the handle; `remove()` also
/// deletes its configuration and stored credentials.
public final class Provider {
    private weak var client: StorageClient?
    /// Captured at init so the native box can be released even when the client
    /// has already been deallocated (a weak reference is nil by then, and
    /// `kd_provider_free` needs nothing but the pointer).
    private let abi: AbiTable
    /// Guards `handle`, `closing`, `inFlight`.
    private let state = NSCondition()
    private var handle: OpaquePointer?
    private var closing = false
    private var inFlight = 0
    /// Test seam, mirroring `StorageClient.gateHook`: called once a call has
    /// taken its provider slot. Internal and unused in production.
    var gateHook: (() -> Void)?

    init(client: StorageClient, handle: OpaquePointer) {
        self.client = client
        self.abi = client.abi
        self.handle = handle
    }

    deinit {
        try? close()
    }

    /// Release the handle without touching the stored configuration.
    public func close() throws {
        state.lock()
        if closing || handle == nil {
            state.unlock()
            return
        }
        closing = true
        while inFlight > 0 { state.wait() }
        let current = handle
        handle = nil
        state.unlock()

        if let current { abi.providerFree(current) }
        // Drop the wrapper too, so a connect/close loop does not grow the
        // client's table for its whole lifetime.
        client?.forget(self)
    }

    /// Delete the provider configuration and its credentials.
    ///
    /// Refuses on the sync worker thread, for the same reason `close()` does:
    /// the core has to unregister the connector the running pass is using.
    public func remove() throws {
        guard let client else {
            throw KylinDriverError(code: .invalidArgument, message: "client is gone",
                                   operation: "provider_disconnect")
        }
        try client.checkNotOnSyncWorker("provider_disconnect")
        // The client slot is taken first so the client handle stays valid, and
        // both gates are open before anything is mutated. Note that `remove()`
        // retires this wrapper on *both* paths: `kd_provider_disconnect` frees
        // the native handle even when the removal fails, and the core deletes
        // the credentials before it deletes the row, so a failure can already
        // have dropped them. The object is therefore never reusable afterwards.
        try client.withClientHandle("provider_disconnect") { client, clientHandle in
            state.lock()
            if closing || handle == nil {
                state.unlock()
                throw KylinDriverError(code: .invalidArgument, message: "provider is closed",
                                       operation: "provider_disconnect")
            }
            closing = true
            while inFlight > 0 { state.wait() }
            let current = handle
            handle = nil
            state.unlock()

            client.forget(self)
            // `kd_provider_disconnect` frees the native handle on success *and*
            // on failure, so the pointer is dropped before the result is
            // checked — otherwise a throw would leave a dangling handle.
            try kdCheck(client.abi.providerDisconnect(clientHandle, current), "provider_disconnect")
        }
    }

    /// Detach the native handle without releasing it, for a teardown that has to
    /// happen on another thread (see `StorageClient.deinit`).
    func takeHandleForTeardown() -> OpaquePointer? {
        state.lock()
        closing = true
        let current = handle
        handle = nil
        state.unlock()
        return current
    }

    /// Runs `body` with handles that cannot be freed underneath it (see the
    /// ownership note at the top of this file). Client slot first, then provider.
    private func perform<T>(_ operation: String,
                            _ body: (AbiTable, OpaquePointer, OpaquePointer) throws -> T) throws -> T {
        guard let client else {
            throw KylinDriverError(code: .invalidArgument, message: "client is gone", operation: operation)
        }
        return try client.withClientHandle(operation) { client, clientHandle in
            state.lock()
            guard !closing, let handle else {
                state.unlock()
                throw KylinDriverError(code: .invalidArgument, message: "provider is closed",
                                       operation: operation)
            }
            inFlight += 1
            let hook = gateHook
            state.unlock()
            hook?()
            defer {
                state.lock()
                inFlight -= 1
                if inFlight == 0 { state.broadcast() }
                state.unlock()
            }
            return try body(client.abi, clientHandle, handle)
        }
    }

    // MARK: - Five ops

    /// Write bytes locally; the sync worker uploads them.
    public func put(_ path: String, _ data: Data) throws {
        try perform("put") { abi, clientHandle, handle in
            let code: Int32 = data.withUnsafeBytes { raw in
                let base = raw.bindMemory(to: UInt8.self).baseAddress
                return path.withCString { abi.put(clientHandle, handle, $0, base, UInt64(raw.count)) }
            }
            try kdCheck(code, "put")
        }
    }

    public func put(_ path: String, _ text: String) throws {
        try put(path, Data(text.utf8))
    }

    /// Read bytes locally, downloading from the provider on a cache miss.
    public func get(_ path: String) throws -> Data {
        try perform("get") { abi, clientHandle, handle in
            var needed: UInt64 = 0
            let probeCode: Int32 = path.withCString {
                abi.get(clientHandle, handle, $0, nil, 0, &needed)
            }
            if probeCode != KdCode.bufferTooSmall.rawValue {
                try kdCheck(probeCode, "get")
            }
            // The core rejects a null buffer even for a zero-byte file, so the
            // allocation is never empty.
            var buffer = [UInt8](repeating: 0, count: max(1, Int(needed)))
            let code: Int32 = buffer.withUnsafeMutableBufferPointer { out in
                path.withCString {
                    abi.get(clientHandle, handle, $0, out.baseAddress, UInt64(out.count), &needed)
                }
            }
            try kdCheck(code, "get")
            return Data(buffer.prefix(Int(needed)))
        }
    }

    /// Read text with UTF-8 decoding (replacement characters on invalid bytes).
    public func getString(_ path: String) throws -> String {
        String(decoding: try get(path), as: UTF8.self)
    }

    public func list(_ prefix: String = "") throws -> ListPage {
        try perform("list") { abi, clientHandle, handle in
            var page = kd_list_page()
            var needed: UInt32 = 0
            let probeCode: Int32 = prefix.withCString {
                abi.list(clientHandle, handle, $0, &page, nil, 0, &needed)
            }
            if probeCode != KdCode.bufferTooSmall.rawValue {
                try kdCheck(probeCode, "list")
            }
            var buffer = [CChar](repeating: 0, count: max(1, Int(needed)))
            let code: Int32 = buffer.withUnsafeMutableBufferPointer { out in
                prefix.withCString {
                    abi.list(clientHandle, handle, $0, &page, out.baseAddress, UInt32(out.count), &needed)
                }
            }
            try kdCheck(code, "list")
            let json = Data(buffer.prefix(Int(needed)).map { UInt8(bitPattern: $0) })
            return try JSONDecoder().decode(ListPage.self, from: json)
        }
    }

    public func delete(_ path: String) throws {
        try perform("delete") { abi, clientHandle, handle in
            try kdCheck(path.withCString { abi.delete(clientHandle, handle, $0) }, "delete")
        }
    }

    /// Request a sync pass now (the schedule also runs on its own timer).
    public func sync(restoreProbe: Bool = false) throws {
        try perform("sync") { abi, clientHandle, handle in
            var options = kd_sync_options()
            options.restore_probe = restoreProbe
            try kdCheck(abi.sync(clientHandle, handle, &options), "sync")
        }
    }

    // MARK: - Vault

    public func vaultEnable(passphrase: String) throws {
        try perform("vault_enable") { abi, clientHandle, handle in
            let code = passphrase.withCString { abi.vaultEnable(clientHandle, handle, $0) }
            try kdCheck(code, "vault_enable")
        }
    }

    public func vaultDisable(passphrase: String) throws {
        try perform("vault_disable") { abi, clientHandle, handle in
            let code = passphrase.withCString { abi.vaultDisable(clientHandle, handle, $0) }
            try kdCheck(code, "vault_disable")
        }
    }

    public func vaultStatus() throws -> Bool {
        try perform("vault_status") { abi, clientHandle, handle in
            var enabled = false
            try kdCheck(abi.vaultStatus(clientHandle, handle, &enabled), "vault_status")
            return enabled
        }
    }
}

// MARK: - C interop helpers

/// The status trampoline. It must never unwind into the C ABI, so it only
/// copies the event and forwards it.
private let kdStatusTrampoline: kd_status_cb = { userData, eventPtr in
    guard let userData, let eventPtr else { return }
    // Hold the client for the whole callback. A host that releases its last
    // reference inside the handler would otherwise deallocate the object while
    // this frame is still using it, and would leave the native client freed from
    // the worker thread. Released here, the object deinitialises on the worker
    // thread, which `deinit` handles by deferring the free.
    let unmanaged = Unmanaged<StorageClient>.fromOpaque(userData)
    let held = unmanaged.retain()
    defer { held.release() }
    held.takeUnretainedValue().deliver(eventPtr.pointee)
}

/// Run `body` with a C string for an optional Swift string (nil stays nil so
/// the core sees "not provided" rather than an empty value).
func withOptionalCString<T>(_ value: String?, _ body: (UnsafePointer<CChar>?) -> T) -> T {
    guard let value else { return body(nil) }
    return value.withCString { body($0) }
}

// MARK: - Scoped helpers

extension StorageClient {
    /// `withClient { client in … }` — closes the client even when `body` throws.
    ///
    /// Safe on any thread, including another client's status handler: the client
    /// this creates has its own sync worker, so closing it here is never a
    /// teardown *of* that worker.
    public static func withClient<T>(_ configuration: Configuration,
                                     _ body: (StorageClient) throws -> T) throws -> T {
        let client = try StorageClient(configuration)
        defer { try? client.close() }
        return try body(client)
    }
}
