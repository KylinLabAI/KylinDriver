package io.kylinlab.kylindriver

import java.io.File
import java.nio.charset.StandardCharsets
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/**
 * Integration suite: every case drives the real `libkylindriver` through the JNI
 * shim and a loopback WebDAV stub. `test.sh` exports `KYLINDRIVER_CRED_STORE=memory`
 * so the throwaway password never reaches the OS keychain.
 */
internal object WrapperTests {
    fun define() {
        Tests.test("put/get/list/delete round trip") {
            fixture { _, stub, provider ->
                provider.put("notes/today.md", "# hello")
                assertEquals("# hello", provider.getString("notes/today.md"), "local-first read")

                provider.sync()
                waitUntil("upload") { stub.bytesOf("notes/today.md")?.contentEquals(bytes("# hello")) == true }

                val page = provider.list("notes")
                val item = page.items.firstOrNull { it.path == "notes/today.md" }
                assertTrue(item != null, "listing must contain the new item: $page")
                assertEquals(7L, item?.size, "size")
                assertTrue(item?.local == true, "the item is cached locally")

                provider.delete("notes/today.md")
                waitUntil("remote delete") { stub.bytesOf("notes/today.md") == null }
                val error = assertThrows<KylinDriverException>("get after delete") {
                    provider.get("notes/today.md")
                }
                assertEquals(KdCode.NOT_FOUND, error.code, "typed not-found")
            }
        }

        Tests.test("unicode paths survive the round trip") {
            fixture { _, stub, provider ->
                val path = "文档/笔记.txt"
                val text = "你好，KylinDriver"
                provider.put(path, text)
                assertEquals(text, provider.getString(path))
                provider.sync()
                waitUntil("unicode upload") {
                    stub.bytesOf(path)?.contentEquals(text.toByteArray(StandardCharsets.UTF_8)) == true
                }
            }
        }

        Tests.test("empty payload round trip") {
            fixture { _, _, provider ->
                provider.put("empty.bin", ByteArray(0))
                assertEquals(0, provider.get("empty.bin").size, "empty file stays empty")
            }
        }

        Tests.test("invalid provider kind maps to a typed error") {
            fixture { client, _, _ ->
                val error = assertThrows<KylinDriverException>("connect(dropbox)") {
                    client.connect("dropbox")
                }
                assertEquals(KdCode.INVALID_ARG, error.code, "typed invalid-arg")
                assertEquals("provider_connect", error.operation)
                assertTrue(error.coreMessage.isNotEmpty(), "the core message is carried through")
            }
        }

        Tests.test("connect without an endpoint is rejected") {
            fixture { client, _, _ ->
                val error = assertThrows<KylinDriverException>("connect(webdav, no endpoint)") {
                    client.connect("webdav", username = "alice", password = "x")
                }
                assertEquals(KdCode.INVALID_ARG, error.code)
            }
        }

        Tests.test("queue stats report the local queue") {
            fixture { client, stub, provider ->
                // The drive goes away before the item exists, so no pass can flush
                // it: asserting `pending >= 0` on a queue that had already drained
                // would prove nothing, and the timestamp is the part worth checking.
                stub.close()
                provider.put("queued.txt", "x")
                val stats = client.queueStats()
                assertTrue(stats.pending > 0, "an unflushable item stays queued: $stats")
                val oldest = stats.oldestTimestampMs
                assertTrue(
                    oldest != null && oldest > 1_000_000_000_000L,
                    "the oldest timestamp is absolute epoch ms, not an age: $stats",
                )
            }
        }

        Tests.test("status callback streams syncing and idle") {
            fixture { client, _, provider ->
                // CopyOnWriteArrayList, not Collections.synchronizedList: these
                // lists are appended by the core's worker while this thread polls
                // them, and a synchronized list's iterator is only snapshotted at
                // creation — hasNext()/next() then run unsynchronized.
                val events = java.util.concurrent.CopyOnWriteArrayList<StatusEvent>()
                client.onStatus { event -> events += event }

                provider.put("a.txt", "hello")
                provider.sync()
                waitUntil("an idle event") { events.any { it.kind == StatusKind.IDLE } }

                assertTrue(events.any { it.kind == StatusKind.SYNCING }, "a pass announces itself")
                assertTrue(events.any { it.providerId.isNotEmpty() }, "events name the provider")
                assertEquals(StatusKind.IDLE, client.lastStatus()?.kind, "the hub retains the last event")

                client.offStatus()
            }
        }

        Tests.test("resubscribing the status listener keeps delivering") {
            fixture { client, _, provider ->
                val seen = java.util.concurrent.CopyOnWriteArrayList<StatusKind>()
                // Every resubscribe swaps the shim's global ref: one that no
                // trampoline holds is released immediately, one that is still in a
                // frame is retired instead. Neither is observable from the JVM, but
                // the failure modes are — a dropped or stale listener, a hang, or a
                // crash while the core is dispatching — so this churns the path and
                // then proves the *current* listener is the one being called.
                repeat(20) { index ->
                    client.onStatus { event -> seen += event.kind }
                    provider.put("churn-$index.txt", "x")
                    provider.sync()
                }
                // Concurrent resubscribes are the case the immutable context is
                // for: they must neither throw nor wedge on a lock.
                val failure = AtomicReference<Throwable>()
                val start = CountDownLatch(1)
                val threads = (0 until 4).map {
                    Thread {
                        try {
                            start.await()
                            repeat(5) { client.onStatus { event -> seen += event.kind } }
                        } catch (error: Throwable) {
                            failure.compareAndSet(null, error)
                        }
                    }.also { it.start() }
                }
                start.countDown()
                threads.forEach { it.join(15_000) }
                assertTrue(threads.none { it.isAlive }, "a concurrent resubscribe did not finish")
                assertEquals(null, failure.get()?.toString(), "concurrent resubscribes threw")

                seen.clear()
                provider.put("churn-final.txt", "y")
                provider.sync()
                waitUntil("the last listener receiving an event") { seen.isNotEmpty() }
                waitUntil("a terminal idle event after the churn") {
                    seen.any { it == StatusKind.IDLE }
                }
                client.offStatus()
            }
        }

        Tests.test("providers lists only usable connectors") {
            fixture { client, _, _ ->
                val rows = client.providers()
                assertTrue(rows.isNotEmpty(), "the chooser is never empty")
                assertTrue(rows.any { it.kind == "webdav" }, "webdav is always offered")
                for (row in rows) {
                    assertTrue(client.probe(row.kind).available, "row ${row.kind} must be usable")
                }
                // iCloud availability is decided at run time (CloudKit bridge plus
                // the host entitlement), so compare it against its own probe.
                assertEquals(
                    rows.any { it.kind == "icloud" },
                    client.probe("icloud").available,
                    "icloud is listed exactly when its probe says available",
                )
            }
        }

        Tests.test("iCloud connect yields a provider or a typed unavailable") {
            fixture { client, _, _ ->
                try {
                    client.connect("icloud").close()
                } catch (error: KylinDriverException) {
                    // This build ships without the CloudKit bridge, so the core
                    // must refuse with a typed code instead of half-connecting.
                    assertEquals(KdCode.PROVIDER_UNAVAILABLE, error.code, "typed unavailable")
                    assertTrue(error.coreMessage.isNotEmpty(), "the core explains the refusal")
                }
            }
        }

        Tests.test("closed provider rejects further calls") {
            fixture { client, _, provider ->
                provider.put("a.txt", "hello")
                provider.close()
                provider.close() // idempotent
                val error = assertThrows<KylinDriverException>("put after close") {
                    provider.put("a.txt", "again")
                }
                assertEquals(KdCode.INVALID_ARG, error.code)
                assertTrue(client.providers().isNotEmpty(), "the client keeps working")
            }
        }

        Tests.test("remove deletes the provider and is not repeatable") {
            fixture { client, stub, provider ->
                provider.put("b.txt", "hello")
                provider.sync()
                waitUntil("upload before removal") { stub.bytesOf("b.txt") != null }

                provider.remove()
                val error = assertThrows<KylinDriverException>("remove twice") { provider.remove() }
                assertEquals(KdCode.INVALID_ARG, error.code)
                provider.close() // no double free

                // A fresh provider on the same endpoint still works: a remove()
                // that dropped its state before the native call would have left
                // a dangling handle and crashed here.
                val again = client.connect(
                    "webdav", label = "Test DAV", endpoint = stub.url,
                    username = "alice", password = "app-password",
                )
                again.put("c.txt", "world")
                again.sync()
                waitUntil("upload after removal") { stub.bytesOf("c.txt") != null }
                again.close()
            }
        }

        Tests.test("close from a status handler is rejected") {
            fixture { client, _, provider ->
                val rejected = AtomicReference<KylinDriverException>()
                val done = CountDownLatch(1)
                client.onStatus {
                    if (rejected.get() == null) {
                        try {
                            provider.close()
                        } catch (error: KylinDriverException) {
                            rejected.set(error)
                        } catch (error: Throwable) {
                            rejected.set(KylinDriverException(null, -1, error.toString(), null))
                        }
                        done.countDown()
                    }
                }
                provider.put("handler.txt", "x")
                provider.sync()
                assertTrue(done.await(15, TimeUnit.SECONDS), "no status event reached the listener")
                assertEquals(KdCode.INVALID_ARG, rejected.get()?.code, "${rejected.get()}")
                // The handle is untouched, so the owner can still close it.
                provider.close()
                client.offStatus()
            }
        }

        Tests.test("client close drains an in-flight call") {
            fixture { client, _, provider ->
                val entered = CountDownLatch(1)
                val release = CountDownLatch(1)
                client.gateHook = {
                    entered.countDown()
                    release.await()
                }
                val failure = AtomicReference<Throwable>()
                val writer = Thread {
                    try {
                        provider.put("race.txt", "x")
                    } catch (error: KylinDriverException) {
                        if (error.code != KdCode.INVALID_ARG) failure.set(error)
                    } catch (error: Throwable) {
                        failure.set(error)
                    }
                }
                writer.start()
                try {
                    assertTrue(entered.await(15, TimeUnit.SECONDS), "the writer never entered the gate")

                    val closed = CountDownLatch(1)
                    val closer = Thread {
                        client.close()
                        closed.countDown()
                    }
                    closer.start()
                    // The in-flight call must be allowed to finish: close() may not
                    // hand a freed client to a call that already started.
                    assertTrue(
                        !closed.await(300, TimeUnit.MILLISECONDS),
                        "close() returned while a native call was still in flight",
                    )
                    release.countDown()
                    assertTrue(closed.await(15, TimeUnit.SECONDS), "close() did not finish after the drain")
                    closer.join(15_000)
                    writer.join(15_000)
                    assertEquals(null, failure.get()?.toString(), "the in-flight call must not fail")
                } finally {
                    // Also release on the failure path: an assertion that threw
                    // above would otherwise leave the writer parked, and the
                    // fixture's close() waits for the in-flight count to drain —
                    // the suite would hang instead of reporting the failure.
                    client.gateHook = null
                    release.countDown()
                }
            }
        }

        Tests.test("provider close drains an in-flight call") {
            fixture { _, _, provider ->
                // The provider gate protects kd_put's own handle, which the
                // client gate cannot: a freed provider box is a read of memory
                // the allocator may already have reused.
                val entered = CountDownLatch(1)
                val release = CountDownLatch(1)
                provider.gateHook = {
                    entered.countDown()
                    release.await()
                }
                val failure = AtomicReference<Throwable>()
                val writer = Thread {
                    try {
                        provider.put("provider-race.txt", "x")
                    } catch (error: Throwable) {
                        failure.set(error)
                    }
                }
                writer.start()
                try {
                    assertTrue(entered.await(15, TimeUnit.SECONDS), "the writer never entered the gate")

                    val closed = CountDownLatch(1)
                    val closer = Thread {
                        provider.close()
                        closed.countDown()
                    }
                    closer.start()
                    assertTrue(
                        !closed.await(300, TimeUnit.MILLISECONDS),
                        "provider.close() freed the handle while a call was in flight",
                    )
                    release.countDown()
                    assertTrue(closed.await(15, TimeUnit.SECONDS), "close() did not finish after the drain")
                    closer.join(15_000)
                    writer.join(15_000)
                    assertEquals(null, failure.get()?.toString(), "the in-flight call must not fail")
                } finally {
                    // Same as above: release on the happy path, and never leave
                    // the writer parked when an assertion threw.
                    provider.gateHook = null
                    release.countDown()
                }

                val after = assertThrows<KylinDriverException>("put after provider close") {
                    provider.put("late.txt", "y")
                }
                assertEquals(KdCode.INVALID_ARG, after.code)
            }
        }

        Tests.test("concurrent connect and close keep the teardown registry exact") {
            fixture { client, stub, first ->
                // close() walks this registry to free every provider, so a lost
                // registration leaks a native handle and a duplicated one is a
                // double free. Both come from mutating the plain list outside the
                // lock the other mutations take, so this drives connects and
                // provider.close() against each other and checks the tally.
                val bulk = ArrayList<Provider>()
                bulk += first
                while (bulk.size < 96) {
                    bulk += client.connect(
                        "webdav", label = "Bulk ${bulk.size}", endpoint = stub.url,
                        username = "alice", password = "app-password",
                    )
                }
                assertEquals(96, client.liveProviderCount(), "the sequential baseline is exact")

                val failure = AtomicReference<Throwable>()
                val start = CountDownLatch(1)
                val added = java.util.concurrent.CopyOnWriteArrayList<Provider>()
                val threads = mutableListOf<Thread>()
                repeat(8) { worker ->
                    threads += Thread {
                        try {
                            start.await()
                            // Staying counted in the client gate while registering
                            // is what a concurrent close() must not be able to miss.
                            repeat(4) { index ->
                                added += client.connect(
                                    "webdav", label = "W$worker-$index", endpoint = stub.url,
                                    username = "alice", password = "app-password",
                                )
                            }
                        } catch (error: Throwable) {
                            failure.compareAndSet(null, error)
                        }
                    }
                }
                repeat(4) { worker ->
                    threads += Thread {
                        try {
                            start.await()
                            for (index in worker until bulk.size step 4) bulk[index].close()
                        } catch (error: Throwable) {
                            failure.compareAndSet(null, error)
                        }
                    }
                }
                threads.forEach { it.start() }
                start.countDown()
                threads.forEach { it.join(60_000) }
                assertTrue(
                    threads.none { it.isAlive }, "a connect/close worker did not finish — it is deadlocked",
                )
                assertEquals(null, failure.get()?.toString(), "concurrent connect/close threw")
                assertEquals(32, added.size, "every connect returned a provider")
                assertEquals(32, client.liveProviderCount(), "96 closed, 32 added: nothing lost or doubled")

                added.forEach { it.close() }
                assertEquals(0, client.liveProviderCount(), "close() emptied the registry")
            }
        }

        Tests.test("remove from a status handler is rejected") {
            fixture { client, _, provider ->
                val rejected = AtomicReference<KylinDriverException>()
                val attempted = java.util.concurrent.atomic.AtomicBoolean()
                val done = CountDownLatch(1)
                client.onStatus {
                    // Exactly one attempt: a remove() that wrongly succeeded
                    // must not be masked by a second one failing on state.
                    if (attempted.compareAndSet(false, true)) {
                        try {
                            provider.remove()
                        } catch (error: KylinDriverException) {
                            rejected.set(error)
                        }
                        done.countDown()
                    }
                }
                provider.put("handler-remove.txt", "x")
                provider.sync()
                assertTrue(done.await(15, TimeUnit.SECONDS), "no status event reached the listener")
                assertEquals(KdCode.INVALID_ARG, rejected.get()?.code, "${rejected.get()}")
                // The refusal must leave the provider usable, not retired.
                provider.put("after-rejected-remove.txt", "y")
                provider.close()
                client.offStatus()
            }
        }

        Tests.test("status controller renders a real sync pass") {
            fixture { client, _, provider ->
                val controller = StorageStatusController()
                controller.attach(client, targetName = "Test DAV", onRetry = { provider.sync() })

                provider.put("card.txt", "hello")
                provider.sync()
                waitUntil("the card reaching caught up") {
                    controller.snapshot.status == StorageUiStatus.IDLE
                }
                val text = StatusCardText.make(controller.snapshot)
                assertEquals("All caught up", text.headline, "§4.6 idle headline")
                assertEquals("Saved to Test DAV", text.subtitle, "§4.6 target line")
                controller.detach()
            }
        }

        Tests.test("attaching to a second client releases the first subscription") {
            requireLibrary()
            val stub = WebDavStub()
            val tmp = System.getProperty("java.io.tmpdir")
            val dirA = File(tmp, "kylindriver-kotlin-rebind-a-${System.nanoTime()}").apply { mkdirs() }
            val dirB = File(tmp, "kylindriver-kotlin-rebind-b-${System.nanoTime()}").apply { mkdirs() }
            val clientA = StorageClient(dirA.path, intervalMs = 0)
            val controller = StorageStatusController()
            val delivered = AtomicInteger()
            val published = java.util.concurrent.CopyOnWriteArrayList<StorageSnapshot>()
            try {
                val providerA = clientA.connect(
                    "webdav", label = "First", endpoint = stub.url,
                    username = "alice", password = "app-password",
                )
                controller.addListener { next ->
                    delivered.incrementAndGet()
                    published += next
                }
                controller.attach(clientA, targetName = "First")
                providerA.put("first.txt", "x")
                providerA.sync()
                // Wait for the pass to have *ended*, not just started: the core
                // opens a pass with a SYNCING emit, and `detach`/`attach` are
                // go-forward rather than a barrier, so sampling right after the
                // first delivery would let a late SYNCING from this pass overtake
                // the re-bind baseline. The baseline cannot satisfy this predicate —
                // it has no lastSyncTimeMs, a terminal IDLE event always does.
                waitUntil("the first client finishing its pass") {
                    published.any { it.status == StorageUiStatus.IDLE && it.lastSyncTimeMs != null }
                }

                // The card is showing a problem, and that problem belongs to the
                // client the card is about to lose. Only a *published* reset can
                // clear it: a host renders the last snapshot its listener was handed.
                controller.applyEvent(
                    StatusEvent(
                        kind = StatusKind.ERROR, rawKind = StatusKind.ERROR.raw,
                        providerId = "first", pending = 0, total = 0,
                        errorCode = KdCode.NETWORK.raw, message = "connection refused",
                    ),
                )
                assertEquals(StorageUiStatus.PROBLEM, controller.snapshot.status, "a problem on the first client")

                // The card moves to another client. The displaced subscription has
                // to go with it: before this was fixed, `attach` overwrote the
                // client slot and left clientA delivering into this controller
                // until clientA itself was closed — a stale pass kept republishing
                // a snapshot that belongs to clientB now, and no later `detach()`
                // could undo it, because the slot only remembers the newest client.
                val clientB = StorageClient(dirB.path, intervalMs = 0)
                try {
                    val providerB = clientB.connect(
                        "webdav", label = "Second", endpoint = stub.url,
                        username = "alice", password = "app-password",
                    )
                    controller.attach(clientB, targetName = "Second")
                    val rebound = published.last()
                    assertEquals("Second", rebound.targetName, "the delivered card belongs to the new client")
                    assertEquals(
                        StorageUiStatus.IDLE, rebound.status,
                        "the previous client's problem must not survive the re-bind: $rebound",
                    )
                    assertEquals(null, rebound.detail, "no stale error line after a re-bind")
                    // `detach`/`attach` are go-forward, not a barrier: the core can
                    // still land an emit that had already cloned the sink. Close that
                    // window before sampling, or a late first-pass event would look
                    // like a leaked subscription.
                    Thread.sleep(200)
                    delivered.set(0)

                    providerA.put("first-2.txt", "y")
                    providerA.sync()
                    // Wait for that pass to have really run, then give the old
                    // delivery path a wide window: the events of a pass are emitted
                    // back-to-back on the worker, so if A were still subscribed the
                    // count would have moved long before this check.
                    waitUntil("the first client draining its queue") {
                        clientA.queueStats().pending == 0
                    }
                    Thread.sleep(200)
                    assertEquals(0, delivered.get(), "the released client still delivers to the card")

                    // …and the pipeline itself is alive: the very same shape on the
                    // client the card now owns does deliver.
                    providerB.put("second.txt", "z")
                    providerB.sync()
                    waitUntil("the new client driving the card") { delivered.get() > 0 }
                    assertEquals("Second", controller.snapshot.targetName, "the card belongs to the new client")
                } finally {
                    clientB.close()
                }
            } finally {
                controller.detach()
                clientA.close()
                stub.close()
                dirA.deleteRecursively()
                dirB.deleteRecursively()
            }
        }

        Tests.test("a controller attached after a failure seeds the problem state") {
            fixture { client, stub, provider ->
                provider.put("unreachable.txt", "x")
                // The drive is gone. The failing pass has to be one this test
                // starts: a background pass that happened to run *before* the close
                // would have left the hub on "idle", and that ordering made this
                // case flaky. Note `intervalMs = 0` does not switch the background
                // pass off — the core keeps its own default (60 s), which is far
                // longer than this case runs, so no timer can fire in between.
                stub.close()
                try {
                    provider.sync()
                } catch (error: KylinDriverException) {
                    assertTrue(
                        error.code != KdCode.INVALID_ARG,
                        "a dead drive is a network failure, not a rejected handle: $error",
                    )
                }
                waitUntil("a retained error event") {
                    client.lastStatus()?.kind == StatusKind.ERROR
                }

                // Subscribing is edge-triggered, so a card that appears after the
                // failure must be seeded from the hub, not start on "All caught up".
                val controller = StorageStatusController()
                controller.attach(client, targetName = "Test DAV")
                val snapshot = controller.snapshot
                assertEquals(StorageUiStatus.PROBLEM, snapshot.status, "seeded from the retained event")
                assertEquals("Couldn't reach the drive.", snapshot.detail, "plain §4.6 wording")
                val text = StatusCardText.make(snapshot)
                assertEquals("Problem syncing", text.headline)
                assertEquals("Couldn't reach the drive.", text.subtitle)
                assertTrue(
                    statusDetailLines(snapshot).last() == snapshot.diagnostic,
                    "the core's own message stays in the expanded row: ${statusDetailLines(snapshot)}",
                )
                controller.detach()
            }
        }

        Tests.test("version and error messages come from the core") {
            requireLibrary()
            val client = newClient()
            try {
                assertTrue(client.coreVersion() > 0, "the core reports a version")
            } finally {
                client.close()
            }
            val error = kdError(KdCode.NETWORK.raw, "probe")
            assertTrue(error.coreMessage.isNotEmpty(), "the core describes its own codes")
        }
    }

    // -- fixture ---------------------------------------------------------

    private var dataDir: File? = null

    private fun <T> fixture(body: (StorageClient, WebDavStub, Provider) -> T): T {
        requireLibrary()
        val stub = WebDavStub()
        try {
            val client = newClient()
            try {
                val provider = client.connect(
                    "webdav", label = "Test DAV", endpoint = stub.url,
                    username = "alice", password = "app-password",
                )
                return body(client, stub, provider)
            } finally {
                client.close()
            }
        } finally {
            stub.close()
            dataDir?.let { it.deleteRecursively() }
            dataDir = null
        }
    }

    private fun newClient(): StorageClient {
        val dir = File(System.getProperty("java.io.tmpdir"), "kylindriver-kotlin-${System.nanoTime()}")
        dir.mkdirs()
        dataDir = dir
        return StorageClient(dir.path, intervalMs = 0)
    }

    private fun bytes(text: String): ByteArray = text.toByteArray(StandardCharsets.UTF_8)

    private fun waitUntil(what: String, timeoutMs: Long = 15_000, predicate: () -> Boolean) {
        val deadline = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < deadline) {
            if (predicate()) return
            Thread.sleep(20)
        }
        fail("timed out waiting for $what")
    }
}
