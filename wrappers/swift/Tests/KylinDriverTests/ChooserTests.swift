// Chooser wording and selection-rule tests (§4.1 / §3.12). No native library.

import XCTest
@testable import KylinDriver

// The kinds the core actually compiles in (connector/mod.rs KINDS). Kept here
// so a future kind rename fails this suite rather than silently blanking a row.
private let coreKinds = ["webdav", "google_drive", "onedrive", "huawei_drive", "icloud"]

private let rows = [
    ProviderRow(kind: "webdav", label: "nas", displayName: "WebDAV / NAS", available: true),
    ProviderRow(kind: "icloud", label: "icloud",
                displayName: "iCloud Drive (CloudKit container)", available: true),
    ProviderRow(kind: "google_drive", label: "g", displayName: "Google Drive", available: false),
]

final class ChooserTests: XCTestCase {
    func testEveryCompiledInKindHasADescriptionLine() {
        for kind in coreKinds {
            XCTAssertFalse(providerDescriptor(kind).isEmpty, "kind=\(kind)")
        }
    }

    func testICloudCopyNeverImpliesWholeDriveAccess() {
        XCTAssertTrue(providerDescriptor("icloud").contains("No access"))
        let icloud = rows[1]
        XCTAssertEqual(providerTitle(icloud), "This app's space in your iCloud")
        XCTAssertFalse(providerTitle(icloud).contains("CloudKit"))
    }

    func testNonICloudTitleKeepsTheCoreDisplayName() {
        let webdav = rows[0]
        XCTAssertEqual(providerTitle(webdav), "WebDAV / NAS")
    }

    func testContinueStaysDisabledUntilARowIsPicked() {
        var model = PickProviderModel(rows: rows, currentKind: "webdav")
        XCTAssertFalse(model.canContinue)
        XCTAssertTrue(model.select(rows[0]))
        XCTAssertTrue(model.canContinue)
        XCTAssertEqual(model.selection?.kind, "webdav")
    }

    func testAnUnavailableRowCannotBeSelected() {
        var model = PickProviderModel(rows: rows)
        XCTAssertFalse(model.select(rows[2]))
        XCTAssertFalse(model.canContinue)
        XCTAssertNil(model.selection)
    }

    func testCurrentRowIsMarked() {
        let model = PickProviderModel(rows: rows, currentKind: "icloud")
        XCTAssertTrue(model.isCurrent(rows[1]))
        XCTAssertFalse(model.isCurrent(rows[0]))
    }

    func testSelectingAnotherRowReplacesThePreviousChoice() {
        var model = PickProviderModel(rows: rows)
        model.select(rows[0])
        model.select(rows[1])
        XCTAssertEqual(model.selectedKind, "icloud")
        XCTAssertFalse(model.isSelected(rows[0]))
        XCTAssertTrue(model.isSelected(rows[1]))
    }
}
