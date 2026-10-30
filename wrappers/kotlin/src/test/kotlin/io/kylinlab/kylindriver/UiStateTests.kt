package io.kylinlab.kylindriver

import java.util.Calendar
import java.util.GregorianCalendar

/**
 * Pure state and copy tests for the two UI components (ui_design §4.1, §4.6).
 *
 * They need no native library: the mapping and the wording are functions over
 * the §3.10 wire values, so every card state and chooser rule is verifiable in a
 * bare checkout — which is also how a host without a UI test harness checks the
 * copy before shipping it.
 */
internal object UiStateTests {
    private fun event(
        rawKind: Int,
        pending: Int = 0,
        code: Int = 0,
        message: String = "",
        provider: String = "p1",
    ): StatusEvent = StatusEvent(
        kind = StatusKind.from(rawKind),
        rawKind = rawKind,
        providerId = provider,
        pending = pending,
        total = pending,
        errorCode = code,
        message = message,
    )

    private fun row(kind: String, available: Boolean = true, display: String = kind) =
        ProviderRow(kind = kind, label = kind, displayName = display, available = available)

    fun define() {
        Tests.test("idle event reads caught up with the target name") {
            val controller = StorageStatusController(StorageSnapshot(targetName = "Home NAS"))
            controller.applyEvent(event(StatusKind.IDLE.raw))
            val text = StatusCardText.make(controller.snapshot)
            assertEquals("All caught up", text.headline)
            assertEquals("Saved to Home NAS", text.subtitle)
            assertEquals("✓", text.glyph)
            assertTrue(controller.snapshot.lastSyncTimeMs != null, "idle stamps the last sync")
        }

        Tests.test("idle without a target still says saved") {
            val controller = StorageStatusController()
            controller.applyEvent(event(StatusKind.IDLE.raw))
            assertEquals("Saved", StatusCardText.make(controller.snapshot).subtitle)
        }

        Tests.test("a zero pending count never reads as zero items waiting") {
            val controller = StorageStatusController()
            controller.applyEvent(event(StatusKind.SYNCING.raw, pending = 0))
            assertEquals("Checking for changes…", StatusCardText.make(controller.snapshot).subtitle)
        }

        Tests.test("the pending count is singular and plural as §4.6 shows it") {
            val controller = StorageStatusController()
            controller.applyEvent(event(StatusKind.SYNCING.raw, pending = 1))
            assertEquals("1 item waiting", StatusCardText.make(controller.snapshot).subtitle)
            controller.applyEvent(event(StatusKind.SYNCING.raw, pending = 4))
            assertEquals("4 items waiting", StatusCardText.make(controller.snapshot).subtitle)
            assertEquals("⇄", StatusCardText.make(controller.snapshot).glyph)
        }

        Tests.test("progress folds into syncing") {
            val controller = StorageStatusController()
            controller.applyEvent(event(StatusKind.PROGRESS.raw, pending = 2))
            assertEquals(StorageUiStatus.SYNCING, controller.snapshot.status)
        }

        Tests.test("an error keeps plain wording in the card and the core text in the detail") {
            val controller = StorageStatusController()
            controller.applyEvent(
                event(StatusKind.ERROR.raw, code = KdCode.NETWORK.raw, message = "dns failure for dav.example"),
            )
            val snapshot = controller.snapshot
            assertEquals(StorageUiStatus.PROBLEM, snapshot.status)
            assertEquals("Couldn't reach the drive.", snapshot.detail)
            assertEquals("dns failure for dav.example", snapshot.diagnostic)
            val text = StatusCardText.make(snapshot)
            assertEquals("Problem syncing", text.headline)
            assertEquals("⚠", text.glyph)
            // §4.6: the technical line must not become the subtitle.
            assertTrue(!text.subtitle.contains("dns"), "subtitle leaked the core message")
        }

        Tests.test("an auth code wins over the kind that carries it") {
            // The queue flush reports a sign-in problem as `error` + KD_E_AUTH_REQUIRED.
            val controller = StorageStatusController()
            controller.applyEvent(event(StatusKind.ERROR.raw, code = KdCode.AUTH_REQUIRED.raw))
            assertEquals(StorageUiStatus.SIGN_IN_NEEDED, controller.snapshot.status)
            val text = StatusCardText.make(controller.snapshot)
            assertEquals("Sign-in needed", text.headline)
            assertEquals("🔑", text.glyph)
            assertEquals("Please sign in again.", text.subtitle)
        }

        Tests.test("an unknown kind becomes a problem, not silence") {
            val controller = StorageStatusController()
            controller.applyEvent(event(99))
            assertEquals(StorageUiStatus.PROBLEM, controller.snapshot.status)
        }

        Tests.test("recovery drops the stale error text") {
            val controller = StorageStatusController()
            controller.applyEvent(event(StatusKind.ERROR.raw, code = KdCode.NETWORK.raw, message = "boom"))
            controller.applyEvent(event(StatusKind.IDLE.raw))
            assertEquals(null, controller.snapshot.detail, "idle must not keep the failure line")
            assertEquals(null, controller.snapshot.diagnostic)
        }

        Tests.test("every failure code has plain §4.6 wording") {
            val expected = mapOf(
                KdCode.NETWORK.raw to "Couldn't reach the drive.",
                KdCode.STORAGE.raw to "Couldn't save on this device.",
                KdCode.VAULT.raw to "Your privacy passphrase is needed.",
                KdCode.QUEUE_FULL.raw to "This device is busy. We'll retry shortly.",
                KdCode.INTERNAL.raw to "Something went wrong. We'll try again.",
                4096 to "Something went wrong. We'll try again.",
            )
            for ((code, wording) in expected) {
                assertEquals(wording, plainStatusDetail(StatusKind.ERROR.raw, code), "code $code")
            }
        }

        Tests.test("the lock glyph and the target name follow explicit updates") {
            val controller = StorageStatusController()
            controller.setTargetName("Jianguoyun")
            controller.setVaultOn(true)
            assertEquals("Saved to Jianguoyun", StatusCardText.make(controller.snapshot).subtitle)
            assertTrue(controller.snapshot.vaultOn, "the card shows the lock")
        }

        Tests.test("a failing retry reverts to the problem state instead of wedging on syncing") {
            val controller = StorageStatusController(
                StorageSnapshot(targetName = "Home NAS", pending = 3, vaultOn = true),
                onRetry = { throw KylinDriverException(KdCode.NETWORK, KdCode.NETWORK.raw, "tcp reset", "sync") },
            )
            controller.retry()
            val snapshot = controller.snapshot
            assertEquals(StorageUiStatus.PROBLEM, snapshot.status)
            assertEquals("Couldn't reach the drive.", snapshot.detail)
            assertEquals("tcp reset", snapshot.diagnostic)
            assertEquals(3, snapshot.pending, "the queue count survives a failed retry")
            assertTrue(snapshot.vaultOn, "the lock state survives a failed retry")
            assertEquals("Home NAS", snapshot.targetName)
        }

        Tests.test("a retry without a wired action does not invent a syncing state") {
            val controller = StorageStatusController(StorageSnapshot(targetName = "Home NAS"))
            val published = mutableListOf<StorageSnapshot>()
            controller.addListener { published += it }
            controller.retry()
            assertEquals(StorageUiStatus.IDLE, controller.snapshot.status)
            assertTrue(published.isEmpty(), "nothing was published without an action")
        }

        Tests.test("listeners see every published snapshot and one cannot break the others") {
            val controller = StorageStatusController()
            val seen = mutableListOf<StorageUiStatus>()
            val hostile = StorageStatusController.Listener { throw IllegalStateException("a hostile host") }
            val quiet = StorageStatusController.Listener { seen += it.status }
            controller.addListener(hostile)
            controller.addListener(quiet)

            controller.applyEvent(event(StatusKind.SYNCING.raw, pending = 1))
            controller.applyEvent(event(StatusKind.IDLE.raw))
            assertEquals(
                listOf(StorageUiStatus.SYNCING, StorageUiStatus.IDLE),
                seen,
                "a throwing listener must not stop the publish",
            )

            controller.removeListener(quiet)
            controller.applyEvent(event(StatusKind.ERROR.raw, code = KdCode.NETWORK.raw))
            assertEquals(2, seen.size, "a removed listener goes silent")
        }

        Tests.test("a retained idle or no event needs no seeding") {
            val controller = StorageStatusController()
            controller.applyRetained(null)
            controller.applyRetained(event(StatusKind.IDLE.raw))
            assertEquals(StorageUiStatus.IDLE, controller.snapshot.status)
            controller.applyRetained(event(StatusKind.ERROR.raw, code = KdCode.STORAGE.raw))
            assertEquals(StorageUiStatus.PROBLEM, controller.snapshot.status, "a retained error seeds the card")
        }

        Tests.test("the expanded row lists target, pending, time, then the core message last") {
            val snapshot = StorageSnapshot(
                status = StorageUiStatus.PROBLEM,
                targetName = "Home NAS",
                pending = 2,
                detail = "Couldn't reach the drive.",
                diagnostic = "tls handshake expired",
                lastSyncTimeMs = 1_700_000_000_000L,
            )
            val lines = statusDetailLines(snapshot)
            assertEquals("Target: Home NAS", lines[0])
            assertEquals("Pending: 2", lines[1])
            assertTrue(lines[2].startsWith("Last sync:"), "got ${lines[2]}")
            assertEquals("Couldn't reach the drive.", lines[3])
            assertEquals("tls handshake expired", lines[4], "the core message stays last")
            assertEquals(5, lines.size)
        }

        Tests.test("sync time renders as HH:mm:ss in the local zone") {
            val calendar: Calendar = GregorianCalendar(2026, Calendar.OCTOBER, 30, 9, 7, 5)
            assertEquals("09:07:05", formatSyncTime(calendar.timeInMillis))
        }

        Tests.test("chooser descriptors are honest and cover every compiled-in kind") {
            assertEquals("Synology · QNAP · TrueNAS · Jianguoyun · …", providerDescriptor("webdav"))
            assertEquals("Sign in with your Google account", providerDescriptor("google_drive"))
            assertEquals("Sign in with Microsoft", providerDescriptor("onedrive"))
            assertEquals("Sign in with your HUAWEI ID", providerDescriptor("huawei_drive"))
            // §3.12: never imply access to the rest of the user's iCloud Drive.
            assertEquals("No access to the rest of iCloud Drive", providerDescriptor("icloud"))
            assertEquals("", providerDescriptor("dropbox"), "an unknown kind gets no guess")
        }

        Tests.test("the iCloud row is titled with the container-scoped phrase") {
            assertEquals(
                "This app's space in your iCloud",
                providerTitle(row("icloud", display = "iCloud Drive (CloudKit container)")),
            )
            assertEquals("Home NAS", providerTitle(row("webdav", display = "Home NAS")))
        }

        Tests.test("continue waits for a usable selection") {
            val model = PickProviderModel(rows = listOf(row("webdav"), row("google_drive")))
            assertEquals(false, model.canContinue, "nothing picked yet")
            assertTrue(model.select(model.rows[1]), "a usable row is selectable")
            assertEquals(true, model.canContinue)
            assertEquals("google_drive", model.selection?.kind)
            assertTrue(model.isSelected(model.rows[1]), "the picked row is marked")
            assertEquals(false, model.isSelected(model.rows[0]))
        }

        Tests.test("an unavailable row cannot be picked") {
            val model = PickProviderModel(rows = listOf(row("icloud", available = false)))
            assertEquals(false, model.select(model.rows[0]), "connecting could only fail")
            assertEquals(null, model.selectedKind)
            assertEquals(false, model.canContinue)
        }

        Tests.test("a selection that went unusable is not submitted") {
            val model = PickProviderModel(rows = listOf(row("webdav")))
            model.select(model.rows[0])
            val stale = PickProviderModel(
                rows = listOf(row("webdav", available = false)),
                selectedKind = "webdav",
            )
            assertEquals("webdav", stale.selectedKind, "the tap still recorded a choice")
            assertEquals(null, stale.selection, "but it is no longer submittable")
            assertEquals(false, stale.canContinue)
        }

        Tests.test("the previously chosen row is badged, not preselected") {
            val model = PickProviderModel(rows = listOf(row("webdav"), row("onedrive")), currentKind = "onedrive")
            assertTrue(model.isCurrent(model.rows[1]), "the badge names the current row")
            assertEquals(false, model.isCurrent(model.rows[0]))
            assertEquals(null, model.selectedKind, "the badge must not enable Continue by itself")
        }
    }
}
