// End-to-end tests against the real `libkylindriver`, driven through a local
// WebDAV stub.
//
// They skip (with a reason) when the library has not been built, so a bare
// checkout still passes. Export `KYLINDRIVER_REQUIRE_LIBRARY=1` to turn that
// skip into a failure. Nothing in this repo sets it yet — the repo gate
// (`scripts/build.py test`) does not shell out to SwiftPM, so a release job that
// cares about this suite has to run `swift test` itself with that variable.
//
// Acceptance target for TASK-402: put/get plus an iCloud connect attempt on
// this host (the host arch decides which build is loaded).

import Darwin
import Foundation
import XCTest
@testable import KylinDriver

final class IntegrationTests: XCTestCase {
    private var stub: DavStub!
    private var dataDir: URL!
    private var client: StorageClient!

    override func setUpWithError() throws {
        do {
            _ = try KdLibrary.table()
        } catch {
            let required = ProcessInfo.processInfo.environment["KYLINDRIVER_REQUIRE_LIBRARY"] == "1"
            if required {
                XCTFail("KYLINDRIVER_REQUIRE_LIBRARY=1 but libkylindriver did not load: \(error)")
                throw error
            }
            throw XCTSkip("libkylindriver is not built in this checkout: \(error)")
        }
        // Keep the throwaway WebDAV password out of the OS keychain.
        setenv("KYLINDRIVER_CRED_STORE", "memory", 1)

        stub = try DavStub()
        dataDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("KylinDriver-swift-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dataDir, withIntermediateDirectories: true)
        client = try StorageClient(StorageClient.Configuration(dataDir: dataDir.path, intervalMs: 0))
    }

    override func tearDownWithError() throws {
        try? client?.close()
        client = nil
        stub?.close()
        stub = nil
        if let dataDir { try? FileManager.default.removeItem(at: dataDir) }
        dataDir = nil
    }

    private func connectStub() throws -> Provider {
        try client.connect(kind: "webdav", label: "Test DAV", endpoint: stub.url,
                           username: "alice", password: "app-password")
    }

    /// Reads the core's own metadata table, so the removal test observes the
    /// deletion in persistent state instead of inferring it from the wrapper.
    ///
    /// A separate *process* on purpose. The core links its own SQLite
    /// (`rusqlite` with `bundled`), so reading the same WAL database from the
    /// system library inside this process would build a second, uncoordinated
    /// `-shm` mapping and can kill the core's worker with SIGBUS in
    /// `walIndexReadHdr`. WAL is meant to be shared between processes.
    private func providerRowCount() -> Int? {
        providerRowCount(in: dataDir)
    }

    private func providerRowCount(in directory: URL) -> Int? {
        let path = directory.appendingPathComponent("kylindriver/meta.db").path
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/sqlite3")
        process.arguments = ["-cmd", ".timeout 5000", path, "SELECT COUNT(*) FROM providers;"]
        let output = Pipe()
        process.standardOutput = output
        process.standardError = output
        do {
            try process.run()
        } catch {
            XCTFail("cannot run /usr/bin/sqlite3: \(error)")
            return nil
        }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        let text = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        guard process.terminationStatus == 0, let count = Int(text) else {
            XCTFail("provider count query failed (exit \(process.terminationStatus)): \(text)")
            return nil
        }
        return count
    }

    // MARK: - Five ops

    func testPutGetListAndDeleteRoundTrip() throws {
        let provider = try connectStub()

        try provider.put("notes/today.md", "# hello")
        XCTAssertEqual(try provider.getString("notes/today.md"), "# hello",
                       "put/get is local-first, so the read must not need the network")

        try provider.sync()
        waitUntil("upload") { self.stub.bytes(of: "notes/today.md") == Data("# hello".utf8) }

        let page = try provider.list("notes")
        let item = try XCTUnwrap(page.items.first { $0.path == "notes/today.md" })
        XCTAssertEqual(item.size, 7)
        XCTAssertTrue(item.local)

        try provider.delete("notes/today.md")
        waitUntil("remote delete") { self.stub.bytes(of: "notes/today.md") == nil }
        XCTAssertThrowsError(try provider.get("notes/today.md")) { error in
            XCTAssertEqual((error as? KylinDriverError)?.code, .notFound)
        }
    }

    func testUnicodePathsSurviveTheRoundTrip() throws {
        let provider = try connectStub()
        let path = "文档/笔记.txt"
        let text = "你好，KylinDriver"

        try provider.put(path, text)
        XCTAssertEqual(try provider.getString(path), text)
        try provider.sync()
        waitUntil("unicode upload") { self.stub.bytes(of: path) == Data(text.utf8) }
    }

    // MARK: - Typed errors

    func testInvalidProviderKindMapsToTypedError() {
        XCTAssertThrowsError(try client.connect(kind: "dropbox")) { error in
            let driverError = error as? KylinDriverError
            XCTAssertEqual(driverError?.code, .invalidArgument)
            XCTAssertFalse(driverError?.message.isEmpty ?? true)
        }
    }

    func testConnectWithoutAnEndpointIsRejected() {
        XCTAssertThrowsError(try client.connect(kind: "webdav", username: "alice",
                                                password: "x")) { error in
            XCTAssertEqual((error as? KylinDriverError)?.code, .invalidArgument)
        }
    }

    // MARK: - Status stream (§3.10)

    func testStatusStreamEndsInIdleAfterASyncPass() throws {
        let provider = try connectStub()

        let lock = NSLock()
        var events: [StatusEvent] = []
        var retainedAtIdle: StatusEvent?
        try client.onStatus { event in
            lock.lock()
            events.append(event)
            // Sample the hub *when* the idle event is delivered: `emit` writes
            // the retained event before it calls the sink, and a later pass
            // overwrites it long before this test thread gets to look.
            if event.kind == statusIdle, retainedAtIdle == nil {
                retainedAtIdle = try? self.client.lastStatus()
            }
            lock.unlock()
        }

        try provider.put("a.txt", "hello")
        try provider.sync()

        waitUntil("an idle event") {
            lock.lock()
            defer { lock.unlock() }
            return events.contains { $0.kind == statusIdle }
        }
        lock.lock()
        let captured = events
        let retained = retainedAtIdle
        lock.unlock()

        XCTAssertTrue(captured.contains { $0.kind == statusSyncing },
                      "a pass announces itself before it finishes")
        XCTAssertTrue(captured.contains { $0.providerId.isEmpty == false })
        XCTAssertEqual(retained?.kind, statusIdle,
                       "the hub retains the event it just delivered")
    }

    // MARK: - Chooser rows (§4.1)

    func testProvidersListsOnlyUsableConnectors() throws {
        let rows = try client.providers()
        XCTAssertFalse(rows.isEmpty)
        XCTAssertTrue(rows.contains { $0.kind == "webdav" })

        // §4.1: every listed row is offered, and every offered row really is
        // usable; a row the runtime probe rejects is not listed at all. iCloud
        // is the kind whose availability is decided at run time (the CloudKit
        // bridge plus the host's entitlement), so it is checked against its own
        // probe rather than assumed present or absent.
        for row in rows {
            XCTAssertTrue(try client.probe(kind: row.kind).available, "kind=\(row.kind)")
        }
        let icloudListed = rows.contains { $0.kind == "icloud" }
        XCTAssertEqual(icloudListed, try client.probe(kind: "icloud").available)
    }

    // MARK: - Handle lifetime

    func testClosedProviderRejectsFurtherCalls() throws {
        let provider = try connectStub()
        try provider.put("a.txt", "hello")
        try provider.close()
        try provider.close()                 // idempotent
        XCTAssertThrowsError(try provider.put("a.txt", "again")) { error in
            XCTAssertEqual((error as? KylinDriverError)?.code, .invalidArgument)
        }
        XCTAssertThrowsError(try provider.remove()) { error in
            XCTAssertEqual((error as? KylinDriverError)?.code, .invalidArgument)
        }
        // The client itself keeps working after one provider is released.
        _ = try client.providers()
    }

    func testRemovingAProviderDeletesItAndIsNotRepeatable() throws {
        let provider = try connectStub()
        XCTAssertEqual(providerRowCount(), 1, "connect() persists the provider")

        try provider.put("b.txt", "hello")
        try provider.sync()
        waitUntil("upload before removal") { self.stub.bytes(of: "b.txt") == Data("hello".utf8) }

        try provider.remove()
        XCTAssertEqual(providerRowCount(), 0,
                       "remove() must delete the configured row, not only free the handle")
        XCTAssertThrowsError(try provider.remove()) { error in
            XCTAssertEqual((error as? KylinDriverError)?.code, .invalidArgument)
        }
        try provider.close()                 // no double free

        // The client survives, and a fresh provider on the same endpoint still
        // works: a `remove()` that mutated its state before the native call
        // would have left a dangling handle behind and crashed here.
        let again = try connectStub()
        try again.put("c.txt", "world")
        try again.sync()
        waitUntil("upload after removal") { self.stub.bytes(of: "c.txt") == Data("world".utf8) }
        XCTAssertEqual(providerRowCount(), 1)
    }

    // MARK: - In-flight gates

    /// Holds one call inside the client gate while `close()` runs. That is the
    /// only way to observe the drain deterministically: with the seam, deleting
    /// `while inFlight > 0 { state.wait() }` from `StorageClient.close()` makes
    /// this test fail instead of merely "usually not crashing".
    func testClientGateKeepsTheHandleAliveUntilTheCallReturns() throws {
        let provider = try connectStub()
        let entered = DispatchSemaphore(value: 0)
        let release = DispatchSemaphore(value: 0)
        let armed = Box(true)
        client.gateHook = {
            guard armed.exchange(false) else { return }
            entered.signal()
            release.wait()
        }

        let writerError = Box<Error?>(nil)
        let writerDone = DispatchSemaphore(value: 0)
        Thread {
            do { try provider.put("gate.txt", "x") } catch { _ = writerError.exchange(error) }
            writerDone.signal()
        }.start()
        XCTAssertEqual(entered.wait(timeout: .now() + 10), .success,
                       "the writer never entered the gate")

        let closeError = Box<Error?>(nil)
        let closeDone = DispatchSemaphore(value: 0)
        Thread {
            do { try self.client.close() } catch { _ = closeError.exchange(error) }
            closeDone.signal()
        }.start()
        XCTAssertEqual(closeDone.wait(timeout: .now() + 0.3), .timedOut,
                       "close() returned while a native call was still in flight — the handle it freed was in use")

        release.signal()
        XCTAssertEqual(writerDone.wait(timeout: .now() + 10), .success)
        XCTAssertNil(writerError.current, "the in-flight call must succeed, got \(String(describing: writerError.current))")
        XCTAssertEqual(closeDone.wait(timeout: .now() + 10), .success, "close() never finished")
        XCTAssertNil(closeError.current, "close() threw \(String(describing: closeError.current))")
        XCTAssertThrowsError(try client.providers()) { error in
            XCTAssertEqual((error as? KylinDriverError)?.code, .invalidArgument)
        }
    }

    /// The same seam one level down: `Provider.perform` holds its slot, so
    /// `Provider.close()` has to wait before freeing the box the call hands to
    /// `kd_put`.
    func testProviderGateKeepsTheHandleAliveUntilTheCallReturns() throws {
        let provider = try connectStub()
        let entered = DispatchSemaphore(value: 0)
        let release = DispatchSemaphore(value: 0)
        let armed = Box(true)
        provider.gateHook = {
            guard armed.exchange(false) else { return }
            entered.signal()
            release.wait()
        }

        let writerError = Box<Error?>(nil)
        let writerDone = DispatchSemaphore(value: 0)
        Thread {
            do { try provider.put("gate2.txt", "y") } catch { _ = writerError.exchange(error) }
            writerDone.signal()
        }.start()
        XCTAssertEqual(entered.wait(timeout: .now() + 10), .success,
                       "the writer never entered the provider gate")

        let closeError = Box<Error?>(nil)
        let closeDone = DispatchSemaphore(value: 0)
        Thread {
            do { try provider.close() } catch { _ = closeError.exchange(error) }
            closeDone.signal()
        }.start()
        XCTAssertEqual(closeDone.wait(timeout: .now() + 0.3), .timedOut,
                       "Provider.close() returned while a native call was still in flight")

        release.signal()
        XCTAssertEqual(writerDone.wait(timeout: .now() + 10), .success)
        XCTAssertNil(writerError.current, "the in-flight call must succeed, got \(String(describing: writerError.current))")
        XCTAssertEqual(closeDone.wait(timeout: .now() + 10), .success, "close() never finished")
        XCTAssertNil(closeError.current, "close() threw \(String(describing: closeError.current))")
    }

    // MARK: - Status handler reentrancy

    /// The core skips the sync-worker join when it is torn down *on* that worker,
    /// so a teardown started from a status handler would leave the trampoline
    /// frame live under a freed client. The wrapper refuses instead of only
    /// documenting it.
    func testTeardownFromAStatusHandlerIsRejected() throws {
        let provider = try connectStub()
        let ran = DispatchSemaphore(value: 0)
        let seen = Box(false)
        let codes = Box<[KdCode?]>([])

        try client.onStatus { _ in
            guard seen.exchange(true) == false else { return }
            var captured: [KdCode?] = []
            do { try self.client.close(); captured.append(.ok) }
            catch let error as KylinDriverError { captured.append(error.code) }
            catch { captured.append(nil) }
            do { try provider.remove(); captured.append(.ok) }
            catch let error as KylinDriverError { captured.append(error.code) }
            catch { captured.append(nil) }
            do {
                // Safe here: this client gets its own sync worker and its own
                // data directory, so closing it on *this* worker thread is not a
                // teardown of that worker.
                let dir = self.dataDir.appendingPathComponent("worker-with-client", isDirectory: true)
                try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
                try StorageClient.withClient(StorageClient.Configuration(dataDir: dir.path)) { _ in () }
                captured.append(.ok)
            } catch let error as KylinDriverError { captured.append(error.code) }
            catch { captured.append(nil) }
            _ = codes.exchange(captured)
            ran.signal()
        }

        try provider.put("a.txt", "hello")
        try provider.sync()

        XCTAssertEqual(ran.wait(timeout: .now() + 10), .success,
                       "no status event reached the handler")
        XCTAssertEqual(codes.current, [.invalidArgument, .invalidArgument, .ok],
                       "close() and remove() refuse on the worker; withClient owns its own client and works")

        // The refusals left both objects intact and usable.
        XCTAssertNoThrow(try client.providers())
        XCTAssertNoThrow(try provider.put("b.txt", "still usable"))
        XCTAssertEqual(providerRowCount(), 1)
    }

    /// When the last reference goes away where a teardown must not run, `deinit`
    /// cannot just leak (the native client would stay subscribed with a
    /// `userData` pointing at freed memory) and must not free synchronously (the
    /// core skips the worker join on that thread). It unsubscribes at once and
    /// hands the release to another thread.
    ///
    /// The seam stands in for "the release landed on the sync worker": that the
    /// worker thread itself is recognised is covered by
    /// `testTeardownFromAStatusHandlerIsRejected`, which drives a real one.
    func testTeardownThatCannotRunSynchronouslyIsDeferred() throws {
        let dir = dataDir.appendingPathComponent("deferred", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

        var holder: StorageClient? = try StorageClient(
            StorageClient.Configuration(dataDir: dir.path, intervalMs: 0))
        let released = DispatchSemaphore(value: 0)
        holder?.teardownHook = { released.signal() }
        holder?.deinitOnWorkerHook = { true }
        let provider = try holder?.connect(kind: "webdav", label: "Drop", endpoint: stub.url,
                                           username: "alice", password: "app-password")
        try provider?.put("drop.txt", "x")
        XCTAssertEqual(providerRowCount(in: dir), 1, "the provider is configured before the drop")

        holder = nil                     // the last strong reference

        XCTAssertEqual(released.wait(timeout: .now() + 10), .success,
                       "the teardown handed to another thread never ran")
        // The wrapper is retired with its client, and nothing was left locked.
        XCTAssertThrowsError(try provider?.put("after.txt", "y")) { error in
            XCTAssertEqual((error as? KylinDriverError)?.code, .invalidArgument)
        }
        let reopened = try StorageClient(StorageClient.Configuration(dataDir: dir.path, intervalMs: 0))
        defer { try? reopened.close() }
        XCTAssertEqual(providerRowCount(in: dir), 1,
                       "the row is still there: the deferred free released the handle, it did not remove data")
        withExtendedLifetime(provider) {}    // the wrapper outlives the deferred free
    }

    // MARK: - iCloud connect

    func testICloudConnectYieldsAProviderOrATypedUnavailable() throws {
        do {
            let provider = try client.connect(kind: "icloud")
            defer { try? provider.close() }
            XCTAssertTrue(try client.providers().contains { $0.kind == "icloud" })
        } catch let error as KylinDriverError {
            // This build ships without the CloudKit bridge (built with
            // `KYLINDRIVER_CARGO_FEATURES=icloud-bridge` only in Apple release pipelines), so the
            // core must refuse with a typed code instead of crashing.
            XCTAssertEqual(error.code, .providerUnavailable, "\(error)")
            XCTAssertFalse(error.message.isEmpty)
        }
    }

    // MARK: - Version / messages

    func testVersionAndErrorMessageComeFromTheCore() throws {
        let version = try coreVersion()
        XCTAssertGreaterThan(version, 0)
        XCTAssertFalse(try errorMessage(KdCode.network.rawValue).isEmpty)
    }

    /// A host that addresses its binary explicitly must get that binary's
    /// messages, not a process-global table (or "unknown error N").
    func testClientScopedIntrospectionUsesTheLoadedLibrary() throws {
        let dir = dataDir.appendingPathComponent("explicit", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let explicit = try StorageClient(StorageClient.Configuration(
            dataDir: dir.path, intervalMs: 0, libraryPath: try AbiTable.libraryPath()))
        defer { try? explicit.close() }

        XCTAssertEqual(explicit.coreVersion(), try coreVersion())
        let message = explicit.errorMessage(KdCode.network.rawValue)
        XCTAssertFalse(message.isEmpty)
        XCTAssertFalse(message.hasPrefix("unknown error"), "got \"\(message)\"")
        XCTAssertEqual(message, try errorMessage(KdCode.network.rawValue))
    }
}

// MARK: - Helpers

/// Cross-thread slot for the race tests. `NSLock`-guarded so the test itself
/// does not add a data race to the thing it measures.
private final class Box<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var value: T

    init(_ value: T) { self.value = value }

    var current: T {
        lock.lock()
        defer { lock.unlock() }
        return value
    }

    /// Store `newValue` and return the old one, atomically.
    func exchange(_ newValue: T) -> T {
        lock.lock()
        defer { lock.unlock() }
        let old = value
        value = newValue
        return old
    }
}

private func waitUntil(_ what: String, timeout: TimeInterval = 10,
                       _ predicate: () -> Bool) {
    let deadline = Date().addingTimeInterval(timeout)
    while Date() < deadline {
        if predicate() { return }
        usleep(20_000)
    }
    XCTFail("timed out waiting for \(what)")
}
