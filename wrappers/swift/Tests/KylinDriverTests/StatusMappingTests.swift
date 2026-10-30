// Pure-logic tests for the §3.10 → §4.6 mapping and the card copy. They need
// no native library, so they run on every checkout.

import XCTest
@testable import KylinDriver

private func event(_ kind: Int32, pending: UInt32 = 0, total: UInt32 = 10,
                   code: Int32 = 0, message: String = "") -> StatusEvent {
    StatusEvent(kind: kind, providerId: "p1", pending: pending, total: total,
                errorCode: code, message: message)
}

@MainActor
final class StatusMappingTests: XCTestCase {
    func testIdleBecomesCaughtUpAndRecordsLastSync() {
        let controller = StorageStatusController()
        controller.applyEvent(event(statusIdle))
        XCTAssertEqual(controller.snapshot.status, .idle)
        XCTAssertNotNil(controller.snapshot.lastSyncTime)
    }

    func testSyncingAndProgressBothFoldIntoPendingCount() {
        let controller = StorageStatusController()
        controller.applyEvent(event(statusSyncing, pending: 4))
        XCTAssertEqual(controller.snapshot.status, .syncing)
        XCTAssertEqual(controller.snapshot.pending, 4)
        controller.applyEvent(event(statusProgress, pending: 2))
        XCTAssertEqual(controller.snapshot.status, .syncing)
        XCTAssertEqual(controller.snapshot.pending, 2)
    }

    func testErrorKeepsCoreTextOutOfTheSubtitle() {
        let controller = StorageStatusController()
        controller.applyEvent(event(statusError, code: KdCode.network.rawValue,
                                    message: "http: connection refused"))
        XCTAssertEqual(controller.snapshot.status, .problem)
        XCTAssertEqual(controller.snapshot.detail, "Couldn't reach the drive.")
        XCTAssertEqual(controller.snapshot.diagnostic, "http: connection refused")
    }

    func testErrorCodesMapToPlainWording() {
        func detail(_ code: Int32, kind: Int32 = statusError) -> String {
            let controller = StorageStatusController()
            controller.applyEvent(event(kind, code: code, message: "technical text"))
            return controller.snapshot.detail ?? ""
        }
        XCTAssertEqual(detail(KdCode.network.rawValue), "Couldn't reach the drive.")
        XCTAssertEqual(detail(KdCode.storage.rawValue), "Couldn't save on this device.")
        XCTAssertEqual(detail(KdCode.vault.rawValue), "Your privacy passphrase is needed.")
        XCTAssertEqual(detail(KdCode.queueFull.rawValue), "This device is busy. We'll retry shortly.")
        XCTAssertEqual(detail(KdCode.internalError.rawValue), "Something went wrong. We'll try again.")
    }

    func testAuthCodeIsASignInProblemEvenWhenTheKindIsError() {
        let controller = StorageStatusController()
        controller.applyEvent(event(statusError, code: KdCode.authRequired.rawValue))
        XCTAssertEqual(controller.snapshot.status, .signInNeeded,
                       "the queue flush reports an expired token as kind=error")
        XCTAssertEqual(controller.snapshot.detail, "Please sign in again.")
    }

    func testAuthRequiredKindBecomesSignInNeeded() {
        let controller = StorageStatusController()
        controller.applyEvent(event(statusAuthRequired))
        XCTAssertEqual(controller.snapshot.status, .signInNeeded)
    }

    func testReturningToIdleClearsStaleErrorDetail() {
        let controller = StorageStatusController()
        controller.applyEvent(event(statusError, code: KdCode.network.rawValue, message: "boom"))
        controller.applyEvent(event(statusIdle))
        XCTAssertEqual(controller.snapshot.status, .idle)
        XCTAssertNil(controller.snapshot.detail)
        XCTAssertNil(controller.snapshot.diagnostic)
    }

    func testFailingRetryRevertsToProblemInsteadOfWedgingOnSyncing() async {
        let controller = StorageStatusController(onRetry: { throw KylinDriverError(code: .network, message: "offline") })
        controller.applyEvent(event(statusError, code: KdCode.network.rawValue, message: "boom"))
        await controller.retry()
        XCTAssertEqual(controller.snapshot.status, .problem)
        XCTAssertEqual(controller.snapshot.detail, "Couldn't reach the drive.")
        XCTAssertEqual(controller.snapshot.diagnostic, "offline")
    }

    func testRetryClearsTheStaleErrorWhileTheNewPassRuns() async {
        var release: CheckedContinuation<Void, Never>?
        let controller = StorageStatusController(onRetry: {
            await withCheckedContinuation { release = $0 }
        })
        controller.applyEvent(event(statusError, code: KdCode.network.rawValue, message: "boom"))

        let pending = Task { await controller.retry() }
        // Give the retry a moment to publish its "syncing" snapshot.
        while release == nil { await Task.yield() }
        XCTAssertEqual(controller.snapshot.status, .syncing)
        XCTAssertNil(controller.snapshot.detail, "old error text must not survive")
        XCTAssertNil(controller.snapshot.diagnostic)

        release?.resume()
        await pending.value
    }

    func testRetainedEventSeedsACardThatAppearsAfterTheFailure() {
        let controller = StorageStatusController()
        controller.applyRetained(event(statusError, code: KdCode.network.rawValue, message: "boom"))
        XCTAssertEqual(controller.snapshot.status, .problem)

        // An idle retained event must not overwrite the default state.
        let fresh = StorageStatusController()
        fresh.applyRetained(event(statusIdle))
        XCTAssertEqual(fresh.snapshot.status, .idle)
        XCTAssertNil(fresh.snapshot.lastSyncTime)
    }

    func testRetainedNilIsIgnored() {
        let controller = StorageStatusController()
        controller.applyRetained(nil)
        XCTAssertEqual(controller.snapshot.status, .idle)
    }

    // MARK: - Card copy (§4.6)

    func testCardHeadlinesCoverTheFourStates() {
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .idle)).headline, "All caught up")
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .syncing)).headline, "Syncing…")
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .problem)).headline, "Problem syncing")
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .signInNeeded)).headline, "Sign-in needed")
    }

    func testSyncingCopyNeverSaysZeroItems() {
        // A pass announces itself before it knows the count.
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .syncing)).subtitle,
                       "Checking for changes…")
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .syncing, pending: 1)).subtitle,
                       "1 item waiting")
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .syncing, pending: 4)).subtitle,
                       "4 items waiting")
    }

    func testIdleSubtitleNamesTheTarget() {
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .idle)).subtitle, "Saved")
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .idle, targetName: "Google Drive")).subtitle,
                       "Saved to Google Drive")
    }

    func testProblemSubtitleFallsBackToPlainWording() {
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .problem)).subtitle,
                       "Couldn't reach the drive.")
        XCTAssertEqual(StatusCardText.make(StorageSnapshot(status: .problem, detail: "Please sign in again.")).subtitle,
                       "Please sign in again.")
    }

    func testFormatSyncTimeIsHourMinuteSecond() {
        var components = DateComponents()
        components.year = 2026
        components.month = 10
        components.day = 30
        components.hour = 9
        components.minute = 5
        components.second = 7
        let date = Calendar(identifier: .gregorian).date(from: components)!
        XCTAssertEqual(formatSyncTime(date), "09:05:07")
    }
}
